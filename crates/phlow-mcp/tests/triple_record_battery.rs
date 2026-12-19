//! Gate-triple recording battery (typed-plans corpus growth):
//! the MCP seed-corpus generator. A scripted multi-step `phlow_*`
//! session runs through the real `McpServer` dispatch with a
//! trajectory gate and a recorder installed; the assembled
//! corpus is asserted for the shapes the corpus measurement
//! found missing (multi-step plans, `phlow_*` plans, trajectory-
//! caused downstream blocks, an allowed-but-failed execution).
//! When `PHLOW_TRIPLE_SEED_MCP` names a path, the run also
//! writes the assembled corpus there (the seed-generation run);
//! the assertions hold either way.

use std::sync::Arc;

use phlow_mcp::triple_record::{TripleRecorder, assemble_corpus, corpus_to_string};
use phlow_mcp::{CallOutcome, FakeRuntime, McpServer, TrajectoryGate};
use serde_json::{Value, json};

/// The trajectory battery's policy: `phlow_run` / `phlow_check`
/// record a spent effect and exclude it (the cap shape), and
/// `phlow_attention_decide` requires the run effect (the
/// enablement shape). Every catalog tool has a contract.
const POLICY: &str = r#"
version = 1

[[tools]]
name = "phlow_status"

[[tools]]
name = "phlow_check"
effects = ["check-spent"]
requires = { effects_excludes = ["check-spent"] }

[[tools]]
name = "phlow_run"
effects = ["run-spent"]
requires = { effects_excludes = ["run-spent"] }

[[tools]]
name = "phlow_attention_publish"

[[tools]]
name = "phlow_attention_focus"

[[tools]]
name = "phlow_attention_alignment"

[[tools]]
name = "phlow_attention_decide"
requires = { effects_contains = ["run-spent"] }

[[tools]]
name = "phlow_attention_lease"
"#;

fn gate() -> TrajectoryGate {
    TrajectoryGate::from_toml(POLICY).expect("seed policy loads with full coverage")
}

fn executed(outcome: &CallOutcome) -> bool {
    matches!(
        outcome,
        CallOutcome::Result {
            is_error: false,
            ..
        }
    )
}

fn refused(outcome: &CallOutcome) -> bool {
    match outcome {
        CallOutcome::Result { result, .. } => result["isError"] == json!(true),
        CallOutcome::Refusal { .. } => true,
    }
}

fn read_lines(path: &std::path::Path) -> Vec<String> {
    let text = std::fs::read_to_string(path).expect("record file reads");
    text.lines().map(str::to_owned).collect()
}

