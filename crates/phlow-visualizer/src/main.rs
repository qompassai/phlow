//! phlow-visualizer binary (Option 2, adopted 2026-12-20).
//!
//! Subcommands:
//! - `freeze --store DIR --out FILE` — freeze the native lane store
//!   into the shared fixture format, in-process.
//! - `probe` — run the startup terminal capability probe once and
//!   print its decision as JSON (route + reason + raw reply).
//! - `show --fixture FILE [--tick N] [--route kitty|cell-block]` —
//!   render one frame to the terminal, choosing the renderer by the
//!   startup probe unless --route forces it (the decision and its
//!   reason go to stderr; the frame goes to stdout).
//! - `render --fixture FILE --outdir DIR [--ticks N]` — render every
//!   surface artefact for the fixture (scene frames, filmstrips,
//!   atlas, terminal capture text, roster) and write `measures.json`.
//! - `synthetic --outdir DIR` — the same render for six synthetic
//!   lanes, one per native phase (clearly labelled; the live store's
//!   current population is all-terminal, so all-phase animation
//!   proof needs a synthetic pattern — the fixture itself is never
//!   padded with invented lanes).
//! - `web-assets --fixture FILE --outdir DIR` — the static assets the
//!   Leptos web stage consumes (fixture, atlas, HTMX fragments).

use phlow_attention::FocusBoard;
use phlow_attention::focus::Focus;
use phlow_attention::saliency::SaliencyInput;
use phlow_attention::snapshot::{Snapshot, TargetId};
use phlow_lanestatus::{LaneStatus, Phase, now_unix_ms};
use phlow_visualizer::fixture::Fixture;
use phlow_visualizer::model::AgentView;
use phlow_visualizer::probe::{ProbeOutcome, Route};
use phlow_visualizer::scene;
use phlow_visualizer::sprites::{self, Image};
use phlow_visualizer::term;
use phlow_visualizer::{png, sprites::strip};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn arg(args: &[String], name: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
}

fn phase_histogram(lanes: &[LaneStatus]) -> BTreeMap<String, usize> {
    let mut hist = BTreeMap::new();
    for lane in lanes {
        *hist.entry(lane.phase.as_str().to_owned()).or_insert(0) += 1;
    }
    hist
}

fn freeze(args: &[String]) -> Result<(), String> {
    let store = arg(args, "--store").ok_or("--store DIR required")?;
    let out = arg(args, "--out").ok_or("--out FILE required")?;
    let t0 = Instant::now();
    let fixture = Fixture::freeze(Path::new(&store), now_unix_ms())?;
    let read_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let json = fixture.to_json()?;
    std::fs::write(&out, &json).map_err(|e| format!("write {out}: {e}"))?;
    println!(
        "froze {} lanes from {} in {:.2} ms; phases: {:?}",
        fixture.lanes.len(),
        store,
        read_ms,
        phase_histogram(&fixture.lanes)
    );
    Ok(())
}

/// The attention leg of the native-fidelity measure: publish one
/// focus per fixture agent into phlow's own FocusBoard, in-process,
/// and read them back. Returns (published, read_back_equal).
fn attention_round_trip(fixture: &Fixture) -> Result<(usize, usize), String> {
    let mut input = SaliencyInput::quiet();
    input.named_in_task = true;
    let target = TargetId::new("trial/visualizer").map_err(|e| format!("target: {e:?}"))?;
    let snapshot =
        Snapshot::build(vec![(target, input)]).map_err(|e| format!("snapshot: {e:?}"))?;
    let mut board = FocusBoard::new();
    let mut published = 0usize;
    for (i, lane) in fixture.lanes.iter().enumerate() {
        let focus = Focus::derive(&lane.lane_id, &snapshot, (i + 1) as u64, None)
            .map_err(|e| format!("derive {}: {e:?}", lane.lane_id))?;
        board
            .publish(&lane.lane_id, focus)
            .map_err(|e| format!("publish {}: {e:?}", lane.lane_id))?;
        published += 1;
    }
    let mut equal = 0usize;
    for lane in &fixture.lanes {
        if let Some(focus) = board.get(&lane.lane_id)
            && focus.agent_id == lane.lane_id
            && focus.top().is_some()
        {
            equal += 1;
        }
    }
    Ok((published, equal))
}

