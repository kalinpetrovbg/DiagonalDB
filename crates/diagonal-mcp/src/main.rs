//! `diagonaldb-mcp`: DiagonalDB as an MCP server over stdio.
//!
//! ```text
//! diagonaldb-mcp [--data DIR] [--lanes N] [--placement diagonal|by-row|banded:K|pair-hash] [--plain] [--no-sync]
//! ```
//!
//! Reads one JSON-RPC message per line from stdin and writes one response
//! per line to stdout. Logs go to stderr.

use std::io::{self, BufRead, Write};
use std::process::ExitCode;

use diagonal_mcp::Server;
use diagonal_store::{Durability, Options, Placement, Store};

fn parse_placement(text: &str) -> Option<Placement> {
    let (kind, arg) = text.split_once(':').unwrap_or((text, ""));
    let n = || arg.parse::<usize>().ok();
    match kind {
        "diagonal" => Some(Placement::Diagonal),
        "by-row" => Some(Placement::ByRow),
        "banded" => n().map(Placement::Banded),
        "pair-hash" => Some(Placement::PairHash),
        _ => None,
    }
}

fn main() -> ExitCode {
    let mut dir = String::from("diagonaldb-data");
    let mut opts = Options::default();
    let mut plain = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| {
            args.next().unwrap_or_else(|| {
                eprintln!("diagonaldb-mcp: {name} needs a value");
                std::process::exit(2)
            })
        };
        match arg.as_str() {
            "--version" | "-V" => {
                println!("diagonaldb-mcp {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "--data" => dir = value("--data"),
            "--lanes" => match value("--lanes").parse() {
                Ok(n) => opts.lanes = n,
                Err(_) => {
                    eprintln!("diagonaldb-mcp: --lanes needs a number");
                    return ExitCode::from(2);
                }
            },
            "--placement" => match parse_placement(&value("--placement")) {
                Some(p) => opts.placement = p,
                None => {
                    eprintln!("diagonaldb-mcp: unknown placement");
                    return ExitCode::from(2);
                }
            },
            "--plain" => plain = true,
            "--no-sync" => opts.durability = Durability::Write,
            "--help" | "-h" => {
                eprintln!(
                    "diagonaldb-mcp [--data DIR] [--lanes N] \
                     [--placement diagonal|by-row|banded:K|pair-hash] [--plain] [--no-sync]"
                );
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("diagonaldb-mcp: unknown argument {other}");
                return ExitCode::from(2);
            }
        }
    }
    let opened = if plain {
        Store::open(&dir, opts)
    } else {
        Store::open_paired(&dir, opts)
    };
    let db = match opened {
        Ok(db) => db,
        Err(e) => {
            eprintln!("diagonaldb-mcp: cannot open {dir}: {e}");
            return ExitCode::FAILURE;
        }
    };
    eprintln!(
        "diagonaldb-mcp: serving {dir} ({} lanes, {})",
        db.lanes(),
        db.placement()
    );
    let mut server = Server::new(db);
    let stdout = io::stdout();
    for line in io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        if let Some(reply) = server.handle_line(&line) {
            let mut out = stdout.lock();
            if writeln!(out, "{reply}").and_then(|_| out.flush()).is_err() {
                break;
            }
        }
    }
    if let Err(e) = server.store().seal() {
        eprintln!("diagonaldb-mcp: seal on exit failed (the log still has every commit): {e}");
    }
    ExitCode::SUCCESS
}
