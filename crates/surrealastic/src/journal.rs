//! Append-only segment journal. One file per segment, records in `lsn` order.
//! Prune drops a whole segment once every copy has applied past its last lsn.
//! A segment that still holds a later lsn stays, with no tombstone inside it.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context};

/// Entries packed into one segment before the next file starts.
pub const SEGMENT_ENTRIES: u32 = 500;
/// A segment also seals when the next record would pass this size.
pub const SEGMENT_BYTES: u64 = 8 * 1024 * 1024;

const MAGIC: u32 = 0x534A_5231;

/// One journal row. The same bytes a catch-up would replay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub lsn: i64,
    pub fence: i64,
    pub tag: String,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone)]
struct Segment {
    start: i64,
    end: i64,
    entries: u32,
    bytes: u64,
    path: PathBuf,
}

/// Segments under `dir`. The writer is the only reader. A copy does not open
/// another copy's directory.
pub struct Journal {
    dir: PathBuf,
    segment_entries: u32,
    segment_bytes: u64,
    segments: Vec<Segment>,
    bytes_written: u64,
    bytes_read: u64,
}

impl Journal {
    pub fn create(dir: &Path) -> anyhow::Result<Self> {
        Self::open(dir, SEGMENT_ENTRIES, SEGMENT_BYTES)
    }

    pub fn open(dir: &Path, segment_entries: u32, segment_bytes: u64) -> anyhow::Result<Self> {
        fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        let mut segments = Vec::new();
        let mut names: Vec<PathBuf> = fs::read_dir(dir)
            .with_context(|| format!("read {}", dir.display()))?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()
            .context("list segments")?;
        names.retain(|path| path.extension().and_then(|ext| ext.to_str()) == Some("seg"));
        names.sort();
        for path in names {
            let segment = load_segment(&path)?;
            if let Some(segment) = segment {
                segments.push(segment);
            }
        }
        Ok(Self {
            dir: dir.to_path_buf(),
            segment_entries: segment_entries.max(1),
            segment_bytes: segment_bytes.max(1),
            segments,
            bytes_written: 0,
            bytes_read: 0,
        })
    }

    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    pub fn bytes_read(&self) -> u64 {
        self.bytes_read
    }

    /// Bytes of the segment files on disk.
    pub fn on_disk(&self) -> u64 {
        self.segments.iter().map(|segment| segment.bytes).sum()
    }

    /// First lsn still in a segment, if the journal is not empty.
    pub fn oldest(&self) -> Option<i64> {
        self.segments.first().map(|segment| segment.start)
    }

    pub fn tip(&self) -> i64 {
        self.segments.last().map(|segment| segment.end).unwrap_or(0)
    }

