//! Append-only ledger log.
//!
//! The log is a directory of JSON Lines segment files, one record per ledger, in ledger order.
//! A segment holds the ledgers `[start, start + SEGMENT_LEDGERS)` and is named
//! `ledgers-<start>.jsonl`, with `start` zero-padded so that names sort in ledger order.
//!
//! A finished segment may be compressed with zstd ([`compress_finished`]); it is then named
//! `ledgers-<start>.jsonl.zst`. Readers take either, and a [`Position`] counts bytes of the
//! uncompressed lines, so it means the same in both. If both files exist the plain one counts.
//!
//! There is one writer ([`LogWriter`], used by `ingest-fetch`) and any number of readers
//! ([`LogReader`], used by `ingest-process`), each with its own [`Position`].
//!
//! Crash safety: a record is one line, written with a single `write_all` and then synced. If the
//! writer dies mid-line, the next [`LogWriter::open`] truncates the partial line. Readers never
//! consume a line without its trailing newline, so a partial line is never seen.

mod compress;
mod stop;
pub use compress::{compress_finished, Compressed};
pub use stop::Stop;

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Ledgers per segment file. 10 000 ledgers is about 10 hours of mainnet.
pub const SEGMENT_LEDGERS: u32 = 10_000;

const SEGMENT_PREFIX: &str = "ledgers-";
const SEGMENT_SUFFIX: &str = ".jsonl";
const PACKED_SUFFIX: &str = ".jsonl.zst";
/// Lock file inside the log directory. Not a segment, so `list_segments` skips it.
const LOCK_FILE: &str = ".lock";

/// One line of the log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Record {
    /// A quorum-validated ledger and its proven transaction set.
    Ledger(LedgerRecord),
    /// A ledger the fetcher could not get. A backfill job can fill it later.
    Gap(GapRecord),
}

impl Record {
    /// Ledger sequence this record is for.
    pub fn seq(&self) -> u32 {
        match self {
            Record::Ledger(l) => l.seq,
            Record::Gap(g) => g.seq,
        }
    }
}

/// A ledger as returned by the light node's `tx_set` RPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerRecord {
    /// Ledger sequence.
    pub seq: u32,
    /// Ledger hash, uppercase hex.
    pub hash: String,
    /// Transaction SHAMap root from the ledger header, uppercase hex.
    pub tx_root: String,
    /// Close time in seconds since the Ripple epoch (2000-01-01 UTC).
    pub close_time: u32,
    /// Transactions in `TransactionIndex` order.
    pub txs: Vec<TxRecord>,
}

/// One transaction with its metadata, as raw bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TxRecord {
    /// `TransactionIndex` within the ledger.
    pub index: u32,
    /// Transaction id, uppercase hex.
    pub hash: String,
    /// Serialized transaction, uppercase hex.
    pub tx_blob: String,
    /// Serialized metadata, uppercase hex.
    pub meta_blob: String,
}

/// A ledger the fetcher skipped, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GapRecord {
    /// Ledger sequence.
    pub seq: u32,
    /// Last error from the light node.
    pub reason: String,
}

