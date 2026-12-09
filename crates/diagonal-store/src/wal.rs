//! Write-ahead log: one record per committed transaction.
//!
//! Record: payload length (u32 LE), CRC-32 of the payload (u32 LE), payload.
//! On open, records are read up to the first incomplete or damaged one (a
//! write torn by a crash) and the file is cut there.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::codec::crc32;
use crate::error::Result;

pub struct Wal {
    file: File,
    sync: bool,
    len: u64,
}

impl Wal {
    pub fn open(path: &Path, sync: bool) -> Result<(Wal, Vec<Vec<u8>>)> {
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
        Ok((
            Wal {
                file,
                sync,
                len: pos as u64,
            },
            records,
        ))
    }

    pub fn append(&mut self, payload: &[u8]) -> Result<()> {
        let len = u32::try_from(payload.len()).expect("transaction larger than 4 GiB");
        let mut buf = Vec::with_capacity(payload.len() + 8);
        buf.extend_from_slice(&len.to_le_bytes());
        buf.extend_from_slice(&crc32(payload).to_le_bytes());
        buf.extend_from_slice(payload);
        self.file.write_all(&buf)?;
        if self.sync {
            self.file.sync_data()?;
        }
        self.len += buf.len() as u64;
        Ok(())
    }

    /// Empties the log once everything in it is sealed.
    pub fn reset(&mut self) -> Result<()> {
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.sync_all()?;
        self.len = 0;
        Ok(())
    }

    pub fn len(&self) -> u64 {
        self.len
    }
}
