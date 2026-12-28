//! Stored-graph commands and the `phlow run --graph` hand-off.
//!
//! `graph publish` and `graph check` are served from the graph store
//! alone (no model runtime is built for them, on the Timeskip and
//! LaneStatus precedent). `run --graph` loads and admits the bundle
//! before the runtime is built, renders the admitted plan as one
//! bounded task, and hands that task to the shared
//! planner → coder → reviewer runtime exactly as a bare `run` hands
//! over its task words — the graph grants no trust, names no
//! commands, and changes no check configuration. Node parameters are
//! data rendered into the task text, never argv.

use std::path::Path;

use phlow_config::{
    Admission, LoadedGraph, PlanStep, StalePolicy, load_graph, load_graph_document, save_graph,
};
use phlow_tools::python_json_dumps;
use serde_json::{Value, json};

use crate::cli::GraphCommands;

/// Largest rendered graph task accepted, in characters. Matches the
/// widest `agent.max_task_chars` the operator config schema allows;
/// the runtime enforces the configured bound again on its side.
const GRAPH_TASK_CHARS_MAX: usize = 100_000;

/// Serve `phlow graph publish` / `phlow graph check`. Returns the
/// process exit code; load and store refusals are `Err` (the caller
/// renders them as usage errors, exit 2).
pub fn run_graph_command(action: &GraphCommands) -> Result<i32, String> {
    match action {
        GraphCommands::Publish { document, out } => {
            let doc = load_graph_document(document).map_err(|err| err.to_string())?;
            let published = doc.publish().map_err(|err| err.to_string())?;
            save_graph(out, &doc, &published).map_err(|err| err.to_string())?;
            let report = json!({
                "status": "ok",
                "bundle": out.display().to_string(),
                "source_digest": published.source_digest(),
                "plan_steps": published.plan().len(),
            });
            println!("{}", python_json_dumps(&report));
            Ok(0)
        }
        GraphCommands::Check { bundle } => {
            let loaded = load_graph(bundle).map_err(|err| err.to_string())?;
            let current_digest = loaded.doc().digest();
            let published_digest = loaded.published().source_digest().to_owned();
            let current = current_digest == published_digest;
            let report = json!({
                "status": if current { "ok" } else { "stale" },
                "state": if current { "current" } else { "stale" },
                "published_digest": published_digest,
                "current_digest": current_digest,
            });
            println!("{}", python_json_dumps(&report));
            Ok(if current { 0 } else { 1 })
        }
    }
}

/// A loaded graph plus its admission receipt.
pub struct AdmittedGraph {
    /// The stored pair, exactly as loaded.
    pub loaded: LoadedGraph,
    /// The admission receipt: which form runs, and whether it is stale.
    pub admission: Admission,
}

/// Load a bundle and admit it under the staleness law. The default
/// policy refuses a stale graph; `admit_stale` selects the grammar's
/// named `UseStaleKnowingly` policy. Any refusal (store or staleness)
/// is an `Err` naming the cause — a graph never silently runs.
pub fn load_and_admit(path: &Path, admit_stale: bool) -> Result<AdmittedGraph, String> {
    let loaded = load_graph(path).map_err(|err| err.to_string())?;
    let policy = if admit_stale {
        StalePolicy::UseStaleKnowingly
    } else {
        StalePolicy::RefuseStale
    };
    let admission = loaded
        .published()
        .admit(loaded.doc(), policy)
        .map_err(|err| err.to_string())?;
    Ok(AdmittedGraph { loaded, admission })
}

/// Render the admitted plan as one bounded task for the shared
/// runtime. Steps render in plan order (the dependency order). A
/// joint step is one invocation; a per-item step names its body and
/// the item list — the run's task words — and refuses by name when no
/// items were given, instead of silently running zero times.
pub fn render_task(graph: &AdmittedGraph, words: &[String]) -> Result<String, String> {
    let doc = graph.loaded.doc();
    let mut lines: Vec<String> = vec![
        "Run the workflow graph plan below, in order, as one bounded task.".to_owned(),
        format!(
            "Graph published digest: {}. Current document digest: {}. Stale: {}.",
            graph.admission.published_digest, graph.admission.current_digest, graph.admission.stale
        ),
    ];
    for (index, step) in graph.loaded.published().plan().iter().enumerate() {
        let n = index + 1;
        match step {
            PlanStep::Joint { node } => {
                let mut line = format!("Step {n} (joint): run node {node}.");
                if let Some(spec) = doc.node(node) {
                    for (key, value) in spec.params() {
                        line.push_str(&format!(" Parameter {key}: {value}."));
                    }
                }
                lines.push(line);
            }
            PlanStep::PerItem { loop_node, body } => {
                if words.is_empty() {
                    return Err(format!(
                        "graph run: per-item step for loop {loop_node:?} (body {body:?}) needs \
                         items; pass task words after the graph bundle path"
                    ));
                }
                let items: Vec<String> = words
                    .iter()
                    .enumerate()
                    .map(|(i, word)| format!("{}: {word}", i + 1))
                    .collect();
                lines.push(format!(
                    "Step {n} (per-item): loop {loop_node}: run body step {body} once for each \
                     item, in order. Items: {}.",
                    items.join("; ")
                ));
            }
        }
    }
    if !words.is_empty() {
        lines.push(format!("Run context: {}", words.join(" ")));
    }
    let rendered = lines.join("\n");
    if rendered.chars().count() > GRAPH_TASK_CHARS_MAX {
        return Err(format!(
            "graph run: rendered task exceeds the {GRAPH_TASK_CHARS_MAX}-character task bound"
        ));
    }
    Ok(rendered)
}

/// The `graph` object inserted into a graph run's report: the
/// admission receipt, so a knowingly-stale run carries the fact in
/// its report, not in a log line.
pub fn graph_report_fields(admission: &Admission, plan_steps: usize) -> Value {
    json!({
        "published_digest": admission.published_digest,
        "current_digest": admission.current_digest,
        "stale": admission.stale,
        "plan_steps": plan_steps,
    })
}
