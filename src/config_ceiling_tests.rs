//! `Config::rate_ceiling_warnings`: a non-fatal warning when the scan settings can offer the server
//! more than a node may submit per minute (60). Child module of `config`.

use super::*;

const FIELD: &str = "scanning.max_observations_per_cycle";

fn valid_base_config() -> Config {
    let mut config = Config::default();
    config.api.key = "test-key".to_string();
    config.node.id = "test-node".to_string();
    config.node.location.latitude = 40.7128;
    config.node.location.longitude = -74.0060;
    config
}

fn config_with(cap: u32, interval: u32) -> Config {
    let mut config = valid_base_config();
    let s = config.scanning.as_mut().expect("default scanning section");
    s.max_observations_per_cycle = cap;
    s.interval_seconds = interval;
    config
}

#[test]
fn default_config_has_no_ceiling_warning() {
    let config = valid_base_config();
    let s = config.scanning.as_ref().unwrap();
    assert_eq!((s.max_observations_per_cycle, s.interval_seconds), (20, 30), "the shipped defaults");
    assert!(config.rate_ceiling_warnings().is_empty());
}

#[test]
fn cap_99_warns_once_and_names_60_and_429() {
    let w = config_with(99, 30).rate_ceiling_warnings();
    assert_eq!(w.len(), 1, "{w:?}");
    assert_eq!(w[0].field, FIELD);
    assert!(w[0].message.contains("60"), "{}", w[0].message);
    assert!(w[0].message.contains("429"), "{}", w[0].message);
}

#[test]
fn rate_warning_when_cycles_outrun_the_minute() {
    // 60 observations every 30 s is 120 per minute against a limit of 60: name the safe cap.
    let w = config_with(60, 30).rate_ceiling_warnings();
    assert_eq!(w.len(), 1, "{w:?}");
    assert_eq!(w[0].field, FIELD);
    assert!(w[0].message.contains("30"), "names the safe value: {}", w[0].message);
    assert!(w[0].message.contains("429"), "{}", w[0].message);
    // Exactly 60 per minute is allowed.
    assert!(config_with(30, 30).rate_ceiling_warnings().is_empty());
    assert!(config_with(60, 60).rate_ceiling_warnings().is_empty());
    assert!(config_with(60, 300).rate_ceiling_warnings().is_empty());
}

#[test]
fn cap_zero_unlimited_warns() {
    let w = config_with(0, 30).rate_ceiling_warnings();
    assert_eq!(w.len(), 1, "{w:?}");
    assert_eq!(w[0].field, FIELD);
    assert!(w[0].message.contains("60"), "{}", w[0].message);
    assert!(w[0].message.contains("429"), "{}", w[0].message);
}

#[test]
fn disabled_or_missing_scanning_has_no_warning() {
    let mut config = config_with(99, 30);
    config.scanning.as_mut().unwrap().enabled = false;
    assert!(config.rate_ceiling_warnings().is_empty());
    config.scanning = None;
    assert!(config.rate_ceiling_warnings().is_empty());
}

#[test]
fn a_zero_interval_is_left_to_validate() {
    // interval_seconds = 0 is already a validation error; the warning must not divide by it.
    let config = config_with(20, 0);
    assert!(config.rate_ceiling_warnings().is_empty());
    assert!(config.validate().is_err());
}

#[cfg(not(target_os = "android"))]
#[test]
fn warning_never_invalidates_the_config() {
    // Control: the config really does produce a warning ...
    let config = config_with(99, 30);
    assert!(!config.rate_ceiling_warnings().is_empty());
    // ... and it stays valid: a warning must never stop the scan loop (validate errors do).
    assert!(config.validate().is_ok());
    assert!(config.problems().is_empty());
    assert_eq!(crate::node_runtime::evaluate_config(&config).state, crate::node_runtime::ConfigState::Ok);
}
