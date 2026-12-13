//! A deterministic example using only sandboxed statements.
use diagonal_store::agents::{Action, AgentBook, Identity, Reason};

fn apply(book: &mut AgentBook, who: &Identity, key: &str, request: &str) -> u64 {
    let parts: Vec<_> = request.split_ascii_whitespace().collect();
    book.apply(who, key, Action::try_from(parts.as_slice()).unwrap())
        .unwrap()
}

fn run(dir: &std::path::Path) -> diagonal_store::Result<()> {
    let mut book = AgentBook::open(dir)?;
    let agent = |name| Identity::new("demo", name).unwrap();
    let (finance, accounting) = (agent("finance"), agent("accounting"));
    for who in [&finance, &accounting] {
        book.register(who).unwrap();
    }
    apply(
        &mut book,
        &finance,
        "create",
        "EXPECT invoice-123 accounting s:posted 50 exact-v1",
    );
    apply(
        &mut book,
        &finance,
        "check",
        "EXPECT check-124 accounting s:ack 50 exact-v1",
    );
    assert!(book.diagonal(&finance).unwrap().contracts.is_empty());
    let failure = apply(
        &mut book,
        &accounting,
        "attempt",
        "REPORT invoice-123 FAILED",
    );
    book.advance("demo", 50).unwrap();
    let snapshot = book.verify(&finance).unwrap();
    assert_eq!(snapshot, book.verify(&accounting).unwrap());
    assert_eq!((snapshot.contracts.len(), snapshot.affected_peers), (2, 1));
    println!("Finance has 2 open contracts with 1 peer.");
    for c in &snapshot.contracts {
        println!("{}   {:?}   {:?}", c.id, c.status, c.reason().unwrap());
    }
    assert_eq!(snapshot.contracts[0].reason(), Some(Reason::Deadline));
    drop(book);
    let mut book = AgentBook::open(dir)?;
    assert_eq!(book.diagonal(&finance).unwrap(), snapshot);
    apply(
        &mut book,
        &accounting,
        "fix",
        &format!("CORRECT invoice-123 {failure} s:posted"),
    );
    apply(&mut book, &accounting, "late", "REPORT check-124 s:ack");
    assert_eq!(
        apply(
            &mut book,
            &accounting,
            "attempt",
            "REPORT invoice-123 FAILED"
        ),
        failure
    );
    for who in [&finance, &accounting] {
        assert_eq!(book.verify(who).unwrap().affected_peers, 0);
    }
    println!("After the correction and late acknowledgement both lists are empty.");
    Ok(())
}

fn main() -> diagonal_store::Result<()> {
    let dir = std::env::temp_dir().join(format!("diagonal-agent-demo-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let result = run(&dir);
    std::fs::remove_dir_all(&dir)?;
    result
}
