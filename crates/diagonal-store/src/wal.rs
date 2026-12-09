//! Write-ahead log: one record per committed transaction.
//!
//! Record: payload length (u32 LE), CRC-32 of the payload (u32 LE), payload.
//! On open, records are read up to the first incomplete or damaged one (a
//! write torn by a crash) and the file is cut there.
//!
//! Writers append records to an in-memory buffer under a short lock. What
//! happens next depends on the [`Durability`]: one committer at a time
//! writes out everything buffered so far (its own record and those of the
//! committers that arrived meanwhile), and the others wait for it. This is
//! group commit: under concurrency one `write` and one `fsync` serve many
//! transactions.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use crate::codec::crc32;
use crate::error::{Error, Result};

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
}

pub struct Wal {
    durability: Durability,
    state: Mutex<State>,
    flushed: Condvar,
    file: Mutex<File>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Wal {
    pub fn open(path: &Path, durability: Durability) -> Result<(Wal, Vec<Vec<u8>>)> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        let mut data = Vec::new();
        file.read_to_end(&mut data)?;
        let mut records = Vec::new();
        let mut pos = 0usize;
        while data.len() - pos >= 8 {
            let len = u32::from_le_bytes(data[pos..pos + 4].try_into().expect("4 bytes")) as usize;
            let crc = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().expect("4 bytes"));
            let end = pos + 8 + len;
            if end > data.len() || crc32(&data[pos + 8..end]) != crc {
                break;
            }
            records.push(data[pos + 8..end].to_vec());
            pos = end;
        }
        if pos < data.len() {
            file.set_len(pos as u64)?;
            file.sync_all()?;
        }
        file.seek(SeekFrom::Start(pos as u64))?;
        let pos = pos as u64;
        Ok((
            Wal {
                durability,
                state: Mutex::new(State {
                    buf: Vec::new(),
                    appended: pos,
                    written: pos,
                    synced: pos,
                    flushing: false,
                    failed: false,
                }),
                flushed: Condvar::new(),
                file: Mutex::new(file),
            },
            records,
        ))
    }

    /// Adds a record to the buffer and returns its end position, to pass
    /// to [`Wal::commit`]. Records keep the order of their `append` calls.
    pub fn append(&self, payload: &[u8]) -> Result<u64> {
        let len = u32::try_from(payload.len()).expect("transaction larger than 4 GiB");
        let mut st = lock(&self.state);
        if st.failed {
            return Err(Error::Poisoned);
        }
        st.buf.extend_from_slice(&len.to_le_bytes());
        st.buf.extend_from_slice(&crc32(payload).to_le_bytes());
        st.buf.extend_from_slice(payload);
        st.appended += 8 + payload.len() as u64;
        Ok(st.appended)
    }

    /// Makes the log up to `end` as safe as the durability asks.
    pub fn commit(&self, end: u64) -> Result<()> {
        match self.durability {
            Durability::Sync => self.flush_to(end, true),
            Durability::Write => self.flush_to(end, false),
            Durability::Buffer => {
                if lock(&self.state).buf.len() >= BLOCK {
                    self.flush_to(end, false)
                } else {
                    Ok(())
                }
            }
        }
    }

    /// Writes out everything appended so far.
    pub fn flush(&self) -> Result<()> {
        let end = lock(&self.state).appended;
        self.flush_to(end, self.durability == Durability::Sync)
    }

    fn flush_to(&self, end: u64, sync: bool) -> Result<()> {
        let mut st = lock(&self.state);
        loop {
            if st.failed {
                return Err(Error::Poisoned);
            }
            if (if sync { st.synced } else { st.written }) >= end {
                return Ok(());
            }
            if st.flushing {
                st = self
                    .flushed
                    .wait(st)
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            // Lead: write out everything buffered, for every waiting committer.
            st.flushing = true;
            let buf = std::mem::take(&mut st.buf);
            let target = st.appended;
            drop(st);
            let res = {
                let mut f = lock(&self.file);
                f.write_all(&buf)
                    .and_then(|()| if sync { f.sync_data() } else { Ok(()) })
            };
            st = lock(&self.state);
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

    /// Empties the log once everything in it is sealed. The caller makes
    /// sure no one appends or flushes meanwhile.
    pub fn reset(&self) -> Result<()> {
        let mut st = lock(&self.state);
        let mut f = lock(&self.file);
        let res = (|| -> std::io::Result<()> {
            f.set_len(0)?;
            f.seek(SeekFrom::Start(0))?;
            f.sync_all()
        })();
        if let Err(e) = res {
            st.failed = true;
            return Err(e.into());
        }
        st.buf.clear();
        st.appended = 0;
        st.written = 0;
        st.synced = 0;
        Ok(())
    }

    /// Bytes of log, including records not written out yet.
    pub fn len(&self) -> u64 {
        lock(&self.state).appended
    }
}
