//! Compresses finished segments with zstd.

use std::fs::{self, File, TryLockError};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use crate::{io_err, list_segments, packed_path, segment_path, LogError, Result, Stop};

/// On Mainnet segments this makes files about 6.4 times smaller; the highest levels reach 8 times
/// but take over 30 times as long.
const LEVEL: i32 = 9;
/// Lock file inside the log directory, held while compressing.
const COMPRESS_LOCK: &str = ".compress.lock";
const CHUNK: usize = 1 << 20;
/// Disk space left to the rest of the pipeline: a segment is only compressed if this much stays
/// free even if its copy is as large as the original.
const RESERVE: u64 = 1 << 30;

/// What [`compress_finished`] did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Compressed {
    pub segments: u32,
    /// Bytes of those segments before and after.
    pub before: u64,
    pub after: u64,
}

/// Compresses every finished segment of `dir`: all before the last one with a record in it, which
/// the writer may still append to. Each copy is synced and read back against its original before
/// the original is removed, so a crash at any point loses nothing and the next run finishes the
/// work. A segment that fails is left as it was, and its error returned after the others are done.
/// Returns early, leaving the current segment as it was, when `stop` is requested.
pub fn compress_finished(dir: &Path, stop: &Stop) -> Result<Compressed> {
    compress_with(dir, stop, |d| fs4::available_space(d))
}

/// [`compress_finished`] with the free space of the log's disk given by `free`.
fn compress_with(
    dir: &Path,
    stop: &Stop,
    free: impl Fn(&Path) -> io::Result<u64>,
) -> Result<Compressed> {
    let mut out = Compressed::default();
    let segments = list_segments(dir)?;
    let mut last = None;
    for &start in segments.iter().rev() {
        if has_record(dir, start)? {
            last = Some(start);
            break;
        }
    }
    let todo: Vec<u32> = segments
        .into_iter()
        .filter(|s| last.is_some_and(|l| *s < l) && segment_path(dir, *s).exists())
        .collect();
    if todo.is_empty() {
        return Ok(out);
    }
    let _lock = lock(dir)?;
    let mut failed = None;
    for start in todo {
        match has_room(dir, start, &free).and_then(|()| compress(dir, start, stop)) {
            Ok(Some((before, after))) => {
                out.segments += 1;
                out.before += before;
                out.after += after;
            }
            Ok(None) => break,
            // Trying the others would fill the disk again.
            Err(e) if is_disk_full(&e) => {
                failed = Some(e);
                break;
            }
            Err(e) => failed = failed.or(Some(e)),
        }
    }
    failed.map_or(Ok(out), Err)
}

/// Fails unless the segment's disk has room for its copy and [`RESERVE`].
fn has_room(dir: &Path, start: u32, free: impl Fn(&Path) -> io::Result<u64>) -> Result<()> {
    let path = segment_path(dir, start);
    let needed = fs::metadata(&path).map_err(io_err(&path))?.len() + RESERVE;
    let free = free(dir).map_err(io_err(dir))?;
    if free < needed {
        return Err(LogError::NoSpace { path, free, needed });
    }
    Ok(())
}

fn is_disk_full(e: &LogError) -> bool {
    matches!(e, LogError::Io { source, .. } if source.kind() == io::ErrorKind::StorageFull)
}

/// Whether the segment holds a complete line. A compressed one always does.
fn has_record(dir: &Path, start: u32) -> Result<bool> {
    let path = segment_path(dir, start);
    let file = match File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(e) => return Err(io_err(&path)(e)),
    };
    let mut line = Vec::new();
    (BufReader::new(file).read_until(b'\n', &mut line)).map_err(io_err(&path))?;
    Ok(line.ends_with(b"\n"))
}

fn lock(dir: &Path) -> Result<File> {
    let path = dir.join(COMPRESS_LOCK);
    let file = File::create(&path).map_err(io_err(&path))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(LogError::Compressing {
            dir: dir.to_path_buf(),
        }),
        Err(TryLockError::Error(e)) => Err(io_err(&path)(e)),
    }
}

