//! P04 benchmark-only adapter; same AgentBench semantics plus COUNT.
//! The optional loopback transport is only for a network-isolated container.
use diagonal_store::agents::{Action, AgentBook, Contract, Identity, Result};
use std::io::{self, BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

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
        ["COUNT", actor] => {
            let (rev, open, peers) = book.bench_counts(&who(actor)?)?;
            return Ok(format!("OK {rev} {open} {peers}"));
        }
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

fn channel(listener: &TcpListener, role: &str) -> io::Result<TcpStream> {
    let (mut socket, _) = listener.accept()?;
    socket.set_nodelay(true)?;
    let mut request = String::new();
    BufReader::new(&socket).read_line(&mut request)?;
    if request.trim_end() != role {
        return Err(io::Error::other("unexpected benchmark connection role"));
    }
    writeln!(socket, "READY")?;
    Ok(socket)
}

fn serve(book: AgentBook) -> io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 7658))?;
    let book = Arc::new(Mutex::new(book));
    loop {
        let mut notices = channel(&listener, "SUBSCRIBE")?;
        let mut feeds = channel(&listener, "FEEDS")?;
        let mut client = channel(&listener, "COMMAND")?;
        let reader = Arc::clone(&book);
        let worker = std::thread::spawn(move || -> io::Result<()> {
            for line in BufReader::new(feeds.try_clone()?).lines() {
                let line = line?;
                if !line.starts_with("WATCH ") {
                    return Err(io::Error::other("feed connection only accepts WATCH"));
                }
                let reply =
                    run(&mut reader.lock().unwrap(), &line).unwrap_or_else(|e| format!("ERR {e}"));
                writeln!(feeds, "{reply}")?;
            }
            Ok(())
        });
        let mut sent = book.lock().unwrap().bench_notice(TENANT).map_or(0, |n| n.0);
        for line in BufReader::new(client.try_clone()?).lines() {
            let line = line?;
            if line == "BARRIER" {
                writeln!(notices, "END")?;
                writeln!(client, "OK")?;
                continue;
            }
            let (reply, notice) = {
                let mut db = book.lock().unwrap();
                let reply = run(&mut db, &line).unwrap_or_else(|e| format!("ERR {e}"));
                let notice = db.bench_notice(TENANT).and_then(|(rev, a, b)| {
                    if rev <= sent {
                        return None;
                    }
                    sent = rev;
                    Some(format!("{rev} {a} {b}"))
                });
                (reply, notice)
            };
            if let Some(message) = notice {
                writeln!(notices, "{message}")?;
            }
            writeln!(client, "{reply}")?;
        }
        worker
            .join()
            .map_err(|_| io::Error::other("feed thread failed"))??;
    }
}

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args_os()
        .nth(1)
        .ok_or("expected data directory")?;
    let mut book = AgentBook::open(path)?;
    if std::env::args_os().nth(2).as_deref() == Some("--isolated-loopback".as_ref()) {
        return Ok(serve(book)?);
    }
    let mut stdout = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let reply = run(&mut book, &line?).unwrap_or_else(|e| format!("ERR {e}"));
        writeln!(stdout, "{reply}")?;
        stdout.flush()?;
    }
    Ok(())
}
