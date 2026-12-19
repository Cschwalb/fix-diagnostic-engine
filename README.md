# fixdiag: FIX 4.2/4.4 diagnostic engine

A Rust CLI and library that:

1. **Compiles a dictionary** (a hand-written subset in QuickFIX XML format) into a validator.
2. **Validates messages**: framing, BodyLength, CheckSum, field types, enums, required fields,
   **conditionally required fields**, and **repeating groups** (nested groups, count mismatches,
   wrong delimiter, fields leaking outside their group). Tags are shown by name
   (`ClOrdID`, not `11`) and malformed fields are highlighted in the raw message.
3. **Replays a session log** of thousands of interleaved orders, following each from New
   to Filled/Canceled/Rejected. It checks CumQty, LeavesQty and AvgPx arithmetic,
   cancel/replace chains, duplicate ExecIDs and ClOrdIDs, and sequence gaps.
4. **Ranks the likely root cause** before a human looks, with evidence and a next step.
5. **Shows the report as a web page**, either as one self-contained file (`--html`) or from a
   small local server (`fixdiag serve`) with a "Choose logs" page. The dark page has tabs for
   What went wrong (causes in plain English naming who did it, risk, evidence strength, where it
   first shows, what to do next, affected orders with their full history), Malformed messages
   (bad fields highlighted), Missing messages (sequence gaps), Full log (every message described
   in a sentence, searchable) and a Field guide built from the dictionary.
6. **Reads dirty logs**: application logs with FIX buried in them, odd delimiters, cut-off lines,
   repeated copies of the same message, and files that mix FIX 4.2 and 4.4.

There are no dependencies beyond std. All data is synthetic: `fixdiag gen` makes it.

## Quick start

```sh
cargo build --release
B=target/release/fixdiag

$B gen --orders 3000 --fault gap --fault avgpx -o session.log   # ground truth printed to stderr
$B replay session.log            # diagnosis + ranked root causes
$B replay session.log --html report.html   # same, plus a web page you can open in any browser
$B serve --port 8042 ~/logs      # browse to http://127.0.0.1:8042, pick a log, read its report
$B validate session.log          # annotated malformed messages
$B trace ORD000123 session.log   # one order's timeline across its cancel/replace chain
$B dict dict/FIX44.xml           # compile a dictionary, report errors with line numbers
cargo test --release             # unit tests + end-to-end fault scenarios
```

Use `-` to read stdin.

`serve` takes folders and files. It lists files ending in .log, .txt, .fix, .out, .messages or
.dat, listens on 127.0.0.1 only, and rebuilds a report when its file changes. Each message is
checked against the dictionary for its own BeginString (pass `--dict FILE` to force one).
"Copy this cause as text" puts a cause with its evidence on the clipboard, ready to paste into a
ticket or a chat.

## Dirty logs

Real logs are messy, so the reader takes what it can and reports what it had to skip:

- any prefix on a line (timestamps, log levels, IN/OUT markers, `{"msg":"..."}` JSON wrappers)
- non-FIX lines (app logging, stack traces), blank lines, CRLF or CR-only line ends
- several messages on one line, and text after the CheckSum (`... 10=123| (latency 80us)`)
- delimiters written as SOH, `|`, `^A`, `<SOH>`, `\x01`, `\u0001`, `\001`, `␁` or `<0x01>`, mixed in one file
- invalid UTF-8 (read lossily and counted)
- **cut-off lines**: a message with no CheckSum is flagged, its last partial field is dropped
  (so `34=1160` cut from `34=11605` isn't misread), and its content isn't applied
- **repeated copies**: the same message logged twice (by two appenders, or a re-read file) is
  counted once and reported as "repeated copies"; a real resend with PossDupFlag is still checked
- **mixed versions**: FIX 4.2 and 4.4 messages in one file are each checked with their own dictionary

Every report opens with an `input` line saying how many lines were skipped, truncated or cleaned.
Findings that a cut-off line explains (a CumQty jump right after a cut fill, a "gap" where the
cut line's MsgSeqNum was lost, an order whose NewOrderSingle was cut) are attributed to
**"The log file itself is damaged"**. That cause is listed after the real ones and never takes
confidence from them, so a damaged log doesn't hide the counterparty's bug. A log that starts
mid-session (no Logon first) adopts orders it has never seen instead of flagging each report.

`fixdiag gen --dirty` produces this kind of log for testing.
The dictionary is picked from BeginString unless you pass `--dict FILE`.
Exit status: 0 clean, 1 problems found, 2 usage error.

## Dictionary format

The standard QuickFIX layout: `<fix major minor>` with `<header>`, `<trailer>`, `<messages>`,
`<components>` and `<fields>`, using `<field>`, `<group>` and `<component>` with `required="Y|N"`,
and `<value enum description>` for enums. Components are flattened at compile time, with cycle
detection. A group's first field is its delimiter.

There is one extension, `<rule>`, for conditional requirements that QuickFIX's format can't express:

```xml
<rule when="OrdType" in="2,4" require="Price"/>
<rule when="OrdType" in="1"   forbid="Price" severity="warning"/>
<rule when="ExecType" in="F"  require="LastQty,LastPx"/>
```

The compiler reports every problem with its line number: undefined field names, duplicate tags,
duplicate fields at one level, component cycles, groups whose counter isn't NUMINGROUP, and rule
values that aren't valid enums.

`dict/FIX42.xml` and `dict/FIX44.xml` cover the session messages (Logon, Heartbeat, TestRequest,
ResendRequest, Reject, SequenceReset, Logout) and the single-order flow (NewOrderSingle,
OrderCancelRequest, OrderCancelReplaceRequest, ExecutionReport, OrderCancelReject). 4.4 includes
the Parties component with nested NoPartySubIDs. Both are compiled into the binary.

## What the lifecycle checker verifies

| Area | Checks |
|---|---|
| Sequence | gaps per direction, MsgSeqNum too low without PossDupFlag, PossDup resends, SequenceReset (gap fill and reset), Logon with ResetSeqNumFlag. A gap later filled by resend is downgraded to info. |
| Fills | `CumQty == previous CumQty + LastQty`, `AvgPx == Σ(LastQty·LastPx) / CumQty`, overfills, fills after a terminal state |
| Leaves/status | `LeavesQty == OrderQty − CumQty` (0 when terminal), OrdStatus consistent with quantities, CumQty on non-fill reports |
| Chains | OrigClOrdID must be the latest acked ClOrdID; unknown OrigClOrdID; duplicate ClOrdID; request while one is pending; replace below CumQty; Replaced/CancelReject with no matching request |
| Duplicates | ExecID re-used without PossDupFlag (would double-count) |
| End of log | requests never answered, orders never acknowledged |

After one arithmetic mismatch the checker resyncs to the counterparty's numbers, so one dropped
fill shows up as one finding, not a cascade.

## Root-cause ranking

Each finding votes for the cause that best explains it. Findings with a specific signature count
double. Signatures include: a CumQty jump with a sequence gap on that flow since the order's
previous report, an AvgPx equal to the unweighted mean of LastPx, a LeavesQty equal to the
pre-replace quantity minus CumQty, a BodyLength short by exactly the extra UTF-8 bytes, and an
overfill after a duplicate ExecID. Breadth (distinct orders affected) adds to the score. Causes:

- Execution reports lost in an inbound sequence gap
- Counterparty re-sent messages without PossDupFlag
- Counterparty AvgPx calculation is wrong
- LeavesQty not recomputed after cancel/replace
- Our cancel/replace chain handling (OrigClOrdID / ClOrdID)
- Wire encoding: BodyLength / CheckSum corruption
- Messages built against the wrong spec
- Counterparty order state machine inconsistencies (catch-all)
- Outbound sequence gap
- Requests the counterparty never answered

## Synthetic data and fault injection

`fixdiag gen` simulates a buy side (`BUYSIDE`) and a broker (`SELLSIDE`) trading made-up symbols.
It includes partial fills, cancel/replace (with and without PendingReplace), cancels, rejects,
orders left open, Parties and NoAllocs groups, and heartbeats. Faults (`--fault NAME[=RATE]`):

| fault | what gets injected | expected #1 cause |
|---|---|---|
| `gap` | broker fills dropped on the wire | lost in inbound gap |
| `dupfill` | fills re-sent with a new seq and no PossDupFlag | re-sent without PossDupFlag |
| `avgpx` | AvgPx reported as the plain mean of LastPx | AvgPx calculation |
| `leaves` | LeavesQty keeps using the pre-replace qty | LeavesQty after replace |
| `stale` | our cancel uses the original ClOrdID after a replace | our chain handling |
| `utf8` | BodyLength counted in characters on accented Text | wire encoding |
| `noprice` | limit orders sent without Price | wrong spec |

`tests/scenarios.rs` checks every fault in both FIX versions ranks its own cause first, that clean
sessions produce zero findings, that a mixed run surfaces all four injected causes, that a dirty
copy of a clean session blames only the log, and that faults still rank first through dirt.

## Layout

```
src/xml.rs        tiny XML reader with line numbers
src/dict.rs       dictionary compiler
src/msg.rs        wire parsing, BodyLength, CheckSum, encoder
src/validate.rs   message validation
src/render.rs     tag-name rendering and highlighting
src/lifecycle.rs  sequence tracking + order state machine
src/rootcause.rs  ranking, report, trace
src/html.rs       web report data (JSON); src/report.html is the page template
src/serve.rs      fixdiag serve: local web server with a Choose logs page
src/gen.rs        synthetic session generator
dict/             FIX 4.2 and 4.4 dictionary subsets
samples/          clean logs, a dirty mixed-fault log with its ground truth, and its text + HTML report
```

Performance: about 105k messages (20k orders) are replayed in about 1 s on a small cloud VM.
