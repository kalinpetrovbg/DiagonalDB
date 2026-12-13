//! Write-ahead log: one record per committed transaction.
//!
//! Record: payload length (u32 LE), CRC-32 of the payload (u32 LE), payload.
//! On open, records are read up to the first incomplete or damaged one (a
//! write torn by a crash) and the file is cut there.
//!
//! The log is a sequence of files `wal-NNNNNNNNNN.log`. A seal switches new
//! records to a fresh file and deletes the older ones once its tiles are in
//! the manifest; until then they are replayed on open, oldest first.
//! (`wal.log`, the single file of earlier versions, counts as number 0.)
//!
//! Writers append records to an in-memory buffer under a short lock. What
//! happens next depends on the [`Durability`]: one committer at a time
//! writes out everything buffered so far (its own record and those of the
//! committers that arrived meanwhile), and the others wait for it. This is
//! group commit: under concurrency one `write` and one `fsync` serve many
//! transactions.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError, TryLockError};

use crate::codec::crc32;
use crate::error::{Error, Result};
use crate::timing::LogProbe;

/// When a committed transaction is safe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Durability {
    /// On disk (`fsync`) before `commit` returns. Survives a power loss.
    Sync,
    /// Handed to the operating system before `commit` returns. Survives a
    /// crash of the process, not of the machine.
    Write,
    /// Kept in memory and written in blocks of [`BLOCK`] bytes, on every
    /// seal, on [`crate::Store::flush`] and when the store is dropped. A
    /// crash loses at most the last block; what survives is always a prefix
    /// of the committed transactions. PostgreSQL's `synchronous_commit = off`
    /// makes the same trade.
    Buffer,
}

/// Bytes buffered before a [`Durability::Buffer`] log writes them out.
pub const BLOCK: usize = 64 * 1024;

struct State {
    buf: Vec<u8>,
    /// Bytes of log appended so far, written or not: the end of the last record.
    appended: u64,
    /// Bytes handed to the operating system.
    written: u64,
    /// Bytes known to be on disk.
    synced: u64,
    /// A committer is writing the buffer out right now.
    flushing: bool,
    failed: bool,
    /// Records appended since open; the number of the last one.
    records: u64,
}

pub struct Wal {
    dir: PathBuf,
    durability: Durability,
    /// Number of the file records go to, and the older files still kept.
    files: Mutex<(u64, Vec<PathBuf>)>,
    state: Mutex<State>,
    flushed: Condvar,
    file: Mutex<File>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Wal {
    /// Appenders still hold their lanes here. In Write mode give a short
    /// in-memory state update a chance to finish before parking a writer.
    /// File I/O runs outside this mutex during group commit.
    fn lock_state(&self) -> MutexGuard<'_, State> {
        if self.durability == Durability::Write {
            for _ in 0..12 {
                match self.state.try_lock() {
                    Ok(guard) => return guard,
                    Err(TryLockError::Poisoned(err)) => return err.into_inner(),
                    Err(TryLockError::WouldBlock) => {
                        for _ in 0..16 {
                            std::hint::spin_loop();
                        }
                    }
                }
            }
        }
        lock(&self.state)
    }

