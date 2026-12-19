//! End-to-end: generate synthetic sessions, inject one fault at a time, and check
//! that the top-ranked root cause is the one that was injected.

use fixdiag::dict::{Dictionary, Severity};
use fixdiag::gen::{generate, Fault, GenConfig};
use fixdiag::lifecycle::{replay, Kind, Replay};
use fixdiag::msg::encode;
use fixdiag::rootcause::{rank, Cause};

fn run(cfg: &GenConfig) -> Replay {
    let g = generate(cfg);
    let dict = Dictionary::builtin(&cfg.begin_string).unwrap();
    fixdiag::diagnose(&dict, &g.log).1
}

fn cfg(v: &str, faults: Vec<(Fault, f64)>) -> GenConfig {
    GenConfig { orders: 1500, seed: 11, begin_string: v.into(), faults, delim: b'|', dirty: false }
}

#[test]
fn clean_sessions_have_no_findings() {
    for v in ["FIX.4.2", "FIX.4.4"] {
        let r = run(&cfg(v, vec![]));
        assert!(r.findings.is_empty(), "{v}: {:?}", r.findings.iter().take(3).collect::<Vec<_>>());
        assert_eq!(r.stats.malformed, 0);
        assert!(r.stats.orders == 1500 && r.stats.filled > 1200);
    }
}

#[test]
fn soh_delimited_logs_work() {
    let mut c = cfg("FIX.4.4", vec![]);
    c.delim = 0x01;
    assert!(run(&c).findings.is_empty());
}

#[test]
fn each_fault_ranks_first() {
    let cases = [
        (Fault::Gap, Cause::MissedInbound),
        (Fault::DupFill, Cause::UnflaggedResend),
        (Fault::AvgPx, Cause::AvgPxCalc),
        (Fault::LeavesReplace, Cause::LeavesNotRecomputed),
        (Fault::StaleOrig, Cause::ClientChain),
        (Fault::Utf8Len, Cause::Encoding),
        (Fault::MissingPrice, Cause::MessageConstruction),
    ];
    for v in ["FIX.4.2", "FIX.4.4"] {
        for (fault, cause) in cases {
            let rate = (fault.default_rate() * 3.0).min(1.0);
            let r = run(&cfg(v, vec![(fault, rate)]));
            let ranked = rank(&r);
            assert!(!ranked.is_empty(), "{v} {fault:?}: nothing found");
            assert_eq!(ranked[0].cause, cause, "{v} {fault:?}: ranked {:?}", ranked.iter().map(|x| x.cause).collect::<Vec<_>>());
        }
    }
}

#[test]
fn mixed_faults_all_surface() {
    let faults = vec![(Fault::Gap, 0.004), (Fault::AvgPx, 0.02), (Fault::StaleOrig, 0.02), (Fault::Utf8Len, 0.003)];
    let mut c = cfg("FIX.4.4", faults);
    c.orders = 3000;
    let ranked = rank(&run(&c));
    let causes: Vec<Cause> = ranked.iter().map(|r| r.cause).collect();
    for want in [Cause::MissedInbound, Cause::AvgPxCalc, Cause::ClientChain, Cause::Encoding] {
        assert!(causes[..4].contains(&want), "{want:?} missing from top 4: {causes:?}");
    }
}

