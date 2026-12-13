//! The server accepts a deliberately small, line-oriented language.
//! Identifiers have no escaping rules. The embedded API remains unrestricted.
use diagonal_store::exchanges::{Delivery, Exchange, ExchangeBook};
use diagonal_store::{Error, Value};
use std::fmt::Write;

type Result<T> = std::result::Result<T, &'static str>;
const MAX_RESPONSE: usize = 8 * 1024 * 1024;

pub fn identifier(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

fn checked(s: &str) -> Result<&str> {
    identifier(s).then_some(s).ok_or("SYNTAX")
}

fn atom(value: Option<Value>) -> Result<String> {
    match value {
        None => Ok("MISSING".to_owned()),
        Some(Value::Null) => Ok("NULL".to_owned()),
        Some(Value::Int(n)) => Ok(n.to_string()),
        _ => Err("DATA"),
    }
}

fn row(out: &mut String, revision: u64, d: &Delivery) -> Result<()> {
    let x = &d.exchange;
    if ![&x.period, &x.id, &x.sender, &x.receiver]
        .iter()
        .all(|s| identifier(s))
    {
        return Err("DATA");
    }
    writeln!(
        out,
        "{} {} {} {} {} {} {}",
        revision,
        x.period,
        x.id,
        x.sender,
        x.receiver,
        atom(d.sent_value())?,
        atom(d.received_value())?
    )
    .unwrap();
    if out.len() > MAX_RESPONSE {
        return Err("LIMIT");
    }
    Ok(())
}

fn database(e: Error) -> &'static str {
    match e {
        Error::Invalid(_) => "CONFLICT",
        _ => "STORAGE",
    }
}

fn as_of(args: &[&str], latest: u64) -> Result<u64> {
    match args {
        [] => Ok(latest),
        ["AT", s] if s.bytes().all(|c| c.is_ascii_digit()) => {
            let at = s.parse().map_err(|_| "REVISION")?;
            if at > latest {
                return Err("REVISION");
            }
            Ok(at)
        }
        _ => Err("SYNTAX"),
    }
}

pub fn execute(book: &mut ExchangeBook, site: &str, line: &str) -> Result<String> {
    let words: Vec<_> = line.split_ascii_whitespace().collect();
    let mut body = String::new();
    let (revision, count, partners) = match words.as_slice() {
        ["REPORT", period, id, sender, receiver, value] => {
            let x = Exchange::new(
                checked(period)?,
                checked(id)?,
                checked(sender)?,
                checked(receiver)?,
            );
            if sender == receiver {
                return Err("SYNTAX");
            }
            if *sender != site && *receiver != site {
                return Err("ACCESS");
            }
            let sent = *sender == site;
            let report = match (*value, sent) {
                ("NULL", true) => x.sent_null(),
                ("NULL", false) => x.received_null(),
                (v, _) => {
                    let n = if v == "MISSING" {
                        None
                    } else {
                        Some(v.parse::<i64>().map_err(|_| "SYNTAX")?)
                    };
                    if sent {
                        x.sent(n)
                    } else {
                        x.received(n)
                    }
                }
            };
            (book.commit([report]).map_err(database)?, 0, 0)
        }
        ["DIAGONAL", tail @ ..] => {
            let at = as_of(tail, book.revision())?;
            let view = if at == book.revision() {
                book.diagonal(site)
            } else {
                book.at(site, at)
            }
            .map_err(database)?;
            for d in &view.deliveries {
                row(&mut body, at, d)?;
            }
            (at, view.deliveries.len(), view.partners)
        }
        [command @ ("PAIR" | "HISTORY"), period, id, tail @ ..] => {
            let at = as_of(tail, book.revision())?;
            let versions = book.history(checked(period)?, checked(id)?);
            let end = versions.partition_point(|v| v.revision <= at);
            let begin = if *command == "PAIR" {
                end.saturating_sub(1)
            } else {
                0
            };
            // Unknown deliveries and those outside this site's routes have
            // the same read response. The route cannot change across revisions.
            let mut n = 0;
            for v in &versions[begin..end] {
                let x = &v.delivery.exchange;
                if site != x.sender && site != x.receiver {
                    break;
                }
                row(&mut body, v.revision, &v.delivery)?;
                n += 1;
            }
            (at, n, usize::from(n != 0))
        }
        _ => return Err("SYNTAX"),
    };
    Ok(format!("OK {revision} {count} {partners}\n{body}"))
}