/// Errors from reading or writing the log.
#[derive(Debug, Error)]
pub enum LogError {
    /// Filesystem error.
    #[error("{path}: {source}")]
    Io {
        /// File or directory involved.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// A complete line that is not a valid record.
    #[error("{path} at byte {offset}: bad record: {source}")]
    BadRecord {
        /// Segment file.
        path: PathBuf,
        /// Byte offset of the line.
        offset: u64,
        /// Parse error.
        #[source]
        source: serde_json::Error,
    },
    /// Another writer holds the directory lock.
    #[error("log directory {} is in use by another writer", dir.display())]
    InUse {
        /// The log directory.
        dir: PathBuf,
    },
    /// The writer was asked to append to a segment that is compressed, so finished.
    #[error("{path} is compressed; nothing can be appended to it")]
    Finished {
        /// The compressed segment.
        path: PathBuf,
    },
    /// Another process is compressing this log.
    #[error("log directory {} is already being compressed", dir.display())]
    Compressing {
        /// The log directory.
        dir: PathBuf,
    },
    /// The disk has too little free space to compress a segment safely.
    #[error("{path} was not compressed: {free} bytes free on its disk, {needed} needed")]
    NoSpace {
        /// The segment, left as it was.
        path: PathBuf,
        /// Free bytes.
        free: u64,
        /// Bytes that must be free.
        needed: u64,
    },
    /// A segment was not compressed because its copy would not have been the same.
    #[error("{path} was not compressed: {reason}")]
    NotCompressed {
        /// The segment, left as it was.
        path: PathBuf,
        /// What was wrong.
        reason: &'static str,
    },
    /// The writer was asked to append out of order.
    #[error("out of order append: ledger {got} after {last}")]
    OutOfOrder {
        /// Last ledger in the log.
        last: u32,
        /// Ledger that was appended.
        got: u32,
    },
}

type Result<T> = std::result::Result<T, LogError>;

fn io_err(path: &Path) -> impl FnOnce(io::Error) -> LogError + '_ {
    move |source| LogError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// First ledger of the segment that holds `seq`.
pub fn segment_start(seq: u32) -> u32 {
    seq - seq % SEGMENT_LEDGERS
}

fn segment_path(dir: &Path, start: u32) -> PathBuf {
    dir.join(format!("{SEGMENT_PREFIX}{start:010}{SEGMENT_SUFFIX}"))
}

fn packed_path(dir: &Path, start: u32) -> PathBuf {
    dir.join(format!("{SEGMENT_PREFIX}{start:010}{PACKED_SUFFIX}"))
}

/// Reads a segment's uncompressed bytes, whichever way it is stored.
pub enum Segment {
    Plain(BufReader<File>),
    Packed(Box<BufReader<zstd::Decoder<'static, BufReader<File>>>>),
}

impl Segment {
    /// Opens the segment of `dir` that starts at `start`. Also returns the file's path.
    pub fn open(dir: &Path, start: u32) -> Result<(Segment, PathBuf)> {
        let path = segment_path(dir, start);
        match File::open(&path) {
            Ok(f) => return Ok((Segment::Plain(BufReader::new(f)), path)),
            // Compressed, perhaps since the caller listed it.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_err(&path)(e)),
        }
        let path = packed_path(dir, start);
        let decoder = File::open(&path)
            .and_then(zstd::Decoder::new)
            .map_err(io_err(&path))?;
        Ok((Segment::Packed(Box::new(BufReader::new(decoder))), path))
    }

    /// Moves to `offset` from the start. A compressed segment must be at its start.
    fn skip_to(&mut self, offset: u64) -> io::Result<()> {
        match self {
            Segment::Plain(r) => r.seek(SeekFrom::Start(offset)).map(drop),
            Segment::Packed(r) => io::copy(&mut r.take(offset), &mut io::sink()).map(drop),
        }
    }
}

impl Read for Segment {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Segment::Plain(r) => r.read(buf),
            Segment::Packed(r) => r.read(buf),
        }
    }
}

impl BufRead for Segment {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        match self {
            Segment::Plain(r) => r.fill_buf(),
            Segment::Packed(r) => r.fill_buf(),
        }
    }

    fn consume(&mut self, n: usize) {
        match self {
            Segment::Plain(r) => r.consume(n),
            Segment::Packed(r) => r.consume(n),
        }
    }
}

/// Segment starts present in `dir`, compressed or not, ascending.
///
/// A scan of the directory can miss a segment that is compressed meanwhile: it may pass the new
/// name's place before that file exists and the old name's after that file is gone. The new file
/// then exists before a second scan starts, so two scans together miss nothing. A reader would
/// skip a missed segment for good.
pub fn list_segments(dir: &Path) -> Result<Vec<u32>> {
    let mut starts = scan_segments(dir)?;
    starts.extend(scan_segments(dir)?);
    starts.sort_unstable();
    starts.dedup();
    Ok(starts)
}

/// One scan of `dir` for segments, in no order.
fn scan_segments(dir: &Path) -> Result<Vec<u32>> {
    let mut starts = Vec::new();
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(starts),
        Err(e) => return Err(io_err(dir)(e)),
    };
    for entry in entries {
        let entry = entry.map_err(io_err(dir))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(num) = name.strip_prefix(SEGMENT_PREFIX).and_then(|n| {
            n.strip_suffix(SEGMENT_SUFFIX)
                .or_else(|| n.strip_suffix(PACKED_SUFFIX))
        }) else {
            continue;
        };
        if let Ok(start) = num.parse::<u32>() {
            starts.push(start);
        }
    }
    Ok(starts)
}

