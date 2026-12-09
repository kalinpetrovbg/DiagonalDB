//! DiagonalDB storage engine: the Entity Matrix on one machine.
//!
//! Every piece of data is a cell `(entity, key) → value` of one sparse
//! matrix. Keys are field paths (`plan`, `ticket.items[0].sku`) or edges
//! (`bought → product/9`), so tables, JSON documents and graphs share one
//! representation. Cells are spread over lanes by a diagonal rule, so both
//! "everything about an entity" (a row) and "one key across all entities" (a
//! column) use every lane.
//!
//! ```no_run
//! use diagonal_store::{Json, Options, Store, Tx};
//!
//! let db = Store::open("data", Options::default())?;
//! let mut tx = Tx::new();
//! tx.set("customer/42", "plan", "pro")
//!     .set("customer/42", "balance", 120)
//!     .set_doc("customer/42", "ticket", Json::parse(r#"{"status":"open"}"#)?)
//!     .link("customer/42", "bought", "product/9");
//! db.commit(tx)?;
//!
//! let everything = db.row("customer/42");             // row read
//! let buyers = db.in_edges("product/9", "bought");    // column read
//! let total = db.aggregate("balance")?;               // parallel column scan
//!
//! // The store is shared by threads; writers lock only the lanes they write.
//! std::thread::scope(|s| {
//!     for t in 0..4 {
//!         let db = &db;
//!         s.spawn(move || {
//!             let mut tx = Tx::new();
//!             tx.set("customer/42", &format!("seen_by.agent{t}"), true);
//!             db.commit(tx)
//!         });
//!     }
//! });
//! # Ok::<(), diagonal_store::Error>(())
//! ```

mod catalog;
mod codec;
mod error;
mod executor;
pub mod json;
mod lane;
mod snapshot;
mod store;
mod tile;
mod value;
mod wal;

pub use catalog::{ColumnId, Key, RowId, Shape};
pub use error::{Error, Result};
pub use json::Json;
pub use store::{Aggregate, EntityView, LaneStats, Options, Placement, Stats, Store, Tx};
pub use value::Value;
pub use wal::{Durability, BLOCK};