/// Compresses one segment and removes the original; its size before and after, or `None` when
/// stopped.
fn compress(dir: &Path, start: u32, stop: &Stop) -> Result<Option<(u64, u64)>> {
    let plain = segment_path(dir, start);
    let packed = packed_path(dir, start);
    let tmp: PathBuf = packed.with_extension("zst.tmp");
    let done = write_copy(&plain, &tmp, stop).and_then(|written| match written {
        Some(size) if same(&plain, &tmp, stop)? => Ok(Some(size)),
        _ => Ok(None),
    });
    let before = match done {
        Ok(Some(size)) => size,
        other => {
            // Best effort: the next run overwrites it.
            let _ = fs::remove_file(&tmp);
            return other.map(|_| None);
        }
    };
    let after = fs::metadata(&tmp).map_err(io_err(&tmp))?.len();
    fs::rename(&tmp, &packed).map_err(io_err(&packed))?;
    // The new name must be on disk before the original goes.
    sync_dir(dir)?;
    fs::remove_file(&plain).map_err(io_err(&plain))?;
    sync_dir(dir)?;
    Ok(Some((before, after)))
}

/// Writes and syncs the compressed copy. Returns the original's size, or `None` when stopped.
fn write_copy(plain: &Path, tmp: &Path, stop: &Stop) -> Result<Option<u64>> {
    let mut from = File::open(plain).map_err(io_err(plain))?;
    let to = File::create(tmp).map_err(io_err(tmp))?;
    let mut encoder = zstd::Encoder::new(to, LEVEL).map_err(io_err(tmp))?;
    encoder.include_checksum(true).map_err(io_err(tmp))?;
    let mut chunk = vec![0; CHUNK];
    let (mut size, mut end) = (0, 0);
    loop {
        if stop.is_set() {
            return Ok(None);
        }
        let n = from.read(&mut chunk).map_err(io_err(plain))?;
        if n == 0 {
            break;
        }
        size += n as u64;
        end = chunk[n - 1];
        encoder.write_all(&chunk[..n]).map_err(io_err(tmp))?;
    }
    if size > 0 && end != b'\n' {
        return Err(LogError::NotCompressed {
            path: plain.to_path_buf(),
            reason: "its last line is not complete",
        });
    }
    let to = encoder.finish().map_err(io_err(tmp))?;
    to.sync_all().map_err(io_err(tmp))?;
    Ok(Some(size))
}