/// Appends records to the log. Only one writer may run per directory.
pub struct LogWriter {
    dir: PathBuf,
    current: Option<(u32, File)>,
    last_seq: Option<u32>,
    /// Holds the exclusive lock on `<dir>/.lock`; released when the writer is dropped.
    _lock: File,
}

impl LogWriter {
    /// Opens `dir`, creating it if needed, and takes an exclusive lock on `<dir>/.lock` for the
    /// writer's lifetime. Fails if another writer holds it. Truncates a partial last line left by a crash and
    /// finds the last ledger written.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir).map_err(io_err(&dir))?;
        let lock_path = dir.join(LOCK_FILE);
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(io_err(&lock_path))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(LogError::InUse { dir });
            }
            Err(std::fs::TryLockError::Error(source)) => {
                return Err(io_err(&lock_path)(source));
            }
        }
        let mut last_seq = None;
        // Search back: the newest segment can be empty if a crash hit right after creating it.
        for &start in list_segments(&dir)?.iter().rev() {
            let path = segment_path(&dir, start);
            let last = if path.exists() {
                repair_tail(&path)?;
                last_record(&path)?
            } else {
                last_packed_record(&dir, start)?
            };
            if let Some(rec) = last {
                last_seq = Some(rec.seq());
                break;
            }
        }
        Ok(Self {
            dir,
            current: None,
            last_seq,
            _lock: lock,
        })
    }

    /// Last ledger in the log, if any.
    pub fn last_seq(&self) -> Option<u32> {
        self.last_seq
    }

    /// Appends one record and syncs it to disk. Records must be in strictly increasing ledger
    /// order.
    pub fn append(&mut self, record: &Record) -> Result<()> {
        let seq = record.seq();
        if let Some(last) = self.last_seq {
            if seq <= last {
                return Err(LogError::OutOfOrder { last, got: seq });
            }
        }
        let start = segment_start(seq);
        if self.current.as_ref().map(|(s, _)| *s) != Some(start) {
            let path = segment_path(&self.dir, start);
            let packed = packed_path(&self.dir, start);
            if packed.exists() && !path.exists() {
                return Err(LogError::Finished { path: packed });
            }
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .map_err(io_err(&path))?;
            self.current = Some((start, file));
        }
        let (_, file) = self.current.as_mut().expect("segment opened above");
        let mut line = serde_json::to_vec(record).expect("records always serialize");
        line.push(b'\n');
        let path = segment_path(&self.dir, start);
        file.write_all(&line).map_err(io_err(&path))?;
        file.sync_data().map_err(io_err(&path))?;
        self.last_seq = Some(seq);
        Ok(())
    }
}

/// Bytes read at a time when searching a segment backwards for a newline.
const TAIL_CHUNK: usize = 64 * 1024;

/// Offset of the last newline before `end`, searching backwards so that a large live segment is
/// not read whole.
fn last_newline_before(file: &mut File, end: u64) -> io::Result<Option<u64>> {
    let mut buf = vec![0; TAIL_CHUNK];
    let mut end = end;
    while end > 0 {
        let start = end.saturating_sub(TAIL_CHUNK as u64);
        let chunk = &mut buf[..(end - start) as usize];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(chunk)?;
        if let Some(i) = chunk.iter().rposition(|&b| b == b'\n') {
            return Ok(Some(start + i as u64));
        }
        end = start;
    }
    Ok(None)
}

/// Truncates `path` after its last newline.
fn repair_tail(path: &Path) -> Result<()> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(io_err(path))?;
    let len = file.metadata().map_err(io_err(path))?.len();
    let keep = last_newline_before(&mut file, len)
        .map_err(io_err(path))?
        .map_or(0, |i| i + 1);
    if keep < len {
        file.set_len(keep).map_err(io_err(path))?;
        file.sync_data().map_err(io_err(path))?;
    }
    Ok(())
}