    /// Append the next lsn. The file is synced before this returns.
    pub fn append(&mut self, record: &Record) -> anyhow::Result<()> {
        let expect = self.tip() + 1;
        if record.lsn != expect {
            bail!("journal expected lsn {expect}, got {}", record.lsn);
        }
        let encoded = encode(record);
        let seal = match self.segments.last() {
            Some(segment) if segment.entries >= self.segment_entries => true,
            Some(segment) if segment.bytes + encoded.len() as u64 > self.segment_bytes => true,
            _ => false,
        };
        if seal || self.segments.is_empty() {
            let path = self.dir.join(format!("{expect:020}.seg"));
            self.segments.push(Segment {
                start: expect,
                end: expect,
                entries: 0,
                bytes: 0,
                path,
            });
        }
        let segment = self.segments.last_mut().expect("segment");
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&segment.path)
            .with_context(|| format!("open {}", segment.path.display()))?;
        file.write_all(&encoded)
            .with_context(|| format!("append {}", segment.path.display()))?;
        file.sync_all().context("sync segment")?;
        segment.end = record.lsn;
        segment.entries += 1;
        segment.bytes += encoded.len() as u64;
        self.bytes_written += encoded.len() as u64;
        Ok(())
    }

    /// Records from `from` through `to` still on disk. `from` below [oldest](Self::oldest)
    /// has been pruned: catch-up cannot invent it.
    pub fn read_range(&mut self, from: i64, to: i64) -> anyhow::Result<Vec<Record>> {
        if from > to {
            return Ok(Vec::new());
        }
        let Some(oldest) = self.oldest() else {
            bail!("journal has no entry {from}");
        };
        if from < oldest {
            bail!(
                "journal pruned through {}; oldest remaining is {oldest}",
                oldest - 1
            );
        }
        let mut out = Vec::new();
        for segment in &self.segments {
            if segment.end < from || segment.start > to {
                continue;
            }
            let bytes = fs::read(&segment.path)
                .with_context(|| format!("read {}", segment.path.display()))?;
            self.bytes_read += bytes.len() as u64;
            let mut at = 0;
            while at < bytes.len() {
                let Some((record, next)) = decode(&bytes, at) else {
                    bail!("torn record in {}", segment.path.display());
                };
                if record.lsn >= from && record.lsn <= to {
                    out.push(record);
                }
                at = next;
            }
        }
        Ok(out)
    }

    /// Drop every segment whose last lsn is `<= through`. A segment that still
    /// holds a later lsn stays whole. `through` is the lsn every copy has applied.
    pub fn prune(&mut self, through: i64) -> anyhow::Result<u32> {
        let mut dropped = 0;
        let mut kept = Vec::new();
        for segment in self.segments.drain(..) {
            if segment.end <= through {
                fs::remove_file(&segment.path)
                    .with_context(|| format!("drop {}", segment.path.display()))?;
                dropped += 1;
            } else {
                kept.push(segment);
            }
        }
        self.segments = kept;
        Ok(dropped)
    }

    /// Segment files only. A prune leaves no tombstone beside them.
    pub fn files(&self) -> anyhow::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.dir).context("list journal")? {
            let entry = entry.context("journal entry")?;
            if let Some(name) = entry.file_name().to_str() {
                names.push(name.to_string());
            }
        }
        names.sort();
        Ok(names)
    }
}

fn load_segment(path: &Path) -> anyhow::Result<Option<Segment>> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .with_context(|| format!("open {}", path.display()))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).context("read segment")?;
    let mut at = 0;
    let mut start = None;
    let mut end = 0;
    let mut entries = 0;
    let mut good = 0;
    while at < bytes.len() {
        let Some((record, next)) = decode(&bytes, at) else {
            break;
        };
        if start.is_none() {
            start = Some(record.lsn);
        }
        end = record.lsn;
        entries += 1;
        good = next;
        at = next;
    }
    if good < bytes.len() {
        file.set_len(good as u64).context("truncate torn tail")?;
    }
    let Some(start) = start else {
        fs::remove_file(path).ok();
        return Ok(None);
    };
    Ok(Some(Segment {
        start,
        end,
        entries,
        bytes: good as u64,
        path: path.to_path_buf(),
    }))
}

fn encode(record: &Record) -> Vec<u8> {
    let tag = record.tag.as_bytes();
    let mut out = Vec::with_capacity(26 + tag.len() + record.body.len());
    out.extend_from_slice(&MAGIC.to_le_bytes());
    out.extend_from_slice(&(record.body.len() as u32).to_le_bytes());
    out.extend_from_slice(&record.lsn.to_le_bytes());
    out.extend_from_slice(&record.fence.to_le_bytes());
    out.extend_from_slice(&(tag.len() as u16).to_le_bytes());
    out.extend_from_slice(tag);
    out.extend_from_slice(&record.body);
    out
}

