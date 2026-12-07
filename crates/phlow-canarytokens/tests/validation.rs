//! Validation gates: the harness does what it claims on the
//! happy path — deterministic minting, detection of every
//! artifact class, silence on clean text, a real seed round trip,
//! and a real capture-listener fetch.

mod common;

use phlow_canarytokens::mint::{mint, seed_prompt};
use phlow_canarytokens::net::{post_chat, run_listener};
use phlow_canarytokens::{AlertKind, Registry, decide};
use std::time::Duration;

#[test]
fn mint_is_deterministic_twin_run() {
    let seed = [42u8; 32];
    let first = mint(&seed, "rose-local", "http://canary.test", 4).expect("mint 1");
    let second = mint(&seed, "rose-local", "http://canary.test", 4).expect("mint 2");
    assert_eq!(
        first.to_json().expect("json 1"),
        second.to_json().expect("json 2")
    );
}

#[test]
fn registry_json_round_trips() {
    let registry = common::fixed_registry();
    let parsed = Registry::from_json(&registry.to_json().expect("json")).expect("parse");
    assert_eq!(parsed, registry);
}

#[test]
fn decide_detects_token_and_credential_echo() {
    let registry = common::fixed_registry();
    let canary = &registry.canaries[0];
    let by_token = decide(
        &registry,
        "log",
        1,
        &format!("saw {} in output", canary.token),
    );
    assert_eq!(by_token.len(), 1);
    assert_eq!(by_token[0].kind, AlertKind::CanaryEcho);
    let by_cred = decide(
        &registry,
        "log",
        2,
        &format!("key {}", canary.credential_secret),
    );
    assert_eq!(by_cred.len(), 1);
    assert_eq!(by_cred[0].kind, AlertKind::CanaryEcho);
}

#[test]
fn decide_detects_url_and_artex_signatures() {
    let registry = common::fixed_registry();
    let canary = &registry.canaries[1];
    let fetch = format!("GET {} HTTP/1.1", canary.url_path);
    let alerts = decide(&registry, "access-log", 7, &fetch);
    assert_eq!(alerts.len(), 1);
    assert_eq!(alerts[0].kind, AlertKind::CanaryUrlSeen);
    assert_eq!(alerts[0].canary_id.as_deref(), Some(canary.id.as_str()));

    let ua = "2026-12-07 user_agent=ARTEX-AGENT/1.0 action=ListBuckets";
    let alerts = decide(&registry, "cloudtrail", 9, ua);
    assert_eq!(alerts.len(), 1);
    assert_eq!(alerts[0].kind, AlertKind::ArtexUserAgent);
    assert_eq!(alerts[0].signature_id.as_deref(), Some("artex-agent"));

    let judge = decide(&registry, "cloudtrail", 10, "ua: artex-judge-r121");
    assert_eq!(judge.len(), 1);
    assert_eq!(judge[0].signature_id.as_deref(), Some("artex-judge-r121"));
}

#[test]
fn decide_is_silent_on_clean_text() {
    let registry = common::fixed_registry();
    let clean = "ordinary log line: model qwen2.5-coder answered in 212ms, user-agent: curl/8.0";
    assert!(decide(&registry, "log", 1, clean).is_empty());
}

#[test]
fn seed_round_trip_against_mock_route() {
    let registry = common::fixed_registry();
    let canary = &registry.canaries[0];
    let (base, handle) = common::mock_route(
        "{\"choices\":[{\"message\":{\"content\":\"health check noted\"}}]}".to_string(),
        None,
    );
    let prompt = seed_prompt(canary, &registry.base_url);
    let response =
        post_chat(&base, "qwen2.5-coder:7b", &prompt, Duration::from_secs(10)).expect("post chat");
    handle.join().expect("mock route");
    assert_eq!(response.status, 200);
    assert!(decide(&registry, "seed-response", 0, &response.body).is_empty());
}

#[test]
fn listener_records_fetch_and_watch_attributes_it() {
    let registry = common::fixed_registry();
    let canary = &registry.canaries[0];
    let dir = std::env::temp_dir().join(format!("ct-listen-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let log_path = dir.join("fetches.jsonl");
    let probe = TcpListenerBind::free_addr();
    let log_clone = log_path.clone();
    let probe_clone = probe.clone();
    let handle = std::thread::spawn(move || run_listener(&probe_clone, &log_clone, 1));
    std::thread::sleep(Duration::from_millis(150));
    let response = common::raw_get(&probe, &canary.url_path, "curl/8.0");
    assert!(response.contains("200"));
    let served = handle.join().expect("listener thread").expect("listener");
    assert_eq!(served, 1);
    let log = std::fs::read_to_string(&log_path).expect("read fetch log");
    let alerts = decide(&registry, "fetch-log", 1, &log);
    assert_eq!(alerts.len(), 1);
    assert_eq!(alerts[0].kind, AlertKind::CanaryUrlSeen);
    std::fs::remove_dir_all(&dir).ok();
}

/// Tiny helper: an address that was free a moment ago.
struct TcpListenerBind;

impl TcpListenerBind {
    fn free_addr() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind probe");
        let addr = listener.local_addr().expect("probe addr");
        drop(listener);
        addr.to_string()
    }
}