fn last_record(path: &Path) -> Result<Option<Record>> {
    let mut file = File::open(path).map_err(io_err(path))?;
    let len = file.metadata().map_err(io_err(path))?.len();
    // The line ends at the final newline, or at the end of a file that lacks one.
    let end = match last_newline_before(&mut file, len).map_err(io_err(path))? {
        Some(i) if i + 1 == len => i,
        _ => len,
    };
    if end == 0 {
        return Ok(None);
    }
    let start = last_newline_before(&mut file, end)
        .map_err(io_err(path))?
        .map_or(0, |i| i + 1);
    let mut line = vec![0; (end - start) as usize];
    file.seek(SeekFrom::Start(start)).map_err(io_err(path))?;
    file.read_exact(&mut line).map_err(io_err(path))?;
    serde_json::from_slice(&line)
        .map(Some)
        .map_err(|source| LogError::BadRecord {
            path: path.to_path_buf(),
            offset: start,
            source,
        })
}

/// As [`last_record`], for a compressed segment.
fn last_packed_record(dir: &Path, start: u32) -> Result<Option<Record>> {
    let (mut segment, path) = Segment::open(dir, start)?;
    let (mut last, mut line) = (Vec::new(), Vec::new());
    let mut offset = 0;
    while segment
        .read_until(b'\n', &mut line)
        .map_err(io_err(&path))?
        > 0
    {
        offset += last.len() as u64;
        std::mem::swap(&mut last, &mut line);
        line.clear();
    }
    if last.is_empty() {
        return Ok(None);
    }
    serde_json::from_slice(&last)
        .map(Some)
        .map_err(|source| LogError::BadRecord {
            path,
            offset,
            source,
        })
}

/// Where a reader is in the log: a segment and a byte offset within it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Position {
    /// First ledger of the segment. `0` with offset `0` means "from the start of the log".
    pub segment: u32,
    /// Byte offset of the next unread line in that segment, uncompressed.
    pub offset: u64,
}

/// Reads records in order from a [`Position`]. Returns `None` at the end of the log; call again
/// later to pick up records appended since.
pub struct LogReader {
    dir: PathBuf,
    pos: Position,
    file: Option<(Segment, PathBuf)>,
}

impl LogReader {
    /// Starts reading `dir` at `pos`.
    pub fn new(dir: impl Into<PathBuf>, pos: Position) -> Self {
        Self {
            dir: dir.into(),
            pos,
            file: None,
        }
    }

    /// Position of the next unread record.
    pub fn position(&self) -> Position {
        self.pos
    }

    /// Next complete record and the position just after it, or `None` if there is none yet.
    pub fn next_record(&mut self) -> Result<Option<(Record, Position)>> {
        self.next_record_with(&mut |dir| list_segments(dir))
    }

    /// [`Self::next_record`], with the directory listing passed in so that a test can act as a
    /// writer between the read and the listing.
    fn next_record_with(
        &mut self,
        list: &mut dyn FnMut(&Path) -> Result<Vec<u32>>,
    ) -> Result<Option<(Record, Position)>> {
        // A later segment, seen before the last read of this one.
        let mut later = None;
        loop {
            if self.file.is_none() && !self.open_current()? {
                return Ok(None);
            }
            let (reader, path) = self.file.as_mut().expect("opened above");
            let mut line = Vec::new();
            let n = reader.read_until(b'\n', &mut line).map_err(io_err(path))?;
            if n > 0 && line.ends_with(b"\n") {
                let offset = self.pos.offset;
                let record = serde_json::from_slice(&line[..line.len() - 1]).map_err(|source| {
                    LogError::BadRecord {
                        path: path.clone(),
                        offset,
                        source,
                    }
                })?;
                self.pos.offset += n as u64;
                return Ok(Some((record, self.pos)));
            }
            // End of file, or a line still being written. Rewind past any partial bytes.
            if let Segment::Plain(_) = reader {
                reader.skip_to(self.pos.offset).map_err(io_err(path))?;
            }
            if n > 0 {
                return Ok(None);
            }
            // The writer only creates a later segment after it is done with this one, so a
            // later segment means this one is complete. But the writer may have finished this
            // one after the read above, so read it once more before moving on.
            match later.take() {
                Some(segment) => {
                    self.pos = Position { segment, offset: 0 };
                    self.file = None;
                }
                None => match list(&self.dir)?.into_iter().find(|&s| s > self.pos.segment) {
                    Some(s) => later = Some(s),
                    None => return Ok(None),
                },
            }
        }
    }

