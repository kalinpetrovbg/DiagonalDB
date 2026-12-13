//! Private stdin adapter for the fixed-hour operator_workflow.py benchmark.
use std::io::{self, BufRead, Write};

use crate::engine::{disk_bytes, BenchDir};
use diagonal_store::exchanges::{Exchange, ExchangeBook};

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    serve(io::stdin().lock(), io::stdout().lock())
}

fn serve(input: impl BufRead, mut out: impl Write) -> Result<(), Box<dyn std::error::Error>> {
    let dir = BenchDir::new();
    let mut book = ExchangeBook::open(&dir.0)?;
    let value = |v: Option<i64>| v.map_or_else(|| "NA".to_owned(), |n| n.to_string());
    for line in input.lines() {
        let line = line?;
        let args: Vec<_> = line.split_ascii_whitespace().collect();
        match args.as_slice() {
            ["ping"] => writeln!(out, "1")?,
            ["size"] => writeln!(out, "{}", disk_bytes(&dir.0))?,
            ["put", a, b, side, n] if a < b => {
                let route = Exchange::new("2024-01-17T14", &format!("{a}/{b}"), a, b);
                let mwh = Some(n.parse()?);
                book.commit([match *side {
                    "0" => route.sent(mwh),
                    "1" => route.received(mwh),
                    _ => return Err("invalid side".into()),
                }])?;
            }
            ["list", site] => {
                for d in book.diagonal(site)?.deliveries {
                    let e = d.exchange;
                    let peer = if e.sender == *site {
                        e.receiver
                    } else {
                        e.sender
                    };
                    writeln!(out, "{peer}\t{}\t{}", value(d.sent), value(d.received))?;
                }
            }
            _ => return Err("invalid benchmark request".into()),
        }
        writeln!(out, "END")?;
        out.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn both_operators_see_the_same_values_in_peer_order() {
        let script = b"put P002 P003 1 0\nput P001 P002 0 -7\nlist P002\nlist P001\nput P001 P002 1 -7\nlist P002\n";
        let mut out = Vec::new();
        super::serve(&script[..], &mut out).unwrap();
        assert_eq!(
            out,
            b"END\nEND\nP001\t-7\tNA\nP003\tNA\t0\nEND\nP002\t-7\tNA\nEND\nEND\nP003\tNA\t0\nEND\n"
        );
    }
}
