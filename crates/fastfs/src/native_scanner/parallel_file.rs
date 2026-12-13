//! Independent cursors for large, seekable -l inputs. Only unanchored,
//! bounded literals can be split without reconstructing line boundaries.
use super::{
    BinaryDetection, InputEncoding, NativeScanner, ScanResult, detect_encoding, is_cancelled,
};
use crate::native_matcher::NativeMatcher;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_GENERIC_READ, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, ReOpenFile,
};

const SLICE: u64 = 256 * 1024 * 1024;
pub(super) const MIN_BYTES: u64 = SLICE * 2;
const MAX_HELPERS: usize = 7;
static HELPERS: AtomicUsize = AtomicUsize::new(0);

struct Reservation(usize);
impl Drop for Reservation {
    fn drop(&mut self) {
        HELPERS.fetch_sub(self.0, Ordering::Relaxed);
    }
}

fn independent_cursor(file: &File) -> io::Result<File> {
    // Reopen the same object, not the path (which may have been replaced).
    // DuplicateHandle/try_clone would share the original synchronous cursor.
    // SAFETY: file owns a live handle and a successful reopen transfers a new handle.
    unsafe {
        let h = ReOpenFile(
            file.as_raw_handle(),
            FILE_GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            0,
        );
        if h == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(File::from_raw_handle(h))
    }
}