fn render(fixture: &Fixture, outdir: &Path, ticks: usize) -> Result<serde_json::Value, String> {
    std::fs::create_dir_all(outdir).map_err(|e| format!("mkdir {}: {e}", outdir.display()))?;
    let views: Vec<AgentView> = fixture
        .lanes
        .iter()
        .map(|s| AgentView::from_status(s, fixture.frozen_unix_ms))
        .collect();

    // Measures: fixture load already happened in the caller; time the
    // render pipeline per frame, and a serialised round-trip of the
    // same records for contrast (what a client of the board pays).
    let mut frame_times = Vec::new();
    for tick in 0..ticks {
        let t0 = Instant::now();
        let img = scene::compose(&views, tick);
        frame_times.push(t0.elapsed().as_secs_f64() * 1000.0);
        let path = outdir.join(format!("frame-{tick:02}.png"));
        std::fs::write(&path, png::encode(&img)).map_err(|e| format!("write frame: {e}"))?;
    }
    let t0 = Instant::now();
    let scene0 = scene::compose(&views, 0);
    let term_text = term::half_blocks(&term::downscale(&scene0, 2));
    let term_ms = t0.elapsed().as_secs_f64() * 1000.0;
    std::fs::write(outdir.join("terminal.txt"), &term_text)
        .map_err(|e| format!("write terminal: {e}"))?;
    std::fs::write(outdir.join("roster.txt"), term::roster(&views))
        .map_err(|e| format!("write roster: {e}"))?;

    // Filmstrips + atlas (the web stage's sprite source).
    let mut strips: Vec<(usize, Image)> = Vec::new();
    let mut atlas_rows = Vec::new();
    for view in &views {
        let phase = Phase::parse(&view.native_phase).unwrap_or(Phase::Queued);
        let s = strip(&view.agent_id, phase);
        atlas_rows.push(serde_json::json!({
            "agent_id": view.agent_id,
            "native_phase": view.native_phase,
            "state": view.state.as_str(),
            "frames": sprites::frames_for(phase),
            "cell_w": sprites::CELL_W,
            "cell_h": sprites::CELL_H,
        }));
        let strip_path = outdir.join(format!("strip-{}.png", view.agent_id));
        std::fs::write(&strip_path, png::encode(&s)).map_err(|e| format!("write strip: {e}"))?;
        strips.push((phase as usize, s));
    }
    let atlas_w = strips.iter().map(|(_, s)| s.w).max().unwrap_or(0);
    let mut atlas = Image::new(atlas_w, sprites::CELL_H * strips.len().max(1));
    for (row, (_, s)) in strips.iter().enumerate() {
        atlas.blit(s, 0, row * sprites::CELL_H);
    }
    std::fs::write(outdir.join("atlas.png"), png::encode(&atlas))
        .map_err(|e| format!("write atlas: {e}"))?;
    std::fs::write(
        outdir.join("atlas.json"),
        serde_json::to_string_pretty(&serde_json::json!({ "rows": atlas_rows }))
            .map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("write atlas.json: {e}"))?;

    // Contrast measure: serialise + parse the same board as JSON.
    let t0 = Instant::now();
    let mut roundtrip_bytes = 0usize;
    for _ in 0..20 {
        let text = fixture.to_json()?;
        roundtrip_bytes = text.len();
        let _back: Fixture = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    }
    let roundtrip_ms = t0.elapsed().as_secs_f64() * 1000.0 / 20.0;

    let (published, read_back) = attention_round_trip(fixture)?;
    let avg_frame_ms = frame_times.iter().sum::<f64>() / frame_times.len().max(1) as f64;
    Ok(serde_json::json!({
        "lanes": views.len(),
        "phases": phase_histogram(&fixture.lanes),
        "ticks_rendered": ticks,
        "scene_frame_compose_avg_ms": avg_frame_ms,
        "terminal_render_ms": term_ms,
        "fixture_json_roundtrip_avg_ms": roundtrip_ms,
        "fixture_json_bytes": roundtrip_bytes,
        "attention_board": { "published": published, "read_back_equal": read_back },
    }))
}

