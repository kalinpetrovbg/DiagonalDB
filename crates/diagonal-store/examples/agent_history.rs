//! Separate current cardinality from retained history on a fixed workload.
use diagonal_store::agents::{Action, AgentBook, Identity, Outcome};
use std::fs;
use std::path::Path;

fn files(path: &Path) -> std::io::Result<u64> {
    let mut total = 0;
    for entry in fs::read_dir(path)? {
        let p = entry?.path();
        total += if p.is_dir() {
            files(&p)?
        } else {
            fs::metadata(p)?.len()
        };
    }
    Ok(total)
}

fn trial(path: &Path, edits: u64) -> Result<(), Box<dyn std::error::Error>> {
    let mut book = AgentBook::open(path)?;
    let a = Identity::new("demo", "sales")?;
    let b = Identity::new("demo", "inventory")?;
    book.register(&a)?;
    book.register(&b)?;
    book.apply(
        &a,
        "issue",
        Action::Expect {
            id: "stock".into(),
            executor: "inventory".into(),
            expected: Outcome::Integer(100),
            deadline: None,
        },
    )?;
    let mut version = book.apply(
        &b,
        "count",
        Action::Report {
            id: "stock".into(),
            outcome: Outcome::Integer(98),
        },
    )?;
    for n in 0..edits {
        let outcome = Outcome::Integer(if n % 2 == 0 { 99 } else { 98 });
        version = book.apply(
            &b,
            &format!("edit{n}"),
            Action::Correct {
                id: "stock".into(),
                version,
                outcome,
            },
        )?;
    }
    book.seal()?;
    book.compact()?;
    drop(book);
    let bytes = files(path)?;
    let book = AgentBook::open(path)?;
    let stats = book.history_stats("demo")?;
    assert_eq!(book.at(&a, version)?, book.verify(&b)?);
    assert_eq!(
        book.contract_at(&b, "stock", 4)?.reported,
        Some(Outcome::Integer(98))
    );
    assert_eq!(
        book.contract(&a, "stock")?.reported,
        Some(Outcome::Integer(98))
    );
    assert_eq!(
        (stats.registrations, stats.contracts, stats.open_contracts),
        (2, 1, 1)
    );
    assert_eq!(stats.retained_revisions, 4 + edits);
    println!(
        "{edits},{},{},{},{},{}",
        stats.contracts,
        stats.open_contracts,
        stats.retained_revisions,
        stats.event_payload_bytes,
        bytes
    );
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("corrections,contracts,open,retained_revisions,event_bytes,file_bytes");
    for n in [0, 32, 256] {
        let path = std::env::temp_dir().join(format!("agent-history-{}-{n}", std::process::id()));
        fs::create_dir(&path)?;
        let result = trial(&path, n);
        fs::remove_dir_all(path)?;
        result?;
    }
    Ok(())
}