/// Reads the copy back and compares it with the original. `false` when stopped; a difference is
/// an error.
fn same(plain: &Path, tmp: &Path, stop: &Stop) -> Result<bool> {
    let mut a = BufReader::with_capacity(CHUNK, File::open(plain).map_err(io_err(plain))?);
    let copy = File::open(tmp)
        .and_then(zstd::Decoder::new)
        .map_err(io_err(tmp))?;
    let mut b = BufReader::with_capacity(CHUNK, copy);
    loop {
        if stop.is_set() {
            return Ok(false);
        }
        let x = a.fill_buf().map_err(io_err(plain))?;
        let y = b.fill_buf().map_err(io_err(tmp))?;
        let n = x.len().min(y.len());
        if x[..n] != y[..n] || (n == 0 && x.len() != y.len()) {
            return Err(LogError::NotCompressed {
                path: plain.to_path_buf(),
                reason: "its copy reads back differently",
            });
        }
        if n == 0 {
            return Ok(true);
        }
        a.consume(n);
        b.consume(n);
    }
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir)
        .and_then(|d| d.sync_all())
        .map_err(io_err(dir))
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::*;
    use std::fs;
    use std::path::PathBuf;

    const N: u32 = SEGMENT_LEDGERS;

    fn rec(seq: u32) -> Record {
        Record::Gap(GapRecord {
            seq,
            reason: "lgrNotFound".repeat(20),
        })
    }

    /// Segments 0 and N finished, 2N being written.
    fn log() -> (tempfile::TempDir, Vec<u32>) {
        let dir = tempfile::tempdir().unwrap();
        let seqs: Vec<u32> = [5, 6, 7, N, N + 1, 2 * N, 2 * N + 1].into();
        let mut w = LogWriter::open(dir.path()).unwrap();
        for &s in &seqs {
            w.append(&rec(s)).unwrap();
        }
        (dir, seqs)
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.starts_with("ledgers-"))
            .collect();
        v.sort();
        v
    }

    fn plain(dir: &Path, start: u32) -> PathBuf {
        dir.join(format!("ledgers-{start:010}.jsonl"))
    }

    fn packed(dir: &Path, start: u32) -> PathBuf {
        dir.join(format!("ledgers-{start:010}.jsonl.zst"))
    }

    fn rest(r: &mut LogReader) -> Vec<u32> {
        std::iter::from_fn(|| r.next_record().unwrap().map(|(r, _)| r.seq())).collect()
    }

    fn all(dir: &Path) -> Vec<u32> {
        rest(&mut LogReader::new(dir, Position::default()))
    }

    fn run(dir: &Path) -> Compressed {
        compress_finished(dir, &Stop::new()).unwrap()
    }

    #[test]
    fn finished_segments_are_compressed_and_read_the_same() {
        let (dir, seqs) = log();
        let before = fs::metadata(plain(dir.path(), 0)).unwrap().len()
            + fs::metadata(plain(dir.path(), N)).unwrap().len();
        let c = run(dir.path());
        assert_eq!((c.segments, c.before), (2, before));
        assert!(c.after < before);
        assert_eq!(
            files(dir.path()),
            [
                "ledgers-0000000000.jsonl.zst",
                "ledgers-0000010000.jsonl.zst",
                "ledgers-0000020000.jsonl"
            ]
        );
        assert_eq!(list_segments(dir.path()).unwrap(), [0, N, 2 * N]);
        assert_eq!(all(dir.path()), seqs);
        // Nothing is left to do.
        assert_eq!(run(dir.path()), Compressed::default());
    }

    #[test]
    fn a_position_saved_before_still_points_at_the_same_record() {
        let (dir, seqs) = log();
        let mut r = LogReader::new(dir.path(), Position::default());
        let mut saved = vec![Position::default()];
        while let Some((_, after)) = r.next_record().unwrap() {
            saved.push(after);
        }
        run(dir.path());
        for (i, pos) in saved.iter().enumerate() {
            let mut r = LogReader::new(dir.path(), *pos);
            assert_eq!(rest(&mut r), seqs[i..]);
            assert_eq!(r.position(), *saved.last().unwrap());
        }
    }

    #[test]
    fn a_reader_in_the_middle_of_a_segment_goes_on() {
        let (dir, seqs) = log();
        let mut r = LogReader::new(dir.path(), Position::default());
        r.next_record().unwrap();
        run(dir.path());
        assert_eq!(rest(&mut r), seqs[1..]);
        // And then follows the segment being written.
        let mut w = LogWriter::open(dir.path()).unwrap();
        w.append(&rec(2 * N + 2)).unwrap();
        assert_eq!(rest(&mut r), [2 * N + 2]);
    }

    #[test]
    fn the_last_segment_with_a_record_is_never_compressed() {
        let (dir, _) = log();
        // As a crash right after creating the next segment leaves it.
        fs::write(plain(dir.path(), 3 * N), "").unwrap();
        assert_eq!(run(dir.path()).segments, 2);
        assert!(plain(dir.path(), 2 * N).exists());
        assert_eq!(
            LogWriter::open(dir.path()).unwrap().last_seq(),
            Some(2 * N + 1)
        );
    }

    #[test]
    fn the_writer_finds_the_last_ledger_in_a_compressed_segment_and_never_adds_to_it() {
        let (dir, _) = log();
        run(dir.path());
        fs::remove_file(plain(dir.path(), 2 * N)).unwrap();
        let mut w = LogWriter::open(dir.path()).unwrap();
        assert_eq!(w.last_seq(), Some(N + 1));
        assert!(w.append(&rec(N + 2)).is_err());
        assert!(!plain(dir.path(), N).exists());
        w.append(&rec(2 * N)).unwrap();
        assert_eq!(all(dir.path()), [5, 6, 7, N, N + 1, 2 * N]);
    }

    #[test]
    fn an_interrupted_run_is_finished_by_the_next() {
        let (dir, seqs) = log();
        // Died while writing one copy, and between finishing another and removing its original.
        fs::write(packed(dir.path(), 0).with_extension("zst.tmp"), "half").unwrap();
        fs::write(packed(dir.path(), N), "not checked by this run").unwrap();
        assert_eq!(list_segments(dir.path()).unwrap(), [0, N, 2 * N]);
        assert_eq!(all(dir.path()), seqs);
        assert_eq!(run(dir.path()).segments, 2);
        assert_eq!(files(dir.path()).len(), 3);
        assert_eq!(all(dir.path()), seqs);
    }

    #[test]
    fn a_segment_with_a_partial_line_is_left_alone() {
        let (dir, _) = log();
        let mut data = fs::read(plain(dir.path(), 0)).unwrap();
        data.extend(b"{\"kind\"");
        fs::write(plain(dir.path(), 0), &data).unwrap();
        assert!(compress_finished(dir.path(), &Stop::new()).is_err());
        assert_eq!(fs::read(plain(dir.path(), 0)).unwrap(), data);
        assert!(!packed(dir.path(), 0).exists());
    }

    #[test]
    fn stop_leaves_the_log_as_it_was() {
        let (dir, _) = log();
        let before = files(dir.path());
        let stop = Stop::new();
        stop.request();
        assert_eq!(compress_finished(dir.path(), &stop).unwrap().segments, 0);
        assert_eq!(files(dir.path()), before);
    }

    #[test]
    fn a_damaged_compressed_segment_is_an_error_not_its_end() {
        let (dir, _) = log();
        run(dir.path());
        let path = packed(dir.path(), 0);
        let data = fs::read(&path).unwrap();
        fs::write(&path, &data[..data.len() - 6]).unwrap();
        let mut r = LogReader::new(dir.path(), Position::default());
        let end = loop {
            match r.next_record() {
                Ok(Some((rec, _))) => assert!(rec.seq() < N, "skipped to the next segment"),
                other => break other,
            }
        };
        assert!(end.is_err());
    }

    #[test]
    fn without_room_for_the_copy_nothing_is_written() {
        let (dir, seqs) = log();
        let size = fs::metadata(plain(dir.path(), 0)).unwrap().len();
        let small = fs::metadata(plain(dir.path(), N)).unwrap().len();
        assert!(small < size);
        let with = |free: u64| compress_with(dir.path(), &Stop::new(), move |_| Ok(free));
        let err = with(RESERVE).unwrap_err();
        assert!(matches!(err, LogError::NoSpace { .. }), "{err}");
        assert!(files(dir.path()).iter().all(|f| f.ends_with(".jsonl")));
        // Room for the smaller one only: it is done, and the other still reported.
        assert!(with(RESERVE + small).is_err());
        assert!(plain(dir.path(), 0).exists() && packed(dir.path(), N).exists());
        assert_eq!(with(RESERVE + size).unwrap().segments, 1);
        assert_eq!(all(dir.path()), seqs);
    }

    #[test]
    fn two_runs_do_not_overlap() {
        let (dir, _) = log();
        let lock = fs::File::create(dir.path().join(".compress.lock")).unwrap();
        lock.lock().unwrap();
        assert!(compress_finished(dir.path(), &Stop::new()).is_err());
        assert_eq!(files(dir.path()).len(), 3);
    }

    #[test]
    fn a_copy_that_differs_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        let stop = Stop::new();
        fs::write(&a, "one\ntwo\n").unwrap();
        write_copy(&a, &b, &stop).unwrap();
        assert!(same(&a, &b, &stop).unwrap());
        for other in ["one\ntwx\n", "one\n", "one\ntwo\nthree\n", ""] {
            fs::write(&a, other).unwrap();
            assert!(same(&a, &b, &stop).is_err(), "{other:?}");
        }
    }

    #[test]
    fn a_listing_during_a_swap_never_misses_a_segment() {
        let dir = tempfile::tempdir().unwrap();
        let count = 200;
        for i in 0..count {
            fs::write(plain(dir.path(), i * N), "").unwrap();
        }
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                for _ in 0..20 {
                    for i in 0..count {
                        let (a, b) = (plain(dir.path(), i * N), packed(dir.path(), i * N));
                        let (from, to) = if a.exists() { (a, b) } else { (b, a) };
                        fs::write(to, "").unwrap();
                        fs::remove_file(from).unwrap();
                    }
                }
                done.store(true, std::sync::atomic::Ordering::Relaxed);
            });
            let (mut scans, mut short) = (0, 0);
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                scans += 1;
                short += u32::from(list_segments(dir.path()).unwrap().len() != count as usize);
            }
            assert_eq!(short, 0, "of {scans} listings");
        });
    }
}