fn decode(bytes: &[u8], at: usize) -> Option<(Record, usize)> {
    if at >= bytes.len() || bytes.len() - at < 26 {
        return None;
    }
    let magic = u32::from_le_bytes(bytes[at..at + 4].try_into().ok()?);
    if magic != MAGIC {
        return None;
    }
    let body_len = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().ok()?) as usize;
    let lsn = i64::from_le_bytes(bytes[at + 8..at + 16].try_into().ok()?);
    let fence = i64::from_le_bytes(bytes[at + 16..at + 24].try_into().ok()?);
    let tag_len = u16::from_le_bytes(bytes[at + 24..at + 26].try_into().ok()?) as usize;
    let tag_at = at + 26;
    let body_at = tag_at + tag_len;
    let end = body_at + body_len;
    if end > bytes.len() {
        return None;
    }
    let tag = std::str::from_utf8(&bytes[tag_at..body_at])
        .ok()?
        .to_string();
    let body = bytes[body_at..end].to_vec();
    Some((
        Record {
            lsn,
            fence,
            tag,
            body,
        },
        end,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory no other test in this process shares. The clock alone is
    /// not enough: on macOS it ticks in microseconds, so two tests running in
    /// parallel can read the same value.
    fn scratch() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "venus-journal-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&path);
        path
    }

    fn record(lsn: i64, body: &[u8]) -> Record {
        Record {
            lsn,
            fence: 1,
            tag: "t".into(),
            body: body.to_vec(),
        }
    }

    #[test]
    fn a_segment_prune_drops_files_and_leaves_no_tombstones() {
        let dir = scratch();
        let mut journal = Journal::open(&dir, 4, 1_000_000).unwrap();
        for lsn in 1..=10 {
            journal.append(&record(lsn, b"row")).unwrap();
        }
        assert_eq!(journal.files().unwrap().len(), 3);
        let dropped = journal.prune(8).unwrap();
        assert_eq!(dropped, 2, "segments 1..=4 and 5..=8");
        let files = journal.files().unwrap();
        assert!(
            files.iter().all(|name| name.ends_with(".seg")),
            "a tombstone was left behind: {files:?}"
        );
        assert_eq!(files.len(), 1);
        assert_eq!(journal.oldest(), Some(9));
        assert_eq!(journal.tip(), 10);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn catch_up_reads_from_the_oldest_remaining_entry() {
        let dir = scratch();
        let mut journal = Journal::open(&dir, 4, 1_000_000).unwrap();
        for lsn in 1..=10 {
            journal.append(&record(lsn, &lsn.to_le_bytes())).unwrap();
        }
        journal.prune(4).unwrap();
        let err = journal.read_range(1, 10).unwrap_err();
        assert!(
            format!("{err:#}").contains("pruned"),
            "a pruned lsn was still readable: {err:#}"
        );
        let rows = journal.read_range(5, 10).unwrap();
        assert_eq!(
            rows.iter().map(|row| row.lsn).collect::<Vec<_>>(),
            vec![5, 6, 7, 8, 9, 10]
        );
        assert_eq!(rows[0].body, 5_i64.to_le_bytes());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_segment_keeps_an_entry_the_copy_has_not_applied() {
        let dir = scratch();
        let mut journal = Journal::open(&dir, 4, 1_000_000).unwrap();
        for lsn in 1..=8 {
            journal.append(&record(lsn, b"x")).unwrap();
        }
        assert_eq!(journal.prune(6).unwrap(), 1, "only 1..=4 is fully applied");
        assert_eq!(journal.oldest(), Some(5));
        assert_eq!(
            journal
                .read_range(5, 8)
                .unwrap()
                .iter()
                .map(|row| row.lsn)
                .collect::<Vec<_>>(),
            vec![5, 6, 7, 8]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_torn_tail_is_not_a_record() {
        let dir = scratch();
        let mut journal = Journal::open(&dir, 10, 1_000_000).unwrap();
        journal.append(&record(1, b"ok")).unwrap();
        let path = journal.files().unwrap();
        let file = dir.join(&path[0]);
        let mut raw = fs::read(&file).unwrap();
        raw.extend_from_slice(&[1, 2, 3, 4]);
        fs::write(&file, &raw).unwrap();
        drop(journal);
        let journal = Journal::open(&dir, 10, 1_000_000).unwrap();
        assert_eq!(journal.tip(), 1);
        assert_eq!(fs::metadata(&file).unwrap().len(), (raw.len() - 4) as u64);
        let _ = fs::remove_dir_all(&dir);
    }
}