    /// Opens the segment at `pos`, or the first segment at or after it. Returns `false` if the
    /// log has no such segment yet.
    fn open_current(&mut self) -> Result<bool> {
        let segments = list_segments(&self.dir)?;
        if !segments.contains(&self.pos.segment) {
            match segments.into_iter().find(|&s| s > self.pos.segment) {
                Some(s) => {
                    self.pos = Position {
                        segment: s,
                        offset: 0,
                    }
                }
                None => return Ok(false),
            }
        }
        let (mut segment, path) = Segment::open(&self.dir, self.pos.segment)?;
        segment.skip_to(self.pos.offset).map_err(io_err(&path))?;
        self.file = Some((segment, path));
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger(seq: u32) -> Record {
        Record::Ledger(LedgerRecord {
            seq,
            hash: format!("{seq:064X}"),
            tx_root: "00".repeat(32),
            close_time: 850_000_000 + seq,
            txs: vec![TxRecord {
                index: 0,
                hash: "AB".repeat(32),
                tx_blob: "1200".into(),
                meta_blob: "2000".into(),
            }],
        })
    }

    fn gap(seq: u32) -> Record {
        Record::Gap(GapRecord {
            seq,
            reason: "lgrNotFound".into(),
        })
    }

    fn drain(reader: &mut LogReader) -> Vec<u32> {
        let mut seqs = Vec::new();
        while let Some((rec, _)) = reader.next_record().unwrap() {
            seqs.push(rec.seq());
        }
        seqs
    }

    #[test]
    fn writes_and_reads_back_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = LogWriter::open(dir.path()).unwrap();
        assert_eq!(w.last_seq(), None);
        for rec in [ledger(5), gap(6), ledger(7)] {
            w.append(&rec).unwrap();
        }
        let mut r = LogReader::new(dir.path(), Position::default());
        assert_eq!(drain(&mut r), vec![5, 6, 7]);
        assert!(r.next_record().unwrap().is_none());
    }