fn render_cmd(args: &[String]) -> Result<(), String> {
    let fixture_path = arg(args, "--fixture").ok_or("--fixture FILE required")?;
    let outdir = arg(args, "--outdir").ok_or("--outdir DIR required")?;
    let ticks: usize = arg(args, "--ticks")
        .and_then(|v| v.parse().ok())
        .unwrap_or(12);
    let t0 = Instant::now();
    let fixture = Fixture::load(Path::new(&fixture_path))?;
    let load_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let mut measures = render(&fixture, Path::new(&outdir), ticks)?;
    measures["fixture_load_ms"] = serde_json::json!(load_ms);
    std::fs::write(
        Path::new(&outdir).join("measures.json"),
        serde_json::to_string_pretty(&measures).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("write measures: {e}"))?;
    println!(
        "{}",
        serde_json::to_string_pretty(&measures).map_err(|e| e.to_string())?
    );
    Ok(())
}

fn synthetic_cmd(args: &[String]) -> Result<(), String> {
    let outdir = arg(args, "--outdir").ok_or("--outdir DIR required")?;
    let phases = [
        ("synthetic-queued", Phase::Queued, "awaiting broker slot"),
        (
            "synthetic-running",
            Phase::Running,
            "cargo test --workspace",
        ),
        (
            "synthetic-waiting",
            Phase::Waiting,
            "broker queue: job g30-build ahead",
        ),
        (
            "synthetic-blocked",
            Phase::Blocked,
            "needs Owner ruling on fixture",
        ),
        ("synthetic-done", Phase::Done, "gate PASS 12/12"),
        ("synthetic-failed", Phase::Failed, "gate FAIL: 2 tests"),
    ];
    let lanes: Vec<LaneStatus> = phases
        .iter()
        .map(|(id, phase, step)| {
            LaneStatus::new(
                id,
                "SYNTHETIC all-phases pattern (not a real lane)",
                *phase,
                step,
                1_000,
            )
        })
        .collect();
    let fixture = Fixture {
        format: "phlow-visualizer-fixture/1".to_owned(),
        frozen_from: "synthetic".to_owned(),
        frozen_unix_ms: 2_000,
        lanes,
        corrupt_records: 0,
    };
    let dir = PathBuf::from(&outdir);
    let measures = render(&fixture, &dir, 12)?;
    std::fs::write(
        dir.join("SYNTHETIC.md"),
        "These lanes are SYNTHETIC — one per native phase — rendered only to prove every state's sprite loop. They are not fleet lanes and not part of the fixture.\n",
    )
    .map_err(|e| format!("write SYNTHETIC.md: {e}"))?;
    println!(
        "{}",
        serde_json::to_string_pretty(&measures).map_err(|e| e.to_string())?
    );
    Ok(())
}

fn web_assets_cmd(args: &[String]) -> Result<(), String> {
    let fixture_path = arg(args, "--fixture").ok_or("--fixture FILE required")?;
    let outdir = arg(args, "--outdir").ok_or("--outdir DIR required")?;
    let fixture = Fixture::load(Path::new(&fixture_path))?;
    let dir = PathBuf::from(&outdir);
    // Reuse the renderer for atlas + strips, into a scratch subdir.
    let scratch = dir.join("_render");
    render(&fixture, &scratch, 1)?;
    std::fs::copy(scratch.join("atlas.png"), dir.join("atlas.png"))
        .map_err(|e| format!("copy atlas: {e}"))?;
    std::fs::copy(scratch.join("atlas.json"), dir.join("atlas.json"))
        .map_err(|e| format!("copy atlas.json: {e}"))?;
    std::fs::copy(&fixture_path, dir.join("fixture.json"))
        .map_err(|e| format!("copy fixture: {e}"))?;

    // HTMX fragments: roster + per-agent inspector cards. HTMX swaps
    // these server-emitted fragments into the panels around the stage.
    let views: Vec<AgentView> = fixture
        .lanes
        .iter()
        .map(|s| AgentView::from_status(s, fixture.frozen_unix_ms))
        .collect();
    let mut roster = String::from("<ul class=\"roster\">\n");
    let mut inspector = String::new();
    for v in &views {
        roster.push_str(&format!(
            "<li data-agent=\"{id}\"><strong>{id}</strong> <em>{state}</em> <span>{phase}</span></li>\n",
            id = v.agent_id,
            state = v.state.as_str(),
            phase = v.native_phase
        ));
        inspector.push_str(&format!(
            "<article id=\"insp-{id}\"><h3>{id}</h3><p class=\"task\">{task}</p><p class=\"activity\">{act}</p><p class=\"meta\">state {state} · native {phase} · broker {broker}</p></article>\n",
            id = v.agent_id,
            task = v.task_label,
            act = v.activity,
            state = v.state.as_str(),
            phase = v.native_phase,
            broker = v.broker_state.as_deref().unwrap_or("-")
        ));
    }
    roster.push_str("</ul>\n");
    std::fs::write(dir.join("roster.html"), roster)
        .map_err(|e| format!("write roster.html: {e}"))?;
    std::fs::write(dir.join("inspector.html"), inspector)
        .map_err(|e| format!("write inspector.html: {e}"))?;
    println!("web assets in {}", dir.display());
    Ok(())
}