    pub fn open(dir: &Path, durability: Durability) -> Result<(Wal, Vec<Vec<u8>>)> {
        let mut found: Vec<(u64, PathBuf)> = Vec::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let n = if name == "wal.log" {
                Some(0)
            } else {
                name.strip_prefix("wal-")
                    .and_then(|r| r.strip_suffix(".log"))
                    .and_then(|n| n.parse().ok())
            };
            if let Some(n) = n {
                found.push((n, entry.path()));
            }
        }
        found.sort();
        let mut records = Vec::new();
        let mut older = Vec::new();
        for (_, path) in &found {
            read_records(path, &mut records)?;
            older.push(path.clone());
        }
        // Records go on into the newest file, or into a first one.
        let (current, path) = match found.pop() {
            Some((n, path)) if n > 0 => {
                older.pop();
                (n, path)
            }
            Some((n, _)) => (n + 1, log_path(dir, n + 1)),
            None => (1, log_path(dir, 1)),
        };
        let mut file = open_log(&path)?;
        let pos = file.seek(SeekFrom::End(0))?;
        Ok((
            Wal {
                dir: dir.to_path_buf(),
                durability,
                files: Mutex::new((current, older)),
                state: Mutex::new(State {
                    buf: Vec::new(),
                    appended: pos,
                    written: pos,
                    synced: pos,
                    flushing: false,
                    failed: false,
                    records: 0,
                }),
                flushed: Condvar::new(),
                file: Mutex::new(file),
            },
            records,
        ))
    }

    /// Sends new records to a fresh file. Writes out what is buffered
    /// first. Returns every older file; delete them with [`Wal::remove`]
    /// once what they hold is sealed. The caller makes sure no one appends
    /// or flushes meanwhile.
    pub fn rotate(&self) -> Result<Vec<PathBuf>> {
        let mut st = lock(&self.state);
        let mut f = lock(&self.file);
        let mut files = lock(&self.files);
        let res = (|| -> std::io::Result<File> {
            f.write_all(&st.buf)?;
            if self.durability != Durability::Buffer {
                f.sync_data()?;
            }
            open_log(&log_path(&self.dir, files.0 + 1))
        })();
        let new = match res {
            Ok(new) => new,
            Err(e) => {
                st.failed = true;
                return Err(e.into());
            }
        };
        *f = new;
        let old = log_path(&self.dir, files.0);
        files.0 += 1;
        files.1.push(old);
        st.buf.clear();
        st.appended = 0;
        st.written = 0;
        st.synced = 0;
        Ok(files.1.clone())
    }

    /// Deletes older files whose records are sealed.
    pub fn remove(&self, paths: &[PathBuf]) {
        let mut files = lock(&self.files);
        for p in paths {
            let _ = fs::remove_file(p);
        }
        files.1.retain(|f| !paths.contains(f));
    }

    /// Adds a record to the buffer and returns its end position, to pass
    /// to [`Wal::commit`], and its number: 1, 2, 3, … since open, in the
    /// order of the `append` calls.
    pub fn append(&self, payload: &[u8]) -> Result<(u64, u64)> {
        let len = u32::try_from(payload.len()).expect("transaction larger than 4 GiB");
        // The payload is private to the writer. Compute its checksum before
        // serializing access to the shared buffer and record number.
        let checksum = crc32(payload);
        let mut st = self.lock_state();
        if st.failed {
            return Err(Error::Poisoned);
        }
        st.buf.reserve(8 + payload.len());
        st.buf.extend_from_slice(&len.to_le_bytes());
        st.buf.extend_from_slice(&checksum.to_le_bytes());
        st.buf.extend_from_slice(payload);
        st.appended += 8 + payload.len() as u64;
        st.records += 1;
        Ok((st.appended, st.records))
    }

    /// Makes the log up to `end` as safe as the durability asks.
    pub fn commit(&self, end: u64, probe: &mut impl LogProbe) -> Result<()> {
        match self.durability {
            Durability::Sync => self.flush_to(end, true, probe),
            Durability::Write => self.flush_to(end, false, probe),
            Durability::Buffer => {
                if lock(&self.state).buf.len() >= BLOCK {
                    self.flush_to(end, false, probe)
                } else {
                    Ok(())
                }
            }
        }
    }

    /// Writes out everything appended so far.
    pub fn flush(&self) -> Result<()> {
        let end = lock(&self.state).appended;
        self.flush_to(end, self.durability == Durability::Sync, &mut ())
    }

    fn flush_to(&self, end: u64, sync: bool, probe: &mut impl LogProbe) -> Result<()> {
        let mut waited = false;
        let mut yields = if self.durability == Durability::Write {
            16
        } else {
            0
        };
        let mut st = self.lock_state();
        loop {
            if st.failed {
                return Err(Error::Poisoned);
            }
            if (if sync { st.synced } else { st.written }) >= end {
                probe.covered(end, st.synced);
                return Ok(());
            }
            if st.flushing {
                // A short write may finish before a waiter could sleep
                // and wake. Drop the mutex so the leader can publish its
                // result. Always recheck failure and our own end position.
                if yields > 0 {
                    yields -= 1;
                    drop(st);
                    std::thread::yield_now();
                    st = self.lock_state();
                    continue;
                }
                waited = true;
                st = probe.wait(|| {
                    self.flushed
                        .wait(st)
                        .unwrap_or_else(PoisonError::into_inner)
                });
                continue;
            }
            // Lead: write out everything buffered, for every waiting committer.
            st.flushing = true;
            if sync && waited {
                // This leader observed a group in flight. Let the writers
                // it woke up join the next group without holding up appends.
                // We retain leadership and the caller holds the seal gate.
                drop(st);
                std::thread::sleep(std::time::Duration::from_micros(100));
                st = self.lock_state();
            }
            let buf = std::mem::take(&mut st.buf);
            let target = st.appended;
            drop(st);
            let res = {
                let mut f = lock(&self.file);
                probe.write(|| f.write_all(&buf)).and_then(|()| {
                    if sync {
                        probe.sync(target, || f.sync_data())
                    } else {
                        Ok(())
                    }
                })
            };
            st = self.lock_state();
            st.flushing = false;
            match res {
                Ok(()) => {
                    st.written = target;
                    if sync {
                        st.synced = target;
                    }
                    if st.buf.is_empty() {
                        // Keep the allocation for the next round.
                        st.buf = buf;
                        st.buf.clear();
                    }
                    self.flushed.notify_all();
                }
                Err(e) => {
                    st.failed = true;
                    self.flushed.notify_all();
                    return Err(e.into());
                }
            }
        }
    }

    /// Bytes of log in the current file, including records not written out yet.
    pub fn len(&self) -> u64 {
        self.lock_state().appended
    }
}

fn log_path(dir: &Path, n: u64) -> PathBuf {
    dir.join(format!("wal-{n:010}.log"))
}

