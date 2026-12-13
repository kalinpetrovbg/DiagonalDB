//! Trusted line adapter for the deterministic, single-tenant benchmark.
//! Do not expose this protocol to network clients.
use diagonal_store::agents::{Action, AgentBook, Contract, Identity, Result};
use std::io::{self, BufRead, Write};

const TENANT: &str = "bench";

fn row(c: &Contract) -> String {
    let report = c
        .reported
        .as_ref()
        .map_or_else(|| "MISSING".into(), ToString::to_string);
    let deadline = c.deadline.map_or_else(|| "-".into(), |d| d.to_string());
    let status = format!("{:?}", c.status).to_ascii_uppercase();
    let reason = c
        .reason()
        .map_or_else(|| "-".into(), |r| format!("{r:?}").to_ascii_uppercase());
    format!(
        "{} {} {} {} {} {report} {deadline} exact-v1 {status} {reason}",
        c.revision, c.id, c.requester, c.executor, c.expected
    )
}

fn number(text: &str) -> Result<u64> {
    text.parse().map_err(|_| "SYNTAX")
}

fn run(book: &mut AgentBook, line: &str) -> Result<String> {
    let who = |s: &str| Identity::new(TENANT, s);
    let tokens: Vec<_> = line.split_ascii_whitespace().collect();
    let revision = match tokens.as_slice() {
        ["REGISTER", actor] => book.register(&who(actor)?)?,
        ["EDIT", actor, key, rest @ ..] => {
            book.apply(&who(actor)?, key, Action::try_from(rest)?)?
        }
        ["TICK", now] => {
            book.advance(TENANT, number(now)?)?;
            return Ok("OK".into());
        }
        ["GET", actor, id] => return Ok(row(book.contract(&who(actor)?, id)?)),
        ["READ", actor] => {
            let view = book.diagonal(&who(actor)?)?;
            let mut out = format!("OK {} {}", view.revision, view.affected_peers);
            for c in view.contracts {
                out.push('|');
                out.push_str(&row(&c));
            }
            return Ok(out);
        }
        ["WATCH", actor, cursor] => {
            let feed = book.changes_since(&who(actor)?, number(cursor)?)?;
            let mut out = format!("OK {}", feed.revision);
            for event in feed.events {
                out.push('|');
                out.push_str(&format!("{:?}", event.kind).to_ascii_uppercase());
                out.push(' ');
                out.push_str(&row(&event.contract));
            }
            return Ok(out);
        }
        ["LOG", lo, hi] => {
            let (lo, hi) = (number(lo)?, number(hi)?);
            if lo == 0 || lo > hi || hi - lo >= 256 {
                return Err("SYNTAX");
            }
            let mut out = String::from("OK");
            for rev in lo..=hi {
                out.push_str(&format!("|{rev} {}", book.bench_record(TENANT, rev)?));
            }
            return Ok(out);
        }
        _ => return Err("SYNTAX"),
    };
    Ok(format!("OK {revision}"))
}

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args_os()
        .nth(1)
        .ok_or("expected data directory")?;
    let mut book = AgentBook::open(path)?;
    let mut stdout = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let reply = run(&mut book, &line?).unwrap_or_else(|e| format!("ERR {e}"));
        writeln!(stdout, "{reply}")?;
        stdout.flush()?;
    }
    Ok(())
}
