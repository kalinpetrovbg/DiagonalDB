//! Local, tenant-scoped agent commands. The principal comes from AUTH only.
use diagonal_store::agents::{Action, AgentBook, Contract, Identity, Reason, Result, Status};
use std::fmt::Write;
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
        book.resolve(who, who.agent())?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "CLOCK")?
            .as_secs();
        book.advance(who.tenant(), now)?;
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
        ["DIAGONAL"] => {
            let snapshot = book.diagonal(who)?;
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
