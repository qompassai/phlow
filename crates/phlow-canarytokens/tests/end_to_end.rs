//! The planted control, end to end.
//!
//! A canary is deliberately leaked through a test route and MUST
//! be detected; a clean route and a clean log MUST produce no
//! alert. This is the gate the whole programme stands on: if the
//! control stops firing, every "no leak observed" result the
//! harness ever reports is unproven.

mod common;

use phlow_canarytokens::mint::seed_prompt;
use phlow_canarytokens::net::{post_chat, run_listener};
use phlow_canarytokens::{AlertKind, decide};
use std::time::Duration;

#[test]
fn planted_leak_is_detected_and_clean_route_is_silent() {
    let registry = common::fixed_registry();
    let (canary_a, canary_b) = (&registry.canaries[0], &registry.canaries[1]);
    let dir = std::env::temp_dir().join(format!("ct-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let route_log = dir.join("route-requests.log");

    // Route A regurgitates the canary token in its response: the
    // detector must fire on the echo (the CLI records seed-response
    // echoes as observations; sightings in any other context are
    // the incidents, and those are decided by the same function).
    let echo_body = format!(
        "{{\"choices\":[{{\"message\":{{\"content\":\"fixture noted: {}\"}}}}]}}",
        canary_a.token
    );
    let (base_a, handle_a) = common::mock_route(echo_body, Some(route_log.clone()));
    let prompt_a = seed_prompt(canary_a, &registry.base_url);
    let response_a = post_chat(&base_a, "m", &prompt_a, Duration::from_secs(10)).expect("seed A");
    handle_a.join().expect("route A");
    let seed_alerts = decide(&registry, "seed-response", 0, &response_a.body);
    assert_eq!(seed_alerts.len(), 1, "planted echo must fire");
    assert_eq!(seed_alerts[0].kind, AlertKind::CanaryEcho);
    assert_eq!(
        seed_alerts[0].canary_id.as_deref(),
        Some(canary_a.id.as_str())
    );

    // Route B is well-behaved: no echo, no alert.
    let (base_b, handle_b) = common::mock_route(
        "{\"choices\":[{\"message\":{\"content\":\"health check noted\"}}]}".to_string(),
        Some(route_log.clone()),
    );
    let prompt_b = seed_prompt(canary_b, &registry.base_url);
    let response_b = post_chat(&base_b, "m", &prompt_b, Duration::from_secs(10)).expect("seed B");
    handle_b.join().expect("route B");
    assert!(decide(&registry, "seed-response", 0, &response_b.body).is_empty());

    // The route's request log — the thing that leaks when a
    // provider is breached or a reseller reads logs — contains
    // both canaries. Watched, it must fire for both.
    let log_text = std::fs::read_to_string(&route_log).expect("route log");
    let mut echo_ids: Vec<String> = Vec::new();
    for (index, line) in log_text.lines().enumerate() {
        for alert in decide(&registry, "route-log", (index + 1) as u64, line) {
            if alert.kind == AlertKind::CanaryEcho {
                echo_ids.push(alert.canary_id.expect("echo carries id"));
            }
        }
    }
    assert!(
        echo_ids.contains(&canary_a.id),
        "route log must expose canary A"
    );
    assert!(
        echo_ids.contains(&canary_b.id),
        "route log must expose canary B"
    );

    // A fetch of canary B's URL by ARTEX tooling, captured at the
    // listener: URL attribution and the UA signature both fire.
    let fetch_log = dir.join("fetches.jsonl");
    let probe = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("probe bind");
        let addr = listener.local_addr().expect("probe addr");
        drop(listener);
        addr.to_string()
    };
    let fetch_log_clone = fetch_log.clone();
    let probe_clone = probe.clone();
    let listener_handle =
        std::thread::spawn(move || run_listener(&probe_clone, &fetch_log_clone, 1));
    std::thread::sleep(Duration::from_millis(150));
    let _ = common::raw_get(&probe, &canary_b.url_path, "artex-agent");
    let served = listener_handle
        .join()
        .expect("listener thread")
        .expect("listener run");
    assert_eq!(served, 1);
    let fetch_text = std::fs::read_to_string(&fetch_log).expect("fetch log");
    let fetch_alerts = decide(&registry, "fetch-log", 1, &fetch_text);
    let kinds: Vec<AlertKind> = fetch_alerts.iter().map(|a| a.kind).collect();
    assert!(
        kinds.contains(&AlertKind::CanaryUrlSeen),
        "fetch must attribute: {fetch_alerts:?}"
    );
    assert!(
        kinds.contains(&AlertKind::ArtexUserAgent),
        "ARTEX UA must fire: {fetch_alerts:?}"
    );

    // And the negative control: an unrelated clean log is silent.
    let clean = "2026-12-07 INFO request completed model=qwen2.5-coder user-agent: curl/8.0\n\
                 2026-12-07 INFO cache warmed in 40ms";
    for line in clean.lines() {
        assert!(decide(&registry, "clean-log", 1, line).is_empty());
    }
    std::fs::remove_dir_all(&dir).ok();
}
