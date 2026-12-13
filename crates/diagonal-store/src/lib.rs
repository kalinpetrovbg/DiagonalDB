//! A sparse matrix of named rows and columns. Each cell holds one scalar.
//! In a paired matrix both axes use the same names. The database maintains
//! the number of disagreements on the diagonal and indexes the peers involved.
//!
//! ```no_run
//! use diagonal_store::{Options, Store, Tx, Value};
//! let db = Store::open_paired("meetings", Options::default())?;
//! let mut tx = Tx::new();
//! tx.set("Ivan", "Anna", "14:00").set("Anna", "Ivan", "15:00");
//! db.commit(tx)?;
//! assert_eq!(db.get("Ivan", "Ivan")?, Some(Value::Int(1)));
//! assert_eq!(db.diagonal("Ivan")?[0].peer, "Anna");
//! # Ok::<(), diagonal_store::Error>(())
//! ```

pub mod agents;
mod catalog;
mod codec;
mod error;
pub mod exchanges;
mod executor;
mod lane;
#[cfg(test)]
mod recovery;
mod snapshot;
mod store;
mod tile;
mod timing;
mod value;
mod wal;

pub use catalog::{ColumnId, RowId};
pub use error::{Error, Result};
pub use store::{
    Aggregate, Difference, EntityView, LaneStats, Mirror, Options, Placement, Stats, Store, Tx,
};
#[cfg(feature = "bench-internals")]
#[doc(hidden)]
pub use timing::{CommitTimings, SyncCall, SyncTimings};
pub use value::Value;
pub use wal::{Durability, BLOCK};