fn kitty_cmd(args: &[String]) -> Result<(), String> {
    let fixture_path = arg(args, "--fixture").ok_or("--fixture FILE required")?;
    let out = arg(args, "--out").ok_or("--out FILE required")?;
    let tick: usize = arg(args, "--tick")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let fixture = Fixture::load(Path::new(&fixture_path))?;
    let views: Vec<AgentView> = fixture
        .lanes
        .iter()
        .map(|s| AgentView::from_status(s, fixture.frozen_unix_ms))
        .collect();
    let img = scene::compose(&views, tick);
    let mut stream = phlow_visualizer::kitty::transmit_png(&png::encode(&img));
    stream.push_str("\r\n");
    stream.push_str(&term::roster(&views).replace('\n', "\r\n"));
    std::fs::write(&out, stream).map_err(|e| format!("write {out}: {e}"))?;
    println!(
        "kitty stream ({} bytes) in {out}",
        std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0)
    );
    Ok(())
}

fn probe_cmd() -> Result<(), String> {
    let outcome = phlow_visualizer::probe::probe_terminal();
    println!(
        "{}",
        serde_json::json!({
            "route": outcome.route.as_str(),
            "reason": outcome.reason,
            "response": outcome.response,
        })
    );
    Ok(())
}

fn show_cmd(args: &[String]) -> Result<(), String> {
    let fixture_path = arg(args, "--fixture").ok_or("--fixture FILE required")?;
    let tick: usize = arg(args, "--tick")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let fixture = Fixture::load(Path::new(&fixture_path))?;
    let views: Vec<AgentView> = fixture
        .lanes
        .iter()
        .map(|s| AgentView::from_status(s, fixture.frozen_unix_ms))
        .collect();
    let outcome = match arg(args, "--route").as_deref() {
        Some("kitty") => ProbeOutcome {
            route: Route::Kitty,
            reason: "forced by --route kitty (probe skipped)".to_owned(),
            response: None,
        },
        Some("cell-block") => ProbeOutcome {
            route: Route::CellBlock,
            reason: "forced by --route cell-block (probe skipped)".to_owned(),
            response: None,
        },
        Some(other) => {
            return Err(format!("--route {other}: expected kitty or cell-block"));
        }
        None => phlow_visualizer::probe::probe_terminal(),
    };
    eprintln!(
        "phlow-visualizer: route {} ({})",
        outcome.route.as_str(),
        outcome.reason
    );
    let img = scene::compose(&views, tick);
    let mut out = String::new();
    match outcome.route {
        Route::Kitty => {
            out.push_str(&phlow_visualizer::kitty::transmit_png(&png::encode(&img)));
            out.push_str("\r\n");
            out.push_str(&term::roster(&views).replace('\n', "\r\n"));
        }
        Route::CellBlock => {
            out.push_str(&term::half_blocks(&term::downscale(&img, 2)));
            out.push_str(&term::roster(&views));
        }
    }
    print!("{out}");
    std::io::Write::flush(&mut std::io::stdout()).map_err(|e| format!("flush stdout: {e}"))?;
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("freeze") => freeze(&args),
        Some("render") => render_cmd(&args),
        Some("synthetic") => synthetic_cmd(&args),
        Some("web-assets") => web_assets_cmd(&args),
        Some("kitty") => kitty_cmd(&args),
        Some("probe") => probe_cmd(),
        Some("show") => show_cmd(&args),
        _ => Err(
            "usage: phlow-visualizer <freeze|render|synthetic|web-assets|kitty|probe|show> [flags]"
                .to_owned(),
        ),
    };
    if let Err(e) = result {
        eprintln!("phlow-visualizer: {e}");
        std::process::exit(1);
    }
}
