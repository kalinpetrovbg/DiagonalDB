//! Phase 0f: the write path and what each redundancy scheme costs on ingest.
//!
//! New writes land in a write-ahead log replicated with Raft (`wal_copies`
//! full copies, majority commit) and in a memtable. When the memtable fills
//! it is sealed: written once as diagonal tiles with the scheme's redundancy,
//! then the WAL is truncated. Background compaction later rewrites sealed
//! tiles `compactions` more times, and every rewrite rewrites the redundancy.
//!
//! Per user byte ingested:
//!
//! * disk bytes    = `wal_copies + storage × (1 + compactions)`
//! * network bytes = `(wal_copies − 1) + storage × (1 + compactions) × (lanes − 1) / lanes`
//!
//! (WAL followers receive a copy each; sealed and compacted tiles are spread
//! over all lanes, so all but `1 / lanes` of them cross the network.) Ingest
//! is limited by whichever of the cluster's total disk or network bandwidth
//! runs out first.

use crate::fault::Scheme;

#[derive(Clone, Copy, Debug)]
pub struct Cluster {
    pub lanes: usize,
    pub disk_gb_s: f64,
    pub net_gb_s: f64,
    pub wal_copies: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WriteCost {
    pub disk_per_byte: f64,
    pub net_per_byte: f64,
    /// Sustained ingest of user data, GB/s, for the whole cluster.
    pub ingest_gb_s: f64,
    pub bound_by_disk: bool,
}

pub fn write_cost(scheme: Scheme, cluster: Cluster, compactions: usize) -> WriteCost {
    let sealed = scheme.storage_overhead() * (1 + compactions) as f64;
    let n = cluster.lanes as f64;
    let disk = cluster.wal_copies as f64 + sealed;
    let net = (cluster.wal_copies - 1) as f64 + sealed * (n - 1.0) / n;
    let by_disk = n * cluster.disk_gb_s / disk;
    let by_net = n * cluster.net_gb_s / net;
    WriteCost {
        disk_per_byte: disk,
        net_per_byte: net,
        ingest_gb_s: by_disk.min(by_net),
        bound_by_disk: by_disk <= by_net,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLUSTER: Cluster = Cluster {
        lanes: 8,
        disk_gb_s: 1.0,
        net_gb_s: 1.25,
        wal_copies: 3,
    };

    #[test]
    fn three_copies_write_six_bytes_per_byte() {
        let c = write_cost(Scheme::Replicated { copies: 3 }, CLUSTER, 0);
        assert_eq!(c.disk_per_byte, 6.0);
        assert!((c.net_per_byte - (2.0 + 3.0 * 7.0 / 8.0)).abs() < 1e-12);
        assert!((c.ingest_gb_s - 8.0 / 6.0).abs() < 1e-12);
        assert!(c.bound_by_disk);
    }

    #[test]
    fn parity_ingests_more_and_compaction_widens_the_gap() {
        let copies = |k| write_cost(Scheme::Replicated { copies: 3 }, CLUSTER, k).ingest_gb_s;
        let parity =
            |k| write_cost(Scheme::ColParity { k: 4, ks: 4, ps: 2 }, CLUSTER, k).ingest_gb_s;
        assert!(parity(0) > copies(0));
        assert!(parity(2) / copies(2) > parity(0) / copies(0));
    }
}