    #[test]
    fn rejects_out_of_order_appends() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = LogWriter::open(dir.path()).unwrap();
        w.append(&ledger(10)).unwrap();
        assert!(matches!(
            w.append(&ledger(10)),
            Err(LogError::OutOfOrder { last: 10, got: 10 })
        ));
        assert!(w.append(&ledger(9)).is_err());
    }

    #[test]
    fn reopening_finds_the_last_ledger_and_drops_a_partial_line() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = LogWriter::open(dir.path()).unwrap();
        w.append(&ledger(1)).unwrap();
        w.append(&ledger(2)).unwrap();
        drop(w);
        let path = segment_path(dir.path(), 0);
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(br#"{"kind":"ledger","seq":3,"ha"#).unwrap();
        drop(f);

        // A reader never returns the partial line.
        let mut r = LogReader::new(dir.path(), Position::default());
        assert_eq!(drain(&mut r), vec![1, 2]);

        let mut w = LogWriter::open(dir.path()).unwrap();
        assert_eq!(w.last_seq(), Some(2));
        w.append(&ledger(3)).unwrap();
        // The same reader continues from where it stopped.
        assert_eq!(drain(&mut r), vec![3]);
    }

    #[test]
    fn crosses_segments_and_resumes_from_a_saved_position() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = LogWriter::open(dir.path()).unwrap();
        let first = SEGMENT_LEDGERS - 2;
        for seq in first..first + 4 {
            w.append(&ledger(seq)).unwrap();
        }
        assert_eq!(list_segments(dir.path()).unwrap(), vec![0, SEGMENT_LEDGERS]);

        let mut r = LogReader::new(dir.path(), Position::default());
        let (_, after_first) = r.next_record().unwrap().unwrap();
        let mut resumed = LogReader::new(dir.path(), after_first);
        assert_eq!(drain(&mut resumed), vec![first + 1, first + 2, first + 3]);
        assert_eq!(resumed.position().segment, SEGMENT_LEDGERS);
    }

    #[test]
    fn records_written_between_the_end_of_a_segment_and_the_next_one_are_not_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = LogWriter::open(dir.path()).unwrap();
        let last = SEGMENT_LEDGERS - 1;
        w.append(&ledger(last - 1)).unwrap();
        let mut r = LogReader::new(dir.path(), Position::default());
        assert_eq!(drain(&mut r), vec![last - 1]);

        // The reader has just seen the end of the first segment. Before it looks for a later
        // one, the writer finishes the first segment and starts the second.
        let mut raced = false;
        let next = r
            .next_record_with(&mut |dir| {
                if !raced {
                    raced = true;
                    w.append(&ledger(last)).unwrap();
                    w.append(&ledger(last + 1)).unwrap();
                }
                list_segments(dir)
            })
            .unwrap();
        assert_eq!(next.map(|(rec, _)| rec.seq()), Some(last));
        assert_eq!(drain(&mut r), vec![last + 1]);
    }

    #[test]
    fn reopening_copes_with_lines_longer_than_one_read() {
        let big = |seq: u32, len: usize| {
            Record::Ledger(LedgerRecord {
                seq,
                hash: "AA".into(),
                tx_root: "BB".into(),
                close_time: 1,
                txs: vec![TxRecord {
                    index: 0,
                    hash: "CC".into(),
                    tx_blob: "12".repeat(len),
                    meta_blob: "20".into(),
                }],
            })
        };
        let dir = tempfile::tempdir().unwrap();
        let mut w = LogWriter::open(dir.path()).unwrap();
        w.append(&big(1, 10)).unwrap();
        w.append(&big(2, 3 * TAIL_CHUNK)).unwrap();
        drop(w);
        assert_eq!(LogWriter::open(dir.path()).unwrap().last_seq(), Some(2));

        let path = segment_path(dir.path(), 0);
        let whole = fs::metadata(&path).unwrap().len();
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(&vec![b'x'; 2 * TAIL_CHUNK + 7]).unwrap();
        drop(f);
        let mut w = LogWriter::open(dir.path()).unwrap();
        assert_eq!(w.last_seq(), Some(2));
        assert_eq!(fs::metadata(&path).unwrap().len(), whole);
        w.append(&big(3, 10)).unwrap();
        let mut r = LogReader::new(dir.path(), Position::default());
        assert_eq!(drain(&mut r), vec![1, 2, 3]);
    }

    #[test]
    fn a_reader_started_before_the_log_exists_picks_it_up() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let mut r = LogReader::new(&log, Position::default());
        assert!(r.next_record().unwrap().is_none());
        let mut w = LogWriter::open(&log).unwrap();
        w.append(&ledger(42)).unwrap();
        assert_eq!(drain(&mut r), vec![42]);
    }

    #[test]
    fn a_corrupt_complete_line_is_an_error_not_a_skip() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = LogWriter::open(dir.path()).unwrap();
        w.append(&ledger(1)).unwrap();
        drop(w);
        let path = segment_path(dir.path(), 0);
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(b"not json\n").unwrap();
        let mut r = LogReader::new(dir.path(), Position::default());
        assert!(r.next_record().unwrap().is_some());
        assert!(matches!(r.next_record(), Err(LogError::BadRecord { .. })));
    }

    #[test]
    fn second_writer_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let _w = LogWriter::open(dir.path()).unwrap();
        let err = LogWriter::open(dir.path()).err().expect("must be refused");
        assert!(err.to_string().contains("in use"), "{err}");
    }

    #[test]
    fn writer_lock_released_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        drop(LogWriter::open(dir.path()).unwrap());
        LogWriter::open(dir.path()).unwrap();
    }

    #[test]
    fn a_reader_works_while_a_writer_holds_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = LogWriter::open(dir.path()).unwrap();
        w.append(&ledger(1)).unwrap();
        let mut r = LogReader::new(dir.path(), Position::default());
        assert_eq!(drain(&mut r), vec![1]);
        assert_eq!(list_segments(dir.path()).unwrap(), vec![0]);
    }
}