fn open_log(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

/// Appends the intact records of one file to `out` and cuts off a torn tail.
fn read_records(path: &Path, out: &mut Vec<Vec<u8>>) -> Result<()> {
    let mut file = open_log(path)?;
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    let mut pos = 0usize;
    while data.len() - pos >= 8 {
        let len = u32::from_le_bytes(data[pos..pos + 4].try_into().expect("4 bytes")) as usize;
        let crc = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().expect("4 bytes"));
        let end = pos + 8 + len;
        if end > data.len() || crc32(&data[pos + 8..end]) != crc {
            break;
        }
        out.push(data[pos + 8..end].to_vec());
        pos = end;
    }
    if pos < data.len() {
        file.set_len(pos as u64)?;
        file.sync_all()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;
    use std::thread;

    #[test]
    fn a_late_record_waits_for_a_second_sync() {
        use std::sync::mpsc::{channel, Receiver, Sender};
        use std::time::Duration;

        struct Leader(Sender<()>, Receiver<()>);
        impl LogProbe for Leader {
            fn sync(
                &mut self,
                _: u64,
                action: impl FnOnce() -> std::io::Result<()>,
            ) -> std::io::Result<()> {
                self.0.send(()).unwrap();
                self.1.recv_timeout(Duration::from_secs(10)).unwrap();
                action()
            }
        }

        struct LateWriter(Sender<()>, Vec<u64>);
        impl LogProbe for LateWriter {
            fn wait<T>(&mut self, action: impl FnOnce() -> T) -> T {
                let _ = self.0.send(());
                action()
            }
            fn sync(
                &mut self,
                target: u64,
                action: impl FnOnce() -> std::io::Result<()>,
            ) -> std::io::Result<()> {
                action()?;
                self.1.push(target);
                Ok(())
            }
        }

        let dir = std::env::temp_dir().join(format!("diagonal-wal-late-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let (wal, _) = Wal::open(&dir, Durability::Sync).unwrap();
        let (first, _) = wal.append(b"first").unwrap();
        let (started, syncing) = channel();
        let (waiting, resume) = channel();
        thread::scope(|s| {
            let wal = &wal;
            let leader = s.spawn(move || wal.commit(first, &mut Leader(started, resume)));
            syncing.recv_timeout(Duration::from_secs(10)).unwrap();
            let (late, _) = wal.append(b"late").unwrap();
            let mut probe = LateWriter(waiting, Vec::new());
            wal.commit(late, &mut probe).unwrap();
            assert_eq!(probe.1, [late]);
            assert_eq!(lock(&wal.state).synced, late);
            leader.join().unwrap().unwrap();
        });
        drop(wal);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_sync_cannot_acknowledge_any_member_of_the_group() {
        struct Failure;
        impl LogProbe for Failure {
            fn sync(
                &mut self,
                _: u64,
                _: impl FnOnce() -> std::io::Result<()>,
            ) -> std::io::Result<()> {
                Err(std::io::Error::other("injected sync failure"))
            }
        }
        let dir = std::env::temp_dir().join(format!("diagonal-wal-fail-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let (wal, _) = Wal::open(&dir, Durability::Sync).unwrap();
        let (first, _) = wal.append(b"first").unwrap();
        let (second, _) = wal.append(b"second").unwrap();
        assert!(wal.commit(first, &mut Failure).is_err());
        assert!(matches!(wal.commit(second, &mut ()), Err(Error::Poisoned)));
        assert_eq!(lock(&wal.state).synced, 0);
        drop(wal);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn write_mode_covers_each_commit_before_returning() {
        let dir = std::env::temp_dir().join(format!("diagonal-wal-group-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let (wal, _) = Wal::open(&dir, Durability::Write).unwrap();
        let path = log_path(&dir, 1);
        let barrier = Barrier::new(4);
        let mut expected = thread::scope(|s| {
            let mut workers = Vec::new();
            for worker in 0..4_u8 {
                let (wal, path, barrier) = (&wal, &path, &barrier);
                workers.push(s.spawn(move || {
                    let mut records = Vec::new();
                    for i in 0..128_u8 {
                        let payload = vec![worker, i];
                        let (end, ts) = wal.append(&payload).unwrap();
                        // Force a shared group on the first write, then let
                        // later records race with writes already in flight.
                        if i == 0 {
                            barrier.wait();
                        }
                        wal.commit(end, &mut ()).unwrap();
                        assert!(fs::metadata(path).unwrap().len() >= end);
                        records.push((ts, payload));
                    }
                    records
                }));
            }
            workers
                .into_iter()
                .flat_map(|w| w.join().unwrap())
                .collect::<Vec<_>>()
        });
        expected.sort_unstable_by_key(|r| r.0);
        // Check the file before any final flush or close could mask a gap.
        let mut actual = Vec::new();
        read_records(&path, &mut actual).unwrap();
        assert_eq!(
            actual,
            expected.into_iter().map(|r| r.1).collect::<Vec<_>>()
        );
        drop(wal);
        fs::remove_dir_all(dir).unwrap();
    }
}
