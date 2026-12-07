//! Adversarial gates: malformed registries are refused, unsafe
//! routes are refused by name, failures are errors (never
//! panics), and alerts never leak a full canary value.

mod common;

use phlow_canarytokens::mint::mint;
use phlow_canarytokens::net::post_chat;
use phlow_canarytokens::{MAX_CANARIES, MAX_LINE_BYTES, Registry, decide};
use std::time::Duration;

#[test]
fn mint_refuses_bad_inputs() {
    let seed = [1u8; 32];
    assert!(mint(&seed, "Bad Route!", "http://canary.test", 1).is_err());
    assert!(mint(&seed, "ok-route", "", 1).is_err());
    assert!(mint(&seed, "ok-route", "http://canary.test", 0).is_err());
    assert!(
        mint(
            &seed,
            "ok-route",
            "http://canary.test",
            (MAX_CANARIES + 1) as u32
        )
        .is_err()
    );
    // A base_url so long the prompt exceeds its bound refuses.
    let long_base = format!("http://{}", "a".repeat(900));
    assert!(mint(&seed, "ok-route", &long_base, 1).is_err());
}

#[test]
fn registry_refuses_unknown_fields_and_bad_version() {
    let registry = common::fixed_registry();
    let mut value: serde_json::Value =
        serde_json::from_str(&registry.to_json().expect("json")).expect("value");
    value["surprise"] = serde_json::json!(true);
    assert!(Registry::from_json(&value.to_string()).is_err());
    value["surprise"] = serde_json::Value::Null;
    // (serde_json keeps the key with a null value; still unknown.)
    assert!(Registry::from_json(&value.to_string()).is_err());

    let mut bad_version: serde_json::Value =
        serde_json::from_str(&registry.to_json().expect("json")).expect("value");
    bad_version["version"] = serde_json::json!(99);
    assert!(Registry::from_json(&bad_version.to_string()).is_err());
}

#[test]
fn registry_refuses_duplicate_ids() {
    let mut registry = common::fixed_registry();
    registry.canaries[1].id = registry.canaries[0].id.clone();
    assert!(registry.validate().is_err());
}

#[test]
fn seed_refuses_https_by_name() {
    let err = post_chat("https://example.com", "m", "p", Duration::from_secs(5))
        .expect_err("https must refuse");
    assert!(err.to_string().contains("refusing non-http"), "got: {err}");
}

#[test]
fn seed_to_dead_port_is_an_error_not_a_panic() {
    let result = post_chat("http://127.0.0.1:1", "m", "p", Duration::from_secs(5));
    assert!(result.is_err());
}

#[test]
fn alerts_never_carry_a_full_canary_value() {
    let registry = common::fixed_registry();
    let canary = &registry.canaries[0];
    let alerts = decide(&registry, "log", 1, &canary.token);
    assert_eq!(alerts.len(), 1);
    assert_eq!(alerts[0].matched_prefix.len(), 8);
    assert_ne!(alerts[0].matched_prefix, canary.token);
    let serialized = serde_json::to_string(&alerts).expect("alert json");
    assert!(!serialized.contains(&canary.token));
    assert!(!serialized.contains(&canary.credential_secret));
}

#[test]
fn decide_truncates_oversized_lines_without_panicking() {
    let registry = common::fixed_registry();
    let canary = &registry.canaries[0];
    // Canary beyond the scan bound: honestly not seen.
    let mut beyond = "x".repeat(MAX_LINE_BYTES + 16);
    beyond.push_str(&canary.token);
    assert!(decide(&registry, "log", 1, &beyond).is_empty());
    // Canary inside the bound in a long line: still seen.
    let mut inside = canary.token.clone();
    inside.push_str(&"y".repeat(MAX_LINE_BYTES + 16));
    assert_eq!(decide(&registry, "log", 1, &inside).len(), 1);
}
