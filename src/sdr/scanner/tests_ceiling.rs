//! The per-cycle observation cap follows the server's per-minute ceiling once a 429 has taught it
//! to the daemon (strongest signals are kept; the configured cap is never raised). Child module of
//! `scanner` (private items); no hardware is touched.

use super::*;

#[test]
fn effective_cycle_cap_table() {
    // (configured, ceiling, interval_secs) -> cap
    let table: [(u32, Option<u32>, u32, u32); 7] = [
        (20, None, 30, 20),       // no ceiling known: the configured cap, untouched
        (99, None, 30, 99),
        (99, Some(60), 30, 30),   // 60 per minute at one cycle per 30 s is 30 per cycle
        (99, Some(60), 60, 60),
        (99, Some(60), 300, 60),  // a long interval never raises the cap above the ceiling itself
        (20, Some(60), 30, 20),   // already under the limit: unchanged
        (0, Some(60), 30, 30),    // "unlimited" becomes the limit
    ];
    for (configured, ceiling, interval, want) in table {
        assert_eq!(effective_cycle_cap(configured, ceiling, interval), want, "({configured}, {ceiling:?}, {interval})");
    }
    // A zero interval must not panic or produce a zero cap.
    assert!(effective_cycle_cap(99, Some(60), 0) >= 1);
}

fn scanner_with_cap(cap: u32) -> (Scanner, ScanningConfig) {
    let cfg = ScanningConfig { max_observations_per_cycle: cap, ..ScanningConfig::default() };
    (Scanner::new(&cfg, -30.0), cfg)
}

#[test]
fn scanner_cap_follows_the_learned_ceiling_and_survives_a_plan_change() {
    let (mut scanner, cfg) = scanner_with_cap(99);
    assert_eq!(scanner.cycle_cap(), 99);
    scanner.set_rate_ceiling(Some(60));
    assert_eq!(scanner.cycle_cap(), 30, "default interval is 30 s");
    scanner.apply_plan(&cfg);
    assert_eq!(scanner.cycle_cap(), 30, "a config re-apply must not forget the ceiling");
    scanner.set_rate_ceiling(None);
    assert_eq!(scanner.cycle_cap(), 99);
}
