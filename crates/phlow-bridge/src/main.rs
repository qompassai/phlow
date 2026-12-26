//! phlow-bridge CLI: build a continuation pack from a session file.
//!
//! Usage:
//!   phlow-bridge pack --from <claude|codex> --to <claude|codex> \
//!       --input <session.jsonl> --output <pack.md>
//!
//! Read-only on the input; the pack is written atomically (temp file +
//! rename) and never contains an unredacted field.

use std::process::ExitCode;

use phlow_bridge::{Backend, MAX_INPUT_BYTES, build_pack, parse};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("phlow-bridge: {e}");
            ExitCode::FAILURE
        }
    }
}

fn arg(args: &[String], name: &str) -> Result<String, String> {
    args.windows(2)
        .find(|w| w[0] == name)
        .map(|w| w[1].clone())
        .ok_or_else(|| format!("missing required argument {name}"))
}

fn run(args: &[String]) -> Result<(), String> {
    if args.first().map(String::as_str) != Some("pack") {
        return Err("usage: phlow-bridge pack --from <b> --to <b> --input <f> --output <f>".into());
    }
    let from = Backend::parse(&arg(args, "--from")?).map_err(|e| e.to_string())?;
    let to = Backend::parse(&arg(args, "--to")?).map_err(|e| e.to_string())?;
    let input_path = arg(args, "--input")?;
    let output_path = arg(args, "--output")?;

    let meta = std::fs::metadata(&input_path).map_err(|e| format!("stat {input_path}: {e}"))?;
    if meta.len() > MAX_INPUT_BYTES as u64 {
        return Err(format!(
            "input exceeds cap {MAX_INPUT_BYTES} bytes: {}",
            meta.len()
        ));
    }
    let input =
        std::fs::read_to_string(&input_path).map_err(|e| format!("read {input_path}: {e}"))?;
    let session = parse(from, &input).map_err(|e| e.to_string())?;
    let pack = build_pack(&session, to);

    let tmp = format!("{output_path}.tmp");
    std::fs::write(&tmp, &pack).map_err(|e| format!("write {tmp}: {e}"))?;
    std::fs::rename(&tmp, &output_path).map_err(|e| format!("rename to {output_path}: {e}"))?;
    println!(
        "pack written: {} turns, {} -> {} est tokens",
        session.turns.len(),
        phlow_bridge::est_tokens(&input),
        phlow_bridge::est_tokens(&pack)
    );
    Ok(())
}