impl NativeScanner {
    pub(super) fn try_split_file(
        &mut self,
        file: &mut File,
        path: &Path,
        matcher: &NativeMatcher,
        overlap: usize,
        cancelled: Option<&AtomicBool>,
    ) -> io::Result<Option<ScanResult>> {
        if self.options.binary_detection != BinaryDetection::Quit
            || self.options.max_matches == Some(0)
            || is_cancelled(cancelled)
        {
            return Ok(None);
        }
        let Ok(meta) = file.metadata() else {
            return Ok(None);
        };
        let len = meta.len();
        if len < MIN_BYTES
            || !meta.is_file()
            || !crate::search_platform::roots_are_fast_storage(&[path.to_owned()])
        {
            return Ok(None);
        }
        let cap = thread::available_parallelism()
            .map_or(1, usize::from)
            .saturating_sub(1)
            .min(MAX_HELPERS);
        let want = (len / SLICE - 1).min(cap as u64) as usize;
        let Ok(old) = HELPERS.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            (n < cap && want > 0).then_some((n + want).min(cap))
        }) else {
            return Ok(None);
        };
        let reserved = Reservation(want.min(cap - old));
        let mut prefix = [0; 6];
        let probe = file.read_exact(&mut prefix);
        file.rewind()?;
        if probe.is_err()
            || detect_encoding(&prefix).0 != InputEncoding::Utf8
            || crate::compression::detect(&prefix).is_some()
        {
            return Ok(None);
        }
        let result = self.scan_slices(file, matcher, overlap, cancelled, len, reserved.0 + 1);
        if is_cancelled(cancelled) {
            return Ok(Some(ScanResult {
                cancelled: true,
                ..Default::default()
            }));
        }
        if let Ok(r) = result
            && file.metadata().is_ok_and(|m| m.len() == len)
        {
            return Ok(Some(r));
        }
        // Retry normally if a helper, reopen or read failed, or length changed.
        file.rewind()?;
        Ok(None)
    }

    fn scan_slices(
        &mut self,
        file: &mut File,
        matcher: &NativeMatcher,
        overlap: usize,
        cancelled: Option<&AtomicBool>,
        len: u64,
        parts: usize,
    ) -> io::Result<ScanResult> {
        let stride = len / parts as u64;
        let binary = AtomicBool::new(false);
        thread::scope(|scope| {
            let mut handles = Vec::new();
            for i in 1..parts {
                let mut input = independent_cursor(file)?;
                let start = stride * i as u64;
                let end = if i + 1 == parts { len } else { start + stride };
                input.seek(SeekFrom::Start(start))?;
                let mut scanner = Self::new(self.options);
                let matcher = matcher.clone();
                let stop = &binary;
                handles.push(thread::Builder::new().spawn_scoped(scope, move || {
                    scanner.scan_part(
                        &mut input,
                        &matcher,
                        overlap,
                        cancelled,
                        stop,
                        end - start,
                        false,
                    )
                })?);
            }
            let mut found =
                self.scan_part(file, matcher, overlap, cancelled, &binary, stride, true)?;
            for h in handles {
                found |= h.join().expect("literal search worker panicked")?;
            }
            if is_cancelled(cancelled) {
                return Ok(ScanResult {
                    cancelled: true,
                    ..Default::default()
                });
            }
            if binary.load(Ordering::Relaxed) {
                return Ok(ScanResult {
                    binary: true,
                    ..Default::default()
                });
            }
            Ok(ScanResult {
                match_count: u64::from(found),
                candidate_count: u64::from(found),
                ..Default::default()
            })
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_part(
        &mut self,
        file: &mut File,
        matcher: &NativeMatcher,
        overlap: usize,
        cancelled: Option<&AtomicBool>,
        binary: &AtomicBool,
        size: u64,
        first: bool,
    ) -> io::Result<bool> {
        // Read past each split so even a maximal Unicode match crossing it
        // fits in one stream. Duplicate matches are immaterial to -l.
        let mut reader = file.take(size + overlap as u64);
        let r = self
            .literal_stream(
                &mut reader,
                matcher,
                overlap,
                cancelled,
                first,
                Some(binary),
            )?
            .ok_or_else(|| io::Error::other("input encoding changed"))?;
        if r.binary {
            binary.store(true, Ordering::Relaxed)
        }
        Ok(r.match_count != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_matcher::MatcherOptions;
    use crate::native_scanner::{ScanMode, ScannerOptions};
    use std::fs;

    #[test]
    fn independent_cursors_agree_with_a_single_stream() {
        let path = std::env::temp_dir().join(format!("fastfs-slices-{}", std::process::id()));
        let matcher = NativeMatcher::build(
            "sqlite3|query",
            MatcherOptions {
                ignore_case: true,
                ..Default::default()
            },
        )
        .unwrap();
        let overlap = matcher.literal_overlap().unwrap();
        let mut scanner = NativeScanner::new(ScannerOptions {
            mode: ScanMode::FilesWithMatches,
            ..Default::default()
        });
        let stride = 65539;
        let len = stride * 3 + 2;
        let mut data = vec![b'.'; len];
        let mut check = |bytes: &[u8], cancelled: bool| {
            let stop = AtomicBool::new(cancelled);
            fs::write(&path, bytes).unwrap();
            let mut file = File::open(&path).unwrap();
            let actual = scanner
                .scan_slices(&mut file, &matcher, overlap, Some(&stop), len as u64, 3)
                .unwrap();
            file.rewind().unwrap();
            let expected = scanner
                .literal_file_match(&mut file, &matcher, overlap, Some(&stop))
                .unwrap()
                .unwrap();
            assert_eq!(actual, expected);
        };
        // A header at an internal split is data, not a new file format.
        data[stride..stride + 2].copy_from_slice(b"\x1f\x8b");
        data[stride * 2..stride * 2 + 2].copy_from_slice(b"\xff\xfe");
        check(&data, false);
        check(&data, true);
        for offset in [
            stride - 1,
            stride - 4,
            stride * 2 - 2,
            len - "ſQLite3".len(),
        ] {
            let range = offset..offset + "ſQLite3".len();
            data[range.clone()].copy_from_slice("ſQLite3".as_bytes());
            check(&data, false);
            data[range].fill(b'.');
        }
        data[..5].copy_from_slice(b"QUERY");
        data[len - 1] = 0;
        check(&data, false);
        fs::remove_file(path).unwrap();
    }
}
