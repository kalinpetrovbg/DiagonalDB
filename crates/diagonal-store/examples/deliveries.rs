//! Two deliveries with matching daily totals and opposite errors.
use diagonal_store::exchanges::{Exchange, ExchangeBook};
use std::error::Error;
use std::fs;

fn main() -> Result<(), Box<dyn Error>> {
    let path = std::env::temp_dir().join(format!("diagonal-deliveries-{}", std::process::id()));
    fs::create_dir(&path)?;
    let mut book = ExchangeBook::open(&path)?;
    let a = Exchange::new("2026-12-13", "A", "London", "Paris");
    let b = Exchange::new("2026-12-13", "B", "London", "Paris");
    let first = book.commit([
        a.sent(Some(120)),
        a.received(Some(118)),
        b.sent(Some(80)),
        b.received(Some(82)),
    ])?;
    let initial = book.diagonal("Paris")?;
    println!(
        "Both sites reported 200 cases. Paris has {} open deliveries with {} partner.",
        initial.deliveries.len(),
        initial.partners
    );
    for delivery in &initial.deliveries {
        println!(
            "{}   London sent {}   Paris received {}",
            delivery.exchange.id,
            delivery.sent.unwrap(),
            delivery.received.unwrap()
        );
    }

    // Paris goes offline. A correction arrives and the process restarts.
    book.seal()?;
    book.commit([a.received(Some(120))])?;
    book.seal()?;
    book.compact()?;
    drop(book);

    let mut book = ExchangeBook::open(&path)?;
    let mut changes = book.subscribe("Paris", first)?;
    book.commit([b.received(Some(80))])?;
    for revision in 2..=3 {
        let batch = changes.try_recv()?;
        assert_eq!(batch.revision, revision);
        let change = &batch.changes[0];
        println!(
            "Revision {}   {} {:?}   {} remaining",
            revision,
            change.after.exchange.id,
            change.kind,
            book.at("Paris", revision)?.deliveries.len()
        );
    }
    assert_eq!(book.at("Paris", first)?, initial);
    assert!(book.diagonal("London")?.deliveries.is_empty());
    assert!(book.diagonal("Paris")?.deliveries.is_empty());
    drop(book);
    fs::remove_dir_all(path)?;
    Ok(())
}