#[test]
fn triple_record_seedgen_mcp() {
    let dir = std::env::temp_dir().join(format!("phlow-triple-seed-mcp-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("seed dir");
    let record_path = dir.join("mcp-records.jsonl");
    let _ = std::fs::remove_file(&record_path);
    let recorder = Arc::new(TripleRecorder::open(&record_path).expect("recorder opens"));

    // Main session: recorder installed after the gate (the
    // serve() order).
    let mut server = McpServer::new(FakeRuntime::ok());
    server.set_trajectory_gate(gate());
    server.set_triple_recorder(Arc::clone(&recorder), "seed-mcp".to_string());

    let decide_args = json!({"agent_id": "coder-1"});
    // 1: the effect-gated call is refused before the effect.
    let before = server.call_tool("phlow_attention_decide", &decide_args, Some("seed-client"));
    assert!(
        refused(&before),
        "decide is refused before run-spent: {before:?}"
    );
    // 2: a plain status call executes.
    let status = server.call_tool("phlow_status", &json!({}), Some("seed-client"));
    assert!(executed(&status), "status executes: {status:?}");
    // 3: the run records the enabling effect.
    let run = server.call_tool(
        "phlow_run",
        &json!({"task": "seed the corpus"}),
        Some("seed-client"),
    );
    assert!(executed(&run), "run executes: {run:?}");
    // 4: the gated call is enabled now.
    let after = server.call_tool("phlow_attention_decide", &decide_args, Some("seed-client"));
    assert!(!refused(&after), "decide is no longer refused: {after:?}");
    // 5: the identical run is refused by the spent-effect cap —
    // a block only the trajectory explains.
    let again = server.call_tool(
        "phlow_run",
        &json!({"task": "seed the corpus"}),
        Some("seed-client"),
    );
    assert!(
        refused(&again),
        "second run is refused by the cap: {again:?}"
    );
    // 6: the check cap, same shape.
    let check = server.call_tool("phlow_check", &json!({}), Some("seed-client"));
    assert!(executed(&check), "check executes: {check:?}");
    let check_again = server.call_tool("phlow_check", &json!({}), Some("seed-client"));
    assert!(
        refused(&check_again),
        "second check is refused: {check_again:?}"
    );
    server.close();

    // Second server: the failing runtime — an allowed call whose
    // execution fails. The recorder is installed BEFORE the gate
    // here, proving the configuration order does not matter.
    let failing = FakeRuntime {
        fail_with: Some("seeded runtime failure".to_string()),
        ..FakeRuntime::ok()
    };
    let mut server2 = McpServer::new(failing);
    server2.set_triple_recorder(Arc::clone(&recorder), "seed-mcp".to_string());
    server2.set_trajectory_gate(gate());
    let failed = server2.call_tool("phlow_status", &json!({}), Some("seed-fail"));
    assert!(
        !executed(&failed),
        "the failing runtime does not execute: {failed:?}"
    );
    server2.close();

    assert_eq!(recorder.dropped(), 0, "no record may be dropped");
    let raw_lines = read_lines(&record_path);
    let lines: Vec<Value> = raw_lines
        .iter()
        .map(|line| serde_json::from_str(line).expect("record line parses"))
        .collect();
    let proposals = lines.iter().filter(|l| l["kind"] == "proposal").count();
    let executions = lines.iter().filter(|l| l["kind"] == "execution").count();
    let ends = lines.iter().filter(|l| l["kind"] == "session_end").count();
    assert_eq!(
        proposals, 8,
        "seven main-session calls plus the failing one"
    );
    assert_eq!(executions, 8, "every proposal resolves");
    assert_eq!(ends, 2, "one session end per caller session");

    let triples = assemble_corpus(&raw_lines);
    assert_eq!(triples.len(), 8);
    assert!(
        triples.iter().all(|t| t["face"] == "mcp"),
        "the MCP face stamps its triples"
    );
    assert!(
        triples.iter().all(|t| t["action"]["name"]
            .as_str()
            .unwrap_or("")
            .starts_with("phlow_")),
        "every triple is a phlow_* plan step"
    );
    let main_session: Vec<&Value> = triples
        .iter()
        .filter(|t| t["session"] == "seed-client")
        .collect();
    assert_eq!(main_session.len(), 7);
    assert!(
        main_session
            .iter()
            .all(|t| t["downstream"]["session_proposals"] == json!(7)),
        "the main session is a seven-step plan"
    );
    let blocks = main_session
        .iter()
        .filter(|t| t["verdict"]["decision"] == "block")
        .count();
    assert_eq!(blocks, 3, "the pre-effect decide and the two cap refusals");
    let downstream = main_session
        .iter()
        .filter(|t| t["downstream"]["later_block"] == true)
        .count();
    assert_eq!(
        downstream, 6,
        "all but the final step precede a later block"
    );
    let failed_triples: Vec<&Value> = triples
        .iter()
        .filter(|t| t["execution"]["outcome"] == "failed")
        .collect();
    assert_eq!(
        failed_triples.len(),
        2,
        "the enabled decide call's tool error and the failing runtime's call"
    );
    assert_eq!(
        failed_triples
            .iter()
            .filter(|t| t["session"] == json!("seed-fail"))
            .count(),
        1,
        "exactly one failure belongs to the failing runtime"
    );
    assert!(
        triples.iter().all(|t| t["human_label"].is_null()),
        "no human verdicts exist in scripted traffic"
    );

    if let Ok(out) = std::env::var("PHLOW_TRIPLE_SEED_MCP") {
        std::fs::write(&out, corpus_to_string(&triples)).expect("seed corpus writes");
    }
}
