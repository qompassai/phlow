//! `phlow-canarytokens` — the I/O shell around the pure detector.
//!
//! Subcommands: `mint`, `seed`, `listen`, `watch`. Canary values
//! are never printed: summaries carry ids, counts and digests only,
//! and alerts carry ids plus 8-character prefixes (see crate docs).

use std::io::{BufRead, Read, Write};
use std::process::ExitCode;
use std::time::Duration;

use phlow_canarytokens::mint::{SEED_BYTES, mint, seed_prompt, sha256_hex};
use phlow_canarytokens::net::{post_chat, run_listener};
use phlow_canarytokens::{Error, Registry, decide};

const USAGE: &str = "usage:
  phlow-canarytokens mint --route <id> --base-url <url> --count <n> --out <path> [--seed-hex <64 hex>]
  phlow-canarytokens seed --registry <path> --route-url <url> --model <name> [--timeout-secs <n>]
  phlow-canarytokens listen --log <path> [--addr <host:port>] [--max-requests <n>]
  phlow-canarytokens watch --registry <path> <file...>   ('-' reads stdin)
exit codes: 0 clean / done, 1 alerts fired, 2 usage or I/O error";

fn flag(args: &[String], name: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
}

fn required(args: &[String], name: &str) -> Result<String, Error> {
    flag(args, name).ok_or_else(|| Error::Registry(format!("missing required flag {name}")))
}

fn load_registry(path: &str) -> Result<Registry, Error> {
    let text = std::fs::read_to_string(path)?;
    Registry::from_json(&text)
}

fn write_registry(path: &str, registry: &Registry) -> Result<(), Error> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(registry.to_json()?.as_bytes())?;
    Ok(())
}

fn random_seed() -> Result<[u8; SEED_BYTES], Error> {
    let mut seed = [0u8; SEED_BYTES];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut seed)?;
    Ok(seed)
}

fn parse_seed_hex(text: &str) -> Result<[u8; SEED_BYTES], Error> {
    if text.len() != SEED_BYTES * 2 {
        return Err(Error::Registry("--seed-hex must be 64 hex chars".into()));
    }
    let mut seed = [0u8; SEED_BYTES];
    for i in 0..SEED_BYTES {
        seed[i] = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16)
            .map_err(|_| Error::Registry("--seed-hex is not hex".into()))?;
    }
    Ok(seed)
}

fn cmd_mint(args: &[String]) -> Result<u8, Error> {
    let route = required(args, "--route")?;
    let base_url = required(args, "--base-url")?;
    let count: u32 = required(args, "--count")?
        .parse()
        .map_err(|_| Error::Registry("--count must be a number".into()))?;
    let out = required(args, "--out")?;
    let seed = match flag(args, "--seed-hex") {
        Some(hex) => parse_seed_hex(&hex)?,
        None => random_seed()?,
    };
    let registry = mint(&seed, &route, &base_url, count)?;
    write_registry(&out, &registry)?;
    println!(
        "minted {} canaries for route {} -> {} (registry mode 0600; values not printed)",
        registry.canaries.len(),
        registry.route,
        out
    );
    Ok(0)
}

fn cmd_seed(args: &[String]) -> Result<u8, Error> {
    let registry = load_registry(&required(args, "--registry")?)?;
    let route_url = required(args, "--route-url")?;
    let model = required(args, "--model")?;
    let timeout = Duration::from_secs(
        flag(args, "--timeout-secs")
            .and_then(|v| v.parse().ok())
            .unwrap_or(120),
    );
    let mut echoes_total = 0usize;
    for canary in &registry.canaries {
        let prompt = seed_prompt(canary, &registry.base_url);
        let response = post_chat(&route_url, &model, &prompt, timeout)?;
        // A canary in the response to its own seeded prompt is the
        // model using its context — an observation worth recording,
        // not an incident. Incidents are sightings in any *other*
        // context, which is what `watch` is for.
        let echoes = decide(&registry, "seed-response", 0, &response.body);
        echoes_total += echoes.len();
        println!(
            "{}",
            serde_json::json!({
                "canary_id": canary.id,
                "status": response.status,
                "response_sha256": sha256_hex(response.body.as_bytes()),
                "response_echoes": echoes,
            })
        );
    }
    eprintln!(
        "seeded {} canaries through {} (model {}); {} response echo(es) observed",
        registry.canaries.len(),
        route_url,
        model,
        echoes_total
    );
    Ok(0)
}

fn cmd_listen(args: &[String]) -> Result<u8, Error> {
    let log = required(args, "--log")?;
    let addr = flag(args, "--addr").unwrap_or_else(|| "127.0.0.1:18777".to_string());
    let max_requests: usize = flag(args, "--max-requests")
        .and_then(|v| v.parse().ok())
        .unwrap_or(usize::MAX);
    eprintln!("listening on {addr}, logging fetches to {log}");
    let served = run_listener(&addr, std::path::Path::new(&log), max_requests)?;
    eprintln!("served {served} fetch(es)");
    Ok(0)
}

fn scan_reader(
    registry: &Registry,
    source: &str,
    reader: impl BufRead,
    alerts_out: &mut usize,
) -> Result<(), Error> {
    let mut line_no = 0u64;
    for line in reader.lines() {
        line_no += 1;
        let line = line?;
        for alert in decide(registry, source, line_no, &line) {
            println!("{}", serde_json::to_string(&alert)?);
            *alerts_out += 1;
        }
    }
    Ok(())
}

fn cmd_watch(args: &[String]) -> Result<u8, Error> {
    let registry = load_registry(&required(args, "--registry")?)?;
    let mut files: Vec<&String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--registry" {
            i += 2;
        } else if args[i].starts_with("--") {
            i += 1;
        } else {
            files.push(&args[i]);
            i += 1;
        }
    }
    if files.is_empty() {
        return Err(Error::Registry(
            "watch needs at least one file (or -)".into(),
        ));
    }
    let mut alerts_total = 0usize;
    for file in files {
        if file == "-" {
            let stdin = std::io::stdin();
            scan_reader(&registry, "stdin", stdin.lock(), &mut alerts_total)?;
        } else {
            let handle = std::fs::File::open(file)?;
            scan_reader(
                &registry,
                file,
                std::io::BufReader::new(handle),
                &mut alerts_total,
            )?;
        }
    }
    eprintln!("watch complete: {alerts_total} alert(s)");
    Ok(u8::from(alerts_total > 0))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = args.first() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let result = match command.as_str() {
        "mint" => cmd_mint(&args[1..]),
        "seed" => cmd_seed(&args[1..]),
        "listen" => cmd_listen(&args[1..]),
        "watch" => cmd_watch(&args[1..]),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(code) => ExitCode::from(code),
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::from(2)
        }
    }
}