/// A gap that the counterparty fills later with PossDupFlag=Y is recovery, not loss.
#[test]
fn recovered_gap_is_informational() {
    let dict = Dictionary::builtin("FIX.4.4").unwrap();
    let h = |mt: &str, from_us: bool, seq: u64| -> Vec<(u32, String)> {
        let (s, t) = if from_us { ("BUY", "SELL") } else { ("SELL", "BUY") };
        vec![(35, mt.into()), (49, s.into()), (56, t.into()), (34, seq.to_string()), (52, "20261218-09:30:00.000".into())]
    };
    let er = |seq: u64, eid: &str, et: &str, os: &str, lq: u32, cum: u32, possdup: bool| {
        let mut f = h("8", false, seq);
        if possdup {
            f.insert(4, (43, "Y".into()));
            f.push((122, "20261218-09:30:00.000".into()));
        }
        f.extend([(37, "B1".into()), (11, "C1".into()), (17, eid.into()), (150, et.into()), (39, os.into()), (55, "ACME".into()), (54, "1".into())]);
        if lq > 0 {
            f.extend([(32, lq.to_string()), (31, "10".into())]);
        }
        f.extend([(151, (300 - cum).to_string()), (14, cum.to_string()), (6, if cum > 0 { "10" } else { "0" }.into())]);
        f
    };
    let mut nos = h("D", true, 1);
    nos.extend([(11, "C1".into()), (55, "ACME".into()), (54, "1".into()), (60, "20261218-09:30:00.000".into()), (38, "300".into()), (40, "1".into())]);
    let mut rr = h("2", true, 2);
    rr.extend([(7, "2".into()), (16, "2".into())]);
    let msgs = [
        nos,
        er(1, "E1", "0", "0", 0, 0, false),
        // seq 2 (fill 100) lost; seq 3 arrives with CumQty 200
        er(3, "E3", "F", "1", 100, 200, false),
        rr,
        er(2, "E2", "F", "1", 100, 100, true),
        er(4, "E4", "F", "2", 100, 300, false),
    ];
    let log: String = msgs.iter().map(|m| encode("FIX.4.4", m, b'|') + "\n").collect();
    let (raw, vals) = fixdiag::load(&dict, &log);
    assert!(vals.iter().all(|v| v.issues.is_empty()), "{:?}", vals.iter().map(|v| &v.issues).collect::<Vec<_>>());
    let r = replay(&dict, &raw, &vals);
    assert!(r.findings.iter().all(|f| f.severity == Severity::Info), "{:#?}", r.findings);
    assert!(r.findings.iter().any(|f| f.kind == Kind::SeqGap));
    assert!(rank(&r).is_empty());
}

#[test]
fn bad_dictionary_reports_every_error() {
    let src = Dictionary::compile(fixdiag::dict::BUILTIN_FIX44).map(|_| ()).is_ok();
    assert!(src);
    let broken = fixdiag::dict::BUILTIN_FIX44
        .replace(r#"<field name="ClOrdID" required="Y"/>"#, r#"<field name="ClientOrderID" required="Y"/>"#)
        .replace(r#"<rule when="OrdType" in="2,4" require="Price"/>"#, r#"<rule when="OrdType" in="2,Z" require="Price"/>"#);
    let errs = Dictionary::compile(&broken).unwrap_err();
    let text: Vec<String> = errs.iter().map(|e| e.to_string()).collect();
    assert!(text.iter().any(|t| t.contains("'ClientOrderID' is not defined")), "{text:?}");
    assert!(text.iter().any(|t| t.contains("not valid OrdType enums")), "{text:?}");
}

/// A dirty copy of a clean session: everything still parses, and the only
/// cause reported is damage to the log itself.
#[test]
fn dirty_clean_log_blames_only_the_log() {
    for v in ["FIX.4.2", "FIX.4.4"] {
        let mut c = cfg(v, vec![]);
        c.orders = 3000;
        c.dirty = true;
        let g = generate(&c);
        let truncated = g.truth.iter().filter(|t| t.starts_with("truncated")).count();
        let dict = Dictionary::builtin(v).unwrap();
        let (_, r) = fixdiag::diagnose(&dict, &g.log);
        assert!(r.hygiene.noise_lines > 50, "{:?}", r.hygiene);
        assert!(r.hygiene.escaped_delims > 100);
        assert!(r.hygiene.multi_message_lines > 0);
        assert_eq!(r.hygiene.truncated, truncated);
        assert_eq!(r.hygiene.messages, g.messages);
        let causes: Vec<Cause> = rank(&r).iter().map(|x| x.cause).collect();
        assert!(causes.iter().all(|c| *c == Cause::LogDamage), "{v}: {causes:?}\n{:#?}", r.findings.iter().filter(|f| cause_of_is_not_log(&r, f)).take(5).collect::<Vec<_>>());
        if truncated > 0 {
            assert_eq!(causes, vec![Cause::LogDamage]);
        }
    }
}

fn cause_of_is_not_log(r: &Replay, f: &fixdiag::lifecycle::Finding) -> bool {
    fixdiag::rootcause::cause_of(f, r).is_some_and(|c| c != Cause::LogDamage)
}

#[test]
fn dirty_log_with_faults_still_ranks_the_fault() {
    for fault in [Fault::Gap, Fault::AvgPx, Fault::DupFill] {
        let mut c = cfg("FIX.4.4", vec![(fault, fault.default_rate() * 3.0)]);
        c.orders = 3000;
        c.dirty = true;
        let ranked = rank(&run(&c));
        assert_ne!(ranked[0].cause, Cause::LogDamage, "{fault:?}");
    }
}
