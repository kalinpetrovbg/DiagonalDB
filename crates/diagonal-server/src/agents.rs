//! Local, tenant-scoped agent commands. The principal comes from AUTH only.
use super::{Backend, Server};
use diagonal_store::agents::Kind;
use diagonal_store::agents::{Action, AgentBook, Contract, Identity, Reason, Result, Status};
use std::fmt::Write;
use std::time::{Duration, Instant};
use std::time::{SystemTime, UNIX_EPOCH};

fn row(body: &mut String, c: &Contract) -> Result<()> {
    let report = c
        .reported
        .as_ref()
        .map_or_else(|| "MISSING".to_owned(), ToString::to_string);
    let deadline = c.deadline.map_or_else(|| "-".to_owned(), |d| d.to_string());
    let state = match c.status {
        Status::Pending => "PENDING",
        Status::Resolved => "RESOLVED",
        Status::Mismatched => "MISMATCHED",
        Status::Overdue => "OVERDUE",
        Status::Withdrawn => "WITHDRAWN",
        // Policy books have their own journal and no v1 wire representation.
        Status::Settled => return Err("POLICY_BOOK_REQUIRED"),
    };
    let reason = match c.reason() {
        Some(Reason::Deadline) => "DEADLINE",
        Some(Reason::Unknown) => "UNKNOWN",
        Some(Reason::Failed) => "FAILED",
        Some(Reason::Type) => "TYPE",
        Some(Reason::Value) => "VALUE",
        None => "-",
    };
    writeln!(
        body,
        "{} {} {} {} {} {} {deadline} exact-v1 {state} {reason}",
        c.revision, c.id, c.requester, c.executor, c.expected, report
    )
    .unwrap();
    if body.len() > 8 * 1024 * 1024 {
        return Err("LIMIT");
    }
    Ok(())
}

pub fn execute(book: &mut AgentBook, who: &Identity, line: &str) -> Result<String> {
    let parts: Vec<_> = line.split_ascii_whitespace().collect();
    let mut body = String::new();
    if parts != ["REGISTER"] {
        clock(book, who)?;
    }
    let (rev, n, peers) = match parts.as_slice() {
        ["REGISTER"] => {
            let revision = book.register(who)?;
            writeln!(body, "{} {}", who.tenant(), who.agent()).unwrap();
            (revision, 1, 0)
        }
        ["RESOLVE", agent] => {
            let revision = book.resolve(who, agent)?;
            writeln!(body, "{} {}", who.tenant(), agent).unwrap();
            (revision, 1, 0)
        }
        ["CONTRACT", id] => {
            let c = book.contract(who, id)?;
            row(&mut body, c)?;
            (c.revision, 1, 1)
        }
        ["CONTRACT", id, "AT", revision] => {
            let c = book.contract_at(who, id, revision.parse().map_err(|_| "REVISION")?)?;
            row(&mut body, &c)?;
            (c.revision, 1, 1)
        }
        ["DIAGONAL", tail @ ..] => {
            let snapshot = match tail {
                [] => book.diagonal(who)?,
                ["AT", revision] => book.at(who, revision.parse().map_err(|_| "REVISION")?)?,
                _ => return Err("SYNTAX"),
            };
            for c in &snapshot.contracts {
                row(&mut body, c)?;
            }
            (
                snapshot.revision,
                snapshot.contracts.len(),
                snapshot.affected_peers,
            )
        }
        ["APPLY", key, command @ ..] => {
            let action = Action::try_from(command)?;
            (book.apply(who, key, action)?, 0, 0)
        }
        _ => return Err("SYNTAX"),
    };
    Ok(format!("OK {rev} {n} {peers}\n{body}"))
}

fn clock(book: &mut AgentBook, who: &Identity) -> Result<()> {
    book.resolve(who, who.agent())?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "CLOCK")?
        .as_secs();
    book.advance(who.tenant(), now)
}

/// Check the replay window and enter the wait under the same mutex used
/// by commits. The condition variable releases it during the wait.
pub(super) fn watch(server: &Server, who: &Identity, line: &str) -> Result<String> {
    let parts: Vec<_> = line.split_ascii_whitespace().collect();
    let ["WATCH", cursor, ms] = parts.as_slice() else {
        return Err("SYNTAX");
    };
    let prefix = format!("{}/{}/", who.tenant(), who.agent());
    let after: u64 = cursor
        .strip_prefix(&prefix)
        .ok_or("CURSOR")?
        .parse()
        .map_err(|_| "CURSOR")?;
    let ms: u64 = ms.parse().map_err(|_| "SYNTAX")?;
    if ms > 10000 {
        return Err("LIMIT");
    }
    let end = Instant::now() + Duration::from_millis(ms);
    let mut guard = server.book.lock().map_err(|_| "STORAGE")?;
    let batch = loop {
        let Backend::Agents(book) = &mut *guard else {
            return Err("AUTH");
        };
        let before = book.revision(who)?;
        let result = clock(book, who);
        if book.revision(who)? != before {
            server.changed.notify_all();
        }
        result?;
        let batch = book.changes_since(who, after)?;
        let remaining = end.saturating_duration_since(Instant::now());
        if !batch.events.is_empty() || remaining.is_zero() {
            break batch;
        }
        // Deadlines advance even in the absence of other writers.
        (guard, _) = server
            .changed
            .wait_timeout(guard, remaining.min(Duration::from_secs(1)))
            .map_err(|_| "STORAGE")?;
    };
    drop(guard);
    let mut body = format!("OK {} {} 0\n", batch.revision, batch.events.len());
    for event in &batch.events {
        body.push_str(match event.kind {
            Kind::Opened => "OPENED ",
            Kind::Changed => "CHANGED ",
            Kind::Overdue => "OVERDUE ",
            Kind::Resolved => "RESOLVED ",
        });
        row(&mut body, &event.contract)?;
    }
    Ok(body)
}
