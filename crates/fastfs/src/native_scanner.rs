//! FastFs' independent, line-oriented file scanner.
//!
//! The scanner deliberately knows nothing about PowerShell output or a
//! particular regular-expression implementation. A matcher can offer a
//! whole-buffer `find_at` fast path, while the same API remains usable for a
//! per-line matcher (which is necessary for decoded UTF-16 input).

#[cfg(test)]
use std::borrow::Cow;
use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Cursor, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};

use memchr::{memchr, memrchr};

use crate::native_matcher::LineMatcher;

mod newlines;
#[cfg(windows)]
mod parallel_file;

const READ_BUFFER_SIZE: usize = 64 * 1024;
const MAX_BLOCK_BYTES: usize = 16 * 1024 * 1024;
const MAX_COLLECTED_BLOCK_MATCHES: usize = 64 * 1024;

/// How an encountered NUL byte is handled.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum BinaryDetection {
    /// Stop searching a file when it contains a NUL character.
    #[default]
    Quit,
    /// Treat NUL as ordinary text.
    Text,
}

/// The output-oriented behaviour requested for a scan.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ScanMode {
    /// Send matching lines and requested context to the sink.
    #[default]
    Standard,
    /// Count matching lines without calling the sink for each line.
    Count,
    /// Stop at the first matching line after reporting it to the sink.
    FilesWithMatches,
}

/// Search controls independent of the command-line parser.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ScannerOptions {
    pub line_number: bool,
    pub before_context: usize,
    pub after_context: usize,
    pub max_matches: Option<u64>,
    pub binary_detection: BinaryDetection,
    pub mode: ScanMode,
}

impl Default for ScannerOptions {
    fn default() -> Self {
        Self {
            line_number: true,
            before_context: 0,
            after_context: 0,
            max_matches: None,
            binary_detection: BinaryDetection::Quit,
            mode: ScanMode::Standard,
        }
    }
}

impl ScannerOptions {
    fn skipped_lines(self, bytes: &[u8]) -> u64 {
        if self.line_number {
            newlines::count(bytes)
        } else {
            0
        }
    }
}

/// A logical line supplied to a [`LineSink`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct ScanLine<'a> {
    pub bytes: &'a [u8],
    pub line_number: u64,
}

#[cfg(test)]
impl ScanLine<'_> {
    /// Returns the line using the same replacement behaviour as
    /// `String::from_utf8_lossy`.
    #[must_use]
    pub(crate) fn text_lossy(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(self.bytes)
    }
}

/// Signals whether a sink wants the scanner to continue.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ScanControl {
    Continue,
    Stop,
}

/// Receives search output without coupling the scanner to its presentation.
pub(crate) trait LineSink {
    fn matched(&mut self, line: ScanLine<'_>) -> io::Result<ScanControl>;
    fn context(&mut self, line: ScanLine<'_>) -> io::Result<ScanControl>;
    fn context_break(&mut self) -> io::Result<ScanControl>;
}

/// Statistics and non-error terminal conditions for one file.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ScanResult {
    /// Matching lines reported to the sink, or the count in [`ScanMode::Count`].
    pub match_count: u64,
    /// Matching logical lines found before output-mode filtering.
    pub candidate_count: u64,
    /// A NUL character ended the scan in [`BinaryDetection::Quit`] mode.
    pub binary: bool,
    /// The shared cancellation flag was set while scanning.
    pub cancelled: bool,
    /// The sink asked the scanner to stop.
    pub stopped: bool,
}

/// Reusable state for scanning many files.
pub(crate) struct PipelineScanner {
    options: ScannerOptions,
    state: StreamState,
    matcher_buffer: Vec<u8>,
    line_number: u64,
    pub(crate) result: ScanResult,
    pub(crate) finished: bool,
}

impl PipelineScanner {
    pub(crate) fn new(options: ScannerOptions) -> Self {
        Self {
            options,
            state: StreamState {
                emit_context_breaks: options.before_context > 0 || options.after_context > 0,
                ..StreamState::default()
            },
            matcher_buffer: Vec::new(),
            line_number: 1,
            result: ScanResult::default(),
            finished: options.max_matches == Some(0),
        }
    }

    /// Each PowerShell text record is newline-terminated, as for native stdin.
    /// Matcher and context state survive between records; input is not retained.
    pub(crate) fn push<M: LineMatcher, S: LineSink>(
        &mut self,
        bytes: &[u8],
        matcher: &M,
        sink: &mut S,
        cancelled: Option<&AtomicBool>,
    ) -> io::Result<()> {
        for full_line in bytes.split_inclusive(|byte| *byte == b'\n') {
            if self.finished || is_cancelled(cancelled) {
                self.result.cancelled |= is_cancelled(cancelled);
                self.finished = true;
                break;
            }
            let (line, terminator) = if let Some(line) = full_line.strip_suffix(b"\r\n") {
                (line, LineTerminator::CrLf)
            } else if let Some(line) = full_line.strip_suffix(b"\n") {
                (line, LineTerminator::Lf)
            } else {
                (full_line, LineTerminator::None)
            };
            let line = if self.line_number == 1 {
                line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line)
            } else {
                line
            };
            if self.options.binary_detection == BinaryDetection::Quit && memchr(0, line).is_some() {
                self.result.binary = true;
                self.finished = true;
                break;
            }
            let (start, len) = prepare_matcher_line(
                &mut self.matcher_buffer,
                line,
                self.line_number == 1,
                terminator,
            );
            if matches!(
                process_stream_line(
                    self.options,
                    &mut self.state,
                    matcher,
                    sink,
                    &self.matcher_buffer,
                    line,
                    start,
                    len,
                    self.line_number,
                    cancelled,
                    &mut self.result,
                )?,
                StreamFlow::Stopped
            ) {
                self.finished = true;
            }
            self.line_number = self.line_number.saturating_add(1);
        }
        Ok(())
    }
}

pub(crate) struct NativeScanner {
    options: ScannerOptions,
    line_buffer: Vec<u8>,
    next_line_buffer: Vec<u8>,
    matcher_buffer: Vec<u8>,
    file_buffer: Vec<u8>,
    file_read_limit: usize,
}

impl Default for NativeScanner {
    fn default() -> Self {
        Self::new(ScannerOptions::default())
    }
}

impl NativeScanner {
    #[must_use]
    pub(crate) fn new(options: ScannerOptions) -> Self {
        Self {
            options,
            line_buffer: Vec::new(),
            next_line_buffer: Vec::new(),
            matcher_buffer: Vec::new(),
            file_buffer: Vec::new(),
            file_read_limit: READ_BUFFER_SIZE,
        }
    }

    pub(crate) fn prefer_large_file_reads(&mut self) {
        self.file_read_limit = 1024 * 1024;
    }

    pub(crate) fn scan_literal_file(
        &mut self,
        file: &mut std::fs::File,
        _path: &std::path::Path,
        _len: u64,
        matcher: &crate::native_matcher::NativeMatcher,
        overlap: usize,
        cancelled: Option<&AtomicBool>,
    ) -> io::Result<Option<ScanResult>> {
        #[cfg(windows)]
        if _len >= parallel_file::MIN_BYTES
            && let Some(r) = self.try_split_file(file, _path, matcher, overlap, cancelled)?
        {
            return Ok(Some(r));
        }
        self.literal_file_match(file, matcher, overlap, cancelled)
    }

    /// Path-only output needs no line numbers, context, or line allocation.
    /// Return None with the reader rewound for encoded/compressed formats.
    /// In binary-quit mode even a late NUL suppresses the match, but the
    /// payload is read only once and memory is independent of line length.
    pub(crate) fn literal_file_match<R: Read + Seek>(
        &mut self,
        reader: &mut R,
        matcher: &crate::native_matcher::NativeMatcher,
        overlap: usize,
        cancelled: Option<&AtomicBool>,
    ) -> io::Result<Option<ScanResult>> {
        let result = self.literal_stream(reader, matcher, overlap, cancelled, true, None)?;
        if result.is_none() {
            reader.rewind()?;
        }
        Ok(result)
    }

    fn literal_stream<R: Read>(
        &mut self,
        reader: &mut R,
        matcher: &crate::native_matcher::NativeMatcher,
        overlap: usize,
        cancelled: Option<&AtomicBool>,
        mut first: bool,
        binary_found: Option<&AtomicBool>,
    ) -> io::Result<Option<ScanResult>> {
        let mut result = ScanResult::default();
        if self.options.max_matches == Some(0) {
            return Ok(Some(result));
        }
        let quit_binary = self.options.binary_detection == BinaryDetection::Quit;
        let ascii_anchor = matcher.required_ascii_case_pair();
        let mut keep = 0;
        let mut chunk = READ_BUFFER_SIZE;
        let buf = &mut self.file_buffer;
        loop {
            if is_cancelled(cancelled) || is_cancelled(binary_found) {
                return Ok(Some(ScanResult {
                    cancelled: true,
                    ..Default::default()
                }));
            }
            if buf.len() < keep + chunk {
                buf.resize(keep + chunk, 0);
            }
            let mut len = keep;
            // Six bytes distinguish a compressed stream/BOM even on a short read.
            loop {
                match reader.read(&mut buf[len..keep + chunk]) {
                    Ok(0) => break,
                    Ok(n) => {
                        len += n;
                        if !first || len >= 6 {
                            break;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                        if is_cancelled(cancelled) {
                            return Ok(Some(ScanResult {
                                cancelled: true,
                                ..Default::default()
                            }));
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
            if len == keep {
                break;
            }
            let start = if first {
                let (encoding, bom) = detect_encoding(&buf[..len]);
                if encoding != InputEncoding::Utf8
                    || crate::compression::detect(&buf[..len]).is_some()
                {
                    return Ok(None);
                }
                first = false;
                bom
            } else {
                0
            };
            let window = &buf[start..len];
            // On a negative block one vectorized pass can rule out both
            // a match and a NUL. Include the overlap for cross-read matches.
            let mut check_binary = quit_binary;
            let mut check_match = result.match_count == 0;
            if check_match {
                if quit_binary && matcher.can_skip_window(window) {
                    check_binary = false;
                    check_match = false;
                } else if !quit_binary
                    && let Some((lower, upper)) = ascii_anchor
                    && memchr::memchr2(lower, upper, window).is_none()
                {
                    check_match = false;
                }
            }
            if check_binary && memchr(0, &buf[keep..len]).is_some() {
                return Ok(Some(ScanResult {
                    binary: true,
                    ..Default::default()
                }));
            }
            if check_match && matcher.contains_literal_window(window) {
                result.match_count = 1;
                result.candidate_count = 1;
                if !quit_binary {
                    break;
                }
            }
            keep = if result.match_count == 0 {
                overlap.min(len - start)
            } else {
                0
            };
            buf.copy_within(len - keep..len, 0);
            chunk = 512 * 1024;
        }
        Ok(Some(result))
    }

    #[cfg(test)]
    fn scan_reader<R: Read + Seek, M: LineMatcher, S: LineSink>(
        &mut self,
        reader: R,
        matcher: &M,
        sink: &mut S,
        cancelled: Option<&AtomicBool>,
    ) -> io::Result<ScanResult> {
        self.scan_input(reader, 0, matcher, sink, cancelled)
    }

    /// Scans one reader. The generic matcher and sink keep the hot path
    /// statically dispatched; no per-line trait-object call is required.
    pub(crate) fn scan_input<R, M, S>(
        &mut self,
        reader: R,
        size_hint: u64,
        matcher: &M,
        sink: &mut S,
        cancelled: Option<&AtomicBool>,
    ) -> io::Result<ScanResult>
    where
        R: Read + Seek,
        M: LineMatcher,
        S: LineSink,
    {
        let mut result = ScanResult::default();
        if self.options.max_matches == Some(0) {
            return Ok(result);
        }
        if is_cancelled(cancelled) {
            result.cancelled = true;
            return Ok(result);
        }

        let mut source = CancelReader::new(reader, cancelled);
        if !matcher.supports_block_search() {
            // Probe without seeking, including readers that return short reads.
            let mut prefix = [0; 6];
            let mut len = 0;
            while len < prefix.len() {
                match source.read(&mut prefix[len..]) {
                    Ok(0) => break,
                    Ok(read) => len += read,
                    Err(_) if is_cancelled(cancelled) => {
                        result.cancelled = true;
                        return Ok(result);
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error),
                }
            }
            let input = Cursor::new(&prefix[..len]).chain(source);
            return if let Some(kind) = crate::compression::detect(&prefix[..len]) {
                self.scan_compressed_reader(kind, input, matcher, sink, cancelled, result)
            } else {
                self.scan_stream_reader(input, matcher, sink, cancelled, result)
            };
        }

        match self.read_whole_file(&mut source.inner, size_hint, cancelled)? {
            WholeFileRead::Compressed(kind, used) => {
                // Reuse the normal first read for detection: ordinary files do
                // not pay for an extra allocation, read, or seek. Restore the
                // reusable buffer even if decoding fails or the sink stops.
                let replay = std::mem::take(&mut self.file_buffer);
                let input = Cursor::new(&replay[..used]).chain(source);
                let outcome =
                    self.scan_compressed_reader(kind, input, matcher, sink, cancelled, result);
                self.file_buffer = replay;
                outcome
            }
            WholeFileRead::Complete(used) => {
                let replay = std::mem::take(&mut self.file_buffer);
                let (encoding, bom_len) = detect_encoding(&replay[..used]);
                let bytes = &replay[bom_len..used];
                let outcome = match encoding {
                    InputEncoding::Utf8 => {
                        self.scan_block_bytes(bytes, matcher, sink, cancelled, result)
                    }
                    InputEncoding::Utf16Le | InputEncoding::Utf16Be => {
                        let buffered = Cursor::new(bytes);
                        let endian = if encoding == InputEncoding::Utf16Le {
                            Utf16Endian::Little
                        } else {
                            Utf16Endian::Big
                        };
                        self.scan_utf16_stream(buffered, endian, matcher, sink, cancelled, result)
                    }
                };
                self.file_buffer = replay;
                outcome
            }
            WholeFileRead::Binary => Ok(ScanResult {
                binary: true,
                ..result
            }),
            WholeFileRead::Cancelled => Ok(ScanResult {
                cancelled: true,
                ..result
            }),
            WholeFileRead::TooLarge(used) => {
                let mut replay = std::mem::take(&mut self.file_buffer);
                replay.truncate(used);
                let (encoding, _) = detect_encoding(&replay);
                if encoding == InputEncoding::Utf8
                    && self.options.binary_detection == BinaryDetection::Quit
                {
                    // The prefix was already checked during read_whole_file.
                    // Reuse its allocation for larger, cancellable reads.
                    replay.resize(512 * 1024, 0);
                    let tail_has_nul =
                        match stream_contains_nul(&mut source, &mut replay, cancelled) {
                            Ok(found) => found,
                            Err(_error) if is_cancelled(cancelled) => {
                                return Ok(ScanResult {
                                    cancelled: true,
                                    ..result
                                });
                            }
                            Err(error) => return Err(error),
                        };
                    if tail_has_nul {
                        return Ok(ScanResult {
                            binary: true,
                            ..result
                        });
                    }
                    if is_cancelled(cancelled) {
                        return Ok(ScanResult {
                            cancelled: true,
                            ..result
                        });
                    }
                    source.seek(SeekFrom::Start(0))?;
                    return self.scan_stream_reader(source, matcher, sink, cancelled, result);
                }
                let chained = Cursor::new(replay).chain(source);
                self.scan_stream_reader(chained, matcher, sink, cancelled, result)
            }
        }
    }

    pub(crate) fn scan_compressed_reader<R, M, S>(
        &mut self,
        kind: crate::compression::Compression,
        reader: R,
        matcher: &M,
        sink: &mut S,
        cancelled: Option<&AtomicBool>,
        mut result: ScanResult,
    ) -> io::Result<ScanResult>
    where
        R: Read,
        M: LineMatcher,
        S: LineSink,
    {
        if self.options.max_matches == Some(0) {
            return Ok(result);
        }
        if is_cancelled(cancelled) {
            result.cancelled = true;
            return Ok(result);
        }
        // Both sides are cancellable, including compressed input consumed by
        // the decoder before it produces output. Concatenated and skippable
        // frames are handled by the decoder, without temporary files.
        let decoder = crate::compression::decoder(kind, CancelReader::new(reader, cancelled))?;
        self.scan_stream_reader(
            CancelReader::new(decoder, cancelled),
            matcher,
            sink,
            cancelled,
            result,
        )
    }

    fn scan_stream_reader<R, M, S>(
        &mut self,
        reader: R,
        matcher: &M,
        sink: &mut S,
        cancelled: Option<&AtomicBool>,
        mut result: ScanResult,
    ) -> io::Result<ScanResult>
    where
        R: Read,
        M: LineMatcher,
        S: LineSink,
    {
        let mut source = BufReader::with_capacity(READ_BUFFER_SIZE, reader);
        let (encoding, bom_len) = match source.fill_buf() {
            Ok(bytes) => detect_encoding(bytes),
            Err(_error) if is_cancelled(cancelled) => {
                result.cancelled = true;
                return Ok(result);
            }
            Err(error) => return Err(error),
        };
        source.consume(bom_len);
        match encoding {
            InputEncoding::Utf8 => self.scan_utf8_stream(source, matcher, sink, cancelled, result),
            InputEncoding::Utf16Le => self.scan_utf16_stream(
                source,
                Utf16Endian::Little,
                matcher,
                sink,
                cancelled,
                result,
            ),
            InputEncoding::Utf16Be => {
                self.scan_utf16_stream(source, Utf16Endian::Big, matcher, sink, cancelled, result)
            }
        }
    }

    /// Scans an already resident byte buffer without copying it into the
    /// scanner's reusable file buffer. This is the mmap-friendly entry point
    /// for a small explicit file set.
    #[cfg(test)]
    pub(crate) fn scan_bytes<M, S>(
        &mut self,
        bytes: &[u8],
        matcher: &M,
        sink: &mut S,
        cancelled: Option<&AtomicBool>,
    ) -> io::Result<ScanResult>
    where
        M: LineMatcher,
        S: LineSink,
    {
        let mut result = ScanResult::default();
        if self.options.max_matches == Some(0) {
            return Ok(result);
        }
        if is_cancelled(cancelled) {
            result.cancelled = true;
            return Ok(result);
        }

        let (encoding, bom_len) = detect_encoding(bytes);
        if encoding != InputEncoding::Utf8 {
            // UTF-16 requires lossily decoding code units into the reusable
            // line buffer. The reader path retains the same BOM semantics.
            return self.scan_reader(Cursor::new(bytes), matcher, sink, cancelled);
        }
        let haystack = &bytes[bom_len..];
        if self.options.binary_detection == BinaryDetection::Quit
            && memchr(b'\0', haystack).is_some()
        {
            result.binary = true;
            return Ok(result);
        }
        if matcher.supports_block_search() {
            self.scan_block_bytes(haystack, matcher, sink, cancelled, result)
        } else {
            self.scan_utf8_stream(Cursor::new(haystack), matcher, sink, cancelled, result)
        }
    }

    fn read_whole_file<R>(
        &mut self,
        mut reader: R,
        size_hint: u64,
        cancelled: Option<&AtomicBool>,
    ) -> io::Result<WholeFileRead>
    where
        R: Read,
    {
        // Keep initialized storage across files. Only the prefix ending at
        // 'used' belongs to this input, even after a short read or an error.
        let mut used = 0usize;
        let hint = size_hint.min(MAX_BLOCK_BYTES as u64) as usize;
        let buf = &mut self.file_buffer;
        if buf.len() < READ_BUFFER_SIZE {
            buf.resize(READ_BUFFER_SIZE, 0);
        }
        let mut encoding = None;
        loop {
            if is_cancelled(cancelled) {
                return Ok(WholeFileRead::Cancelled);
            }
            let start = used;
            let remaining = MAX_BLOCK_BYTES + 1 - start;
            // Preserve the 64 KiB first read for source trees, then amortize
            // ReadFile calls for large files. Cancellation is checked between
            // reads and the existing whole-file size cap is unchanged.
            let chunk_size = start
                .saturating_mul(2)
                .clamp(READ_BUFFER_SIZE, self.file_read_limit);
            let request = remaining.min(chunk_size);
            let next = if start < buf.len() {
                let end = (start + request).min(buf.len());
                reader.read(&mut buf[start..end])
            } else {
                // File::read_buf can fill spare capacity without first zeroing
                // it. Use the stable, bounded read_to_end adapter to reach it.
                // Allow one byte past the hint; only a real EOF ends the scan.
                let limit = if start <= hint {
                    buf.reserve_exact(hint + 1 - start);
                    request.min(hint + 1 - start)
                } else {
                    buf.reserve(request);
                    request
                };
                reader.by_ref().take(limit as u64).read_to_end(buf)
            };
            let read = match next {
                Ok(read) => read,
                Err(_error) if is_cancelled(cancelled) => return Ok(WholeFileRead::Cancelled),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            used += read;
            let bytes = &buf[..used];
            if start < 6
                && read != 0
                && let Some(kind) = crate::compression::detect(bytes)
            {
                return Ok(WholeFileRead::Compressed(kind, used));
            }
            if self.options.binary_detection == BinaryDetection::Quit {
                if encoding.is_none() && (used >= 3 || read == 0) {
                    let (detected, bom_len) = detect_encoding(bytes);
                    encoding = Some(detected);
                    if detected == InputEncoding::Utf8 && memchr(0, &bytes[bom_len..]).is_some() {
                        return Ok(WholeFileRead::Binary);
                    }
                } else if encoding == Some(InputEncoding::Utf8)
                    && memchr(0, &bytes[start..]).is_some()
                {
                    return Ok(WholeFileRead::Binary);
                }
            }
            if read == 0 {
                return Ok(WholeFileRead::Complete(used));
            }
            // A known large file can stream immediately after the header and
            // binary probe. Unknown or stale sizes still have a hard cap.
            if used > MAX_BLOCK_BYTES
                || (used >= READ_BUFFER_SIZE && size_hint > MAX_BLOCK_BYTES as u64)
            {
                return Ok(WholeFileRead::TooLarge(used));
            }
        }
    }

    fn scan_block_bytes<M, S>(
        &mut self,
        haystack: &[u8],
        matcher: &M,
        sink: &mut S,
        cancelled: Option<&AtomicBool>,
        mut result: ScanResult,
    ) -> io::Result<ScanResult>
    where
        M: LineMatcher,
        S: LineSink,
    {
        if self.options.mode == ScanMode::Count {
            return self.scan_block_count(haystack, matcher, cancelled, result);
        }
        if self.options.mode == ScanMode::Standard
            && self.options.before_context == 0
            && self.options.after_context == 0
        {
            return self.scan_block_without_context(haystack, matcher, sink, cancelled, result);
        }
        let collected = self.collect_block_matches(haystack, matcher, cancelled)?;
        if collected.overflowed {
            let buffered = BufReader::with_capacity(READ_BUFFER_SIZE, Cursor::new(haystack));
            return self.scan_utf8_stream(buffered, matcher, sink, cancelled, result);
        }
        result.candidate_count = u64::try_from(collected.matches.len()).unwrap_or(u64::MAX);
        if collected.cancelled {
            result.cancelled = true;
            return Ok(result);
        }
        let matches = collected.matches;
        if matches.is_empty() {
            return Ok(result);
        }
        if is_cancelled(cancelled) {
            result.cancelled = true;
            return Ok(result);
        }

        match self.options.mode {
            ScanMode::Count => {
                result.match_count =
                    u64::try_from(self.primary_match_len(matches.len())).unwrap_or(u64::MAX);
                Ok(result)
            }
            ScanMode::FilesWithMatches => {
                let matched = matches[0];
                let bytes =
                    logical_line_bytes(&haystack[matched.line_start..matched.line_full_end]);
                result.match_count = 1;
                if sink.matched(ScanLine {
                    bytes,
                    line_number: matched.line_number,
                })? == ScanControl::Stop
                {
                    result.stopped = true;
                }
                Ok(result)
            }
            ScanMode::Standard => {
                let groups = self.output_groups(haystack, &matches);
                self.emit_block_groups(haystack, &matches, &groups, sink, cancelled, &mut result)?;
                Ok(result)
            }
        }
    }

    fn scan_block_count<M>(
        &self,
        haystack: &[u8],
        matcher: &M,
        cancelled: Option<&AtomicBool>,
        mut result: ScanResult,
    ) -> io::Result<ScanResult>
    where
        M: LineMatcher,
    {
        let mut at = 0;
        while at < haystack.len() {
            if is_cancelled(cancelled) {
                result.cancelled = true;
                return Ok(result);
            }
            let Some(found) = matcher.find_at(haystack, at) else {
                return Ok(result);
            };
            if found.start < at || found.end < found.start || found.end > haystack.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "FastFs rg matcher returned an invalid match range",
                ));
            }
            if found.start == haystack.len() {
                if haystack.last() == Some(&b'\n') {
                    return Ok(result);
                }
                let line_start = memrchr(b'\n', haystack)
                    .map(|offset| offset + 1)
                    .unwrap_or(0);
                if line_start < at {
                    return Ok(result);
                }
                result.candidate_count = result.candidate_count.saturating_add(1);
                result.match_count = result.match_count.saturating_add(1);
                return Ok(result);
            }

            let line_full_end = memchr(b'\n', &haystack[found.start..])
                .map(|offset| found.start + offset + 1)
                .unwrap_or(haystack.len());
            result.candidate_count = result.candidate_count.saturating_add(1);
            result.match_count = result.match_count.saturating_add(1);
            if reached_limit(result.match_count, self.options.max_matches)
                || line_full_end == haystack.len()
            {
                return Ok(result);
            }
            at = line_full_end;
        }
        Ok(result)
    }

    fn scan_block_without_context<M, S>(
        &self,
        haystack: &[u8],
        matcher: &M,
        sink: &mut S,
        cancelled: Option<&AtomicBool>,
        mut result: ScanResult,
    ) -> io::Result<ScanResult>
    where
        M: LineMatcher,
        S: LineSink,
    {
        let mut at = 0;
        let mut next_line_number = 1_u64;
        while at < haystack.len() {
            if is_cancelled(cancelled) {
                result.cancelled = true;
                return Ok(result);
            }
            let Some(found) = matcher.find_at(haystack, at) else {
                return Ok(result);
            };
            if is_cancelled(cancelled) {
                result.cancelled = true;
                return Ok(result);
            }
            if found.start < at || found.end < found.start || found.end > haystack.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "FastFs rg matcher returned an invalid match range",
                ));
            }

            let (line_start, line_full_end, line_number) = if found.start == haystack.len() {
                if haystack.last() == Some(&b'\n') {
                    return Ok(result);
                }
                let line_start = memrchr(b'\n', haystack)
                    .map(|offset| offset + 1)
                    .unwrap_or(0);
                if line_start < at {
                    return Ok(result);
                }
                let skipped = self.options.skipped_lines(&haystack[at..line_start]);
                (
                    line_start,
                    haystack.len(),
                    next_line_number.saturating_add(skipped),
                )
            } else {
                let between = &haystack[at..found.start];
                let skipped = self.options.skipped_lines(between);
                let line_start = memrchr(b'\n', between)
                    .map(|offset| at + offset + 1)
                    .unwrap_or(at);
                let line_full_end = memchr(b'\n', &haystack[found.start..])
                    .map(|offset| found.start + offset + 1)
                    .unwrap_or(haystack.len());
                (
                    line_start,
                    line_full_end,
                    next_line_number.saturating_add(skipped),
                )
            };

            result.candidate_count = result.candidate_count.saturating_add(1);
            result.match_count = result.match_count.saturating_add(1);
            if sink.matched(ScanLine {
                bytes: logical_line_bytes(&haystack[line_start..line_full_end]),
                line_number,
            })? == ScanControl::Stop
            {
                result.stopped = true;
                return Ok(result);
            }
            if reached_limit(result.match_count, self.options.max_matches)
                || line_full_end == haystack.len()
            {
                return Ok(result);
            }
            at = line_full_end;
            next_line_number = line_number.saturating_add(1);
        }
        Ok(result)
    }

    fn collect_block_matches<M>(
        &self,
        haystack: &[u8],
        matcher: &M,
        cancelled: Option<&AtomicBool>,
    ) -> io::Result<BlockMatchCollection>
    where
        M: LineMatcher,
    {
        let mut matches = Vec::new();
        let mut at = 0;
        let mut next_line_number = 1_u64;
        let mut selected_matches = 0_usize;
        let maximum = self
            .options
            .max_matches
            .map(|value| usize::try_from(value).unwrap_or(usize::MAX));
        let mut context_end_after_limit = None;

        while at < haystack.len() {
            if context_end_after_limit.is_some_and(|end| at >= end) {
                break;
            }
            if is_cancelled(cancelled) {
                return Ok(BlockMatchCollection {
                    matches,
                    cancelled: true,
                    overflowed: false,
                });
            }
            let Some(found) = matcher.find_at(haystack, at) else {
                break;
            };
            if is_cancelled(cancelled) {
                return Ok(BlockMatchCollection {
                    matches,
                    cancelled: true,
                    overflowed: false,
                });
            }
            if found.start < at || found.end < found.start || found.end > haystack.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "FastFs rg matcher returned an invalid match range",
                ));
            }
            if context_end_after_limit.is_some_and(|end| found.start >= end) {
                break;
            }
            if found.start == haystack.len() {
                // A terminal zero-width match belongs to the final logical
                // line only when that line has no terminating LF. This is
                // needed for patterns such as `$` and `\z`, while avoiding a
                // synthetic empty line after a trailing newline.
                if haystack.last() != Some(&b'\n') {
                    let line_start = memrchr(b'\n', haystack)
                        .map(|offset| offset + 1)
                        .unwrap_or(0);
                    if line_start >= at {
                        let skipped_lines = self.options.skipped_lines(&haystack[at..line_start]);
                        if matches.len() == MAX_COLLECTED_BLOCK_MATCHES {
                            return Ok(BlockMatchCollection {
                                matches,
                                cancelled: false,
                                overflowed: true,
                            });
                        }
                        matches.push(BlockMatchLine {
                            line_start,
                            line_full_end: haystack.len(),
                            line_number: next_line_number.saturating_add(skipped_lines),
                        });
                    }
                }
                break;
            }

            let between = &haystack[at..found.start];
            let skipped_lines = self.options.skipped_lines(between);
            let line_number = next_line_number.saturating_add(skipped_lines);
            let line_start = memrchr(b'\n', between)
                .map(|offset| at + offset + 1)
                .unwrap_or(at);
            let line_full_end = memchr(b'\n', &haystack[found.start..])
                .map(|offset| found.start + offset + 1)
                .unwrap_or(haystack.len());

            if matches.len() == MAX_COLLECTED_BLOCK_MATCHES {
                return Ok(BlockMatchCollection {
                    matches,
                    cancelled: false,
                    overflowed: true,
                });
            }
            matches.push(BlockMatchLine {
                line_start,
                line_full_end,
                line_number,
            });
            at = line_full_end;
            next_line_number = line_number.saturating_add(1);

            match self.options.mode {
                ScanMode::FilesWithMatches => break,
                ScanMode::Count => {
                    selected_matches = selected_matches.saturating_add(1);
                    if maximum.is_some_and(|maximum| selected_matches >= maximum) {
                        break;
                    }
                }
                ScanMode::Standard => {
                    if maximum.is_none_or(|maximum| selected_matches < maximum) {
                        selected_matches = selected_matches.saturating_add(1);
                        if maximum.is_some_and(|maximum| selected_matches >= maximum) {
                            let end =
                                context_end(haystack, line_full_end, self.options.after_context);
                            if end <= at {
                                break;
                            }
                            context_end_after_limit = Some(end);
                        }
                    }
                }
            }
        }
        Ok(BlockMatchCollection {
            matches,
            cancelled: false,
            overflowed: false,
        })
    }

    fn output_groups(&self, haystack: &[u8], matches: &[BlockMatchLine]) -> Vec<OutputGroup> {
        let selected = self.primary_match_len(matches.len());
        let mut groups: Vec<OutputGroup> = Vec::with_capacity(selected);
        for matched in matches.iter().take(selected) {
            let start = context_start(haystack, matched.line_start, self.options.before_context);
            let preceding = self
                .options
                .skipped_lines(&haystack[start..matched.line_start]);
            let start_line_number = matched.line_number.saturating_sub(preceding);
            let end = context_end(haystack, matched.line_full_end, self.options.after_context);
            if let Some(last) = groups.last_mut()
                && start <= last.end
            {
                last.end = last.end.max(end);
            } else {
                groups.push(OutputGroup {
                    start,
                    end,
                    start_line_number,
                });
            }
        }
        groups
    }

    fn emit_block_groups<S>(
        &self,
        haystack: &[u8],
        matches: &[BlockMatchLine],
        groups: &[OutputGroup],
        sink: &mut S,
        cancelled: Option<&AtomicBool>,
        result: &mut ScanResult,
    ) -> io::Result<()>
    where
        S: LineSink,
    {
        let mut match_index = 0;
        for (group_index, group) in groups.iter().enumerate() {
            if is_cancelled(cancelled) {
                result.cancelled = true;
                return Ok(());
            }
            while match_index < matches.len() && matches[match_index].line_start < group.start {
                match_index += 1;
            }
            if group_index != 0 && sink.context_break()? == ScanControl::Stop {
                result.stopped = true;
                return Ok(());
            }

            let mut offset = group.start;
            let mut line_number = group.start_line_number;
            while offset < group.end {
                if is_cancelled(cancelled) {
                    result.cancelled = true;
                    return Ok(());
                }
                let line_full_end = memchr(b'\n', &haystack[offset..group.end])
                    .map(|relative| offset + relative + 1)
                    .unwrap_or(group.end);
                let line = ScanLine {
                    bytes: logical_line_bytes(&haystack[offset..line_full_end]),
                    line_number,
                };
                let is_match =
                    match_index < matches.len() && matches[match_index].line_start == offset;
                let control = if is_match {
                    result.match_count = result.match_count.saturating_add(1);
                    sink.matched(line)?
                } else {
                    sink.context(line)?
                };
                if control == ScanControl::Stop {
                    result.stopped = true;
                    return Ok(());
                }
                if is_match {
                    match_index += 1;
                }
                offset = line_full_end;
                line_number = line_number.saturating_add(1);
            }
        }
        Ok(())
    }

    fn scan_utf8_stream<R, M, S>(
        &mut self,
        reader: R,
        matcher: &M,
        sink: &mut S,
        cancelled: Option<&AtomicBool>,
        mut result: ScanResult,
    ) -> io::Result<ScanResult>
    where
        R: BufRead,
        M: LineMatcher,
        S: LineSink,
    {
        let mut reader = reader;
        let mut state = StreamState {
            emit_context_breaks: self.options.before_context > 0 || self.options.after_context > 0,
            ..StreamState::default()
        };
        self.line_buffer.clear();
        let (has_first, mut line_terminator) =
            match read_utf8_logical_line(&mut reader, &mut self.line_buffer) {
                Ok(line) => line,
                Err(_error) if is_cancelled(cancelled) => {
                    result.cancelled = true;
                    return Ok(result);
                }
                Err(error) => return Err(error),
            };
        if !has_first {
            return Ok(result);
        }

        let mut line_number = 1_u64;
        let mut defer_probe = 0;
        loop {
            if self.options.binary_detection == BinaryDetection::Quit
                && memchr(b'\0', &self.line_buffer).is_some()
            {
                result.binary = true;
                return Ok(result);
            }
            let (matcher_line_start, matcher_line_length) = prepare_matcher_line(
                &mut self.matcher_buffer,
                &self.line_buffer,
                line_number == 1,
                line_terminator,
            );
            match process_stream_line(
                self.options,
                &mut state,
                matcher,
                sink,
                &self.matcher_buffer,
                &self.line_buffer,
                matcher_line_start,
                matcher_line_length,
                line_number,
                cancelled,
                &mut result,
            )? {
                StreamFlow::Continue => {}
                StreamFlow::Stopped => return Ok(result),
            }
            if defer_probe > 0 {
                defer_probe -= 1;
            } else if matcher.line_local_literal() && state.after_remaining == 0 {
                let skip = match literal_skip(&mut reader, matcher, self.options) {
                    Ok(n) => n,
                    Err(_) if is_cancelled(cancelled) => {
                        result.cancelled = true;
                        return Ok(result);
                    }
                    Err(e) => return Err(e),
                };
                line_number = line_number.saturating_add(skip);
                // Avoid re-probing every line of the same context or dense
                // cluster of hits. Deferral only disables the optimization.
                defer_probe = self
                    .options
                    .before_context
                    .max(if skip == 0 { 8 } else { 0 });
            }
            self.next_line_buffer.clear();
            let (has_next, next_line_terminator) =
                match read_utf8_logical_line(&mut reader, &mut self.next_line_buffer) {
                    Ok(line) => line,
                    Err(_error) if is_cancelled(cancelled) => {
                        result.cancelled = true;
                        return Ok(result);
                    }
                    Err(error) => return Err(error),
                };
            if !has_next {
                return Ok(result);
            }
            std::mem::swap(&mut self.line_buffer, &mut self.next_line_buffer);
            line_terminator = next_line_terminator;
            line_number = line_number.saturating_add(1);
        }
    }

    fn scan_utf16_stream<R, M, S>(
        &mut self,
        reader: R,
        endian: Utf16Endian,
        matcher: &M,
        sink: &mut S,
        cancelled: Option<&AtomicBool>,
        mut result: ScanResult,
    ) -> io::Result<ScanResult>
    where
        R: Read,
        M: LineMatcher,
        S: LineSink,
    {
        let mut reader = Utf16LineReader::new(reader, endian);
        let mut state = StreamState {
            emit_context_breaks: self.options.before_context > 0 || self.options.after_context > 0,
            ..StreamState::default()
        };
        self.line_buffer.clear();
        let (has_first, mut line_terminator) = match reader.read_line(&mut self.line_buffer) {
            Ok(line) => line,
            Err(_error) if is_cancelled(cancelled) => {
                result.cancelled = true;
                return Ok(result);
            }
            Err(error) => return Err(error),
        };
        if !has_first {
            return Ok(result);
        }

        let mut line_number = 1_u64;
        loop {
            if self.options.binary_detection == BinaryDetection::Quit
                && memchr(b'\0', &self.line_buffer).is_some()
            {
                result.binary = true;
                return Ok(result);
            }
            let (matcher_line_start, matcher_line_length) = prepare_matcher_line(
                &mut self.matcher_buffer,
                &self.line_buffer,
                line_number == 1,
                line_terminator,
            );
            match process_stream_line(
                self.options,
                &mut state,
                matcher,
                sink,
                &self.matcher_buffer,
                &self.line_buffer,
                matcher_line_start,
                matcher_line_length,
                line_number,
                cancelled,
                &mut result,
            )? {
                StreamFlow::Continue => {}
                StreamFlow::Stopped => return Ok(result),
            }
            self.next_line_buffer.clear();
            let (has_next, next_line_terminator) =
                match reader.read_line(&mut self.next_line_buffer) {
                    Ok(line) => line,
                    Err(_error) if is_cancelled(cancelled) => {
                        result.cancelled = true;
                        return Ok(result);
                    }
                    Err(error) => return Err(error),
                };
            if !has_next {
                return Ok(result);
            }
            std::mem::swap(&mut self.line_buffer, &mut self.next_line_buffer);
            line_terminator = next_line_terminator;
            line_number = line_number.saturating_add(1);
        }
    }

    fn primary_match_len(&self, available: usize) -> usize {
        self.options
            .max_matches
            .map(|maximum| {
                usize::try_from(maximum)
                    .unwrap_or(usize::MAX)
                    .min(available)
            })
            .unwrap_or(available)
    }
}

/// Wraps any reader and turns a shared cancellation request into a terminal I/O error.
pub(crate) struct CancelReader<'a, R> {
    inner: R,
    cancelled: Option<&'a AtomicBool>,
}

impl<'a, R> CancelReader<'a, R> {
    #[must_use]
    pub(crate) fn new(inner: R, cancelled: Option<&'a AtomicBool>) -> Self {
        Self { inner, cancelled }
    }
}

impl<R: Read> Read for CancelReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if is_cancelled(self.cancelled) {
            return Err(cancellation_error());
        }
        self.inner.read(buffer)
    }
}

impl<R: Seek> Seek for CancelReader<'_, R> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        if is_cancelled(self.cancelled) {
            return Err(cancellation_error());
        }
        self.inner.seek(position)
    }
}

fn stream_contains_nul<R: Read>(
    reader: &mut R,
    buffer: &mut [u8],
    cancelled: Option<&AtomicBool>,
) -> io::Result<bool> {
    loop {
        if is_cancelled(cancelled) {
            return Err(cancellation_error());
        }
        let read = reader.read(buffer)?;
        if read == 0 {
            return Ok(false);
        }
        if memchr(b'\0', &buffer[..read]).is_some() {
            return Ok(true);
        }
    }
}

fn cancellation_error() -> io::Error {
    // `BufRead` transparently retries `Interrupted`; cancellation is terminal.
    io::Error::other("FastFs rg search cancelled")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InputEncoding {
    Utf8,
    Utf16Le,
    Utf16Be,
}

fn detect_encoding(bytes: &[u8]) -> (InputEncoding, usize) {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        (InputEncoding::Utf16Le, 2)
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        (InputEncoding::Utf16Be, 2)
    } else if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        (InputEncoding::Utf8, 3)
    } else {
        (InputEncoding::Utf8, 0)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WholeFileRead {
    Compressed(crate::compression::Compression, usize),
    Complete(usize),
    Binary,
    Cancelled,
    TooLarge(usize),
}

/// Return output at frame boundaries before looking at the following frame.
/// This lets a stopped sink avoid decoding (or reporting errors in) the tail.
pub(crate) struct ZstdReader<R: Read> {
    decoder: Option<zstd::stream::read::Decoder<'static, BufReader<R>>>,
}

impl<R: Read> ZstdReader<R> {
    pub(crate) fn new(reader: R) -> io::Result<Self> {
        Ok(Self {
            decoder: Some(zstd::stream::read::Decoder::new(reader)?.single_frame()),
        })
    }
}

impl<R: Read> Read for ZstdReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        while let Some(decoder) = self.decoder.as_mut() {
            let read = decoder.read(buffer)?;
            if read != 0 {
                return Ok(read);
            }
            let mut input = self.decoder.take().unwrap().finish();
            if input.fill_buf()?.is_empty() {
                return Ok(0);
            }
            self.decoder = Some(zstd::stream::read::Decoder::with_buffer(input)?.single_frame());
        }
        Ok(0)
    }
}

#[derive(Clone, Copy, Debug)]
struct BlockMatchLine {
    line_start: usize,
    line_full_end: usize,
    line_number: u64,
}

struct BlockMatchCollection {
    matches: Vec<BlockMatchLine>,
    cancelled: bool,
    overflowed: bool,
}

#[derive(Clone, Copy, Debug)]
struct OutputGroup {
    start: usize,
    end: usize,
    start_line_number: u64,
}

#[derive(Default)]
struct StreamState {
    emit_context_breaks: bool,
    before: VecDeque<StoredLine>,
    last_emitted_line: Option<u64>,
    after_remaining: usize,
    selected_matches: u64,
}

struct StoredLine {
    bytes: Vec<u8>,
    line_number: u64,
}

enum StreamFlow {
    Continue,
    Stopped,
}

#[allow(clippy::too_many_arguments)]
fn process_stream_line<M, S>(
    options: ScannerOptions,
    state: &mut StreamState,
    matcher: &M,
    sink: &mut S,
    matcher_line: &[u8],
    output_line: &[u8],
    matcher_line_start: usize,
    matcher_line_length: usize,
    line_number: u64,
    cancelled: Option<&AtomicBool>,
    result: &mut ScanResult,
) -> io::Result<StreamFlow>
where
    M: LineMatcher,
    S: LineSink,
{
    if is_cancelled(cancelled) {
        result.cancelled = true;
        return Ok(StreamFlow::Stopped);
    }

    match options.mode {
        ScanMode::Count => {
            if reached_limit(state.selected_matches, options.max_matches) {
                return Ok(StreamFlow::Stopped);
            }
            if matcher_matches_line(
                matcher,
                matcher_line,
                matcher_line_start,
                matcher_line_length,
            ) {
                state.selected_matches = state.selected_matches.saturating_add(1);
                result.candidate_count = result.candidate_count.saturating_add(1);
                result.match_count = result.match_count.saturating_add(1);
                if reached_limit(state.selected_matches, options.max_matches) {
                    return Ok(StreamFlow::Stopped);
                }
            }
            return Ok(StreamFlow::Continue);
        }
        ScanMode::FilesWithMatches => {
            if !matcher_matches_line(
                matcher,
                matcher_line,
                matcher_line_start,
                matcher_line_length,
            ) {
                return Ok(StreamFlow::Continue);
            }
            result.candidate_count = result.candidate_count.saturating_add(1);
            result.match_count = 1;
            if sink.matched(ScanLine {
                bytes: output_line,
                line_number,
            })? == ScanControl::Stop
            {
                result.stopped = true;
            }
            return Ok(StreamFlow::Stopped);
        }
        ScanMode::Standard => {}
    }

    let limit_reached = reached_limit(state.selected_matches, options.max_matches);
    if limit_reached && state.after_remaining == 0 {
        return Ok(StreamFlow::Stopped);
    }
    let matched = matcher_matches_line(
        matcher,
        matcher_line,
        matcher_line_start,
        matcher_line_length,
    );
    if matched {
        result.candidate_count = result.candidate_count.saturating_add(1);
        if !limit_reached {
            if !emit_before_context(state, sink, cancelled, result)? {
                return Ok(StreamFlow::Stopped);
            }
            if !emit_stream_line(
                state,
                sink,
                output_line,
                line_number,
                true,
                cancelled,
                result,
            )? {
                return Ok(StreamFlow::Stopped);
            }
            result.match_count = result.match_count.saturating_add(1);
            state.selected_matches = state.selected_matches.saturating_add(1);
            state.after_remaining = state.after_remaining.max(options.after_context);
        } else {
            // Matches inside the final requested after-context range retain
            // their match separator, but do not extend that range or consume
            // another --max-count slot.
            if !emit_stream_line(
                state,
                sink,
                output_line,
                line_number,
                true,
                cancelled,
                result,
            )? {
                return Ok(StreamFlow::Stopped);
            }
            result.match_count = result.match_count.saturating_add(1);
            state.after_remaining = state.after_remaining.saturating_sub(1);
        }
    } else if state.after_remaining > 0 {
        if !emit_stream_line(
            state,
            sink,
            output_line,
            line_number,
            false,
            cancelled,
            result,
        )? {
            return Ok(StreamFlow::Stopped);
        }
        state.after_remaining = state.after_remaining.saturating_sub(1);
    }

    if options.before_context > 0 {
        state.before.push_back(StoredLine {
            bytes: output_line.to_vec(),
            line_number,
        });
        if state.before.len() > options.before_context {
            state.before.pop_front();
        }
    }
    if reached_limit(state.selected_matches, options.max_matches) && state.after_remaining == 0 {
        Ok(StreamFlow::Stopped)
    } else {
        Ok(StreamFlow::Continue)
    }
}

fn emit_before_context<S>(
    state: &mut StreamState,
    sink: &mut S,
    cancelled: Option<&AtomicBool>,
    result: &mut ScanResult,
) -> io::Result<bool>
where
    S: LineSink,
{
    let already_emitted = state.last_emitted_line;
    let pending = state
        .before
        .iter()
        .filter(|stored| Some(stored.line_number) > already_emitted)
        .map(|stored| (stored.line_number, stored.bytes.clone()))
        .collect::<Vec<_>>();
    for (line_number, bytes) in pending {
        if !emit_stream_line(state, sink, &bytes, line_number, false, cancelled, result)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn emit_stream_line<S>(
    state: &mut StreamState,
    sink: &mut S,
    bytes: &[u8],
    line_number: u64,
    matched: bool,
    cancelled: Option<&AtomicBool>,
    result: &mut ScanResult,
) -> io::Result<bool>
where
    S: LineSink,
{
    if is_cancelled(cancelled) {
        result.cancelled = true;
        return Ok(false);
    }
    if state.emit_context_breaks
        && state
            .last_emitted_line
            .is_some_and(|last| line_number > last.saturating_add(1))
        && sink.context_break()? == ScanControl::Stop
    {
        result.stopped = true;
        return Ok(false);
    }
    let line = ScanLine { bytes, line_number };
    let control = if matched {
        sink.matched(line)?
    } else {
        sink.context(line)?
    };
    if control == ScanControl::Stop {
        result.stopped = true;
        return Ok(false);
    }
    state.last_emitted_line = Some(line_number);
    Ok(true)
}

fn reached_limit(current: u64, maximum: Option<u64>) -> bool {
    maximum.is_some_and(|maximum| current >= maximum)
}

// The literal cannot span LF. Leave incomplete lines, the first potential
// hit or NUL, and all requested before-context for the normal line reader.
fn literal_skip(
    reader: &mut impl BufRead,
    matcher: &impl LineMatcher,
    options: ScannerOptions,
) -> io::Result<u64> {
    let buf = loop {
        match reader.fill_buf() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => break other?,
        }
    };
    if buf.len() < 256 {
        return Ok(0);
    }
    let stop = matcher.find_at(buf, 0).map_or(buf.len(), |m| m.start);
    let skip_before = |end: usize| {
        memrchr(b'\n', &buf[..end]).map_or(0, |last| {
            context_start(buf, last + 1, options.before_context)
        })
    };
    let mut skip = skip_before(stop);
    let lines = if !options.line_number {
        if options.binary_detection == BinaryDetection::Quit
            && let Some(nul) = memchr(0, &buf[..skip])
        {
            skip = skip_before(nul);
        }
        // A gap, regardless of its length, separates context groups.
        u64::from(skip != 0)
    } else if options.binary_detection == BinaryDetection::Text {
        newlines::count(&buf[..skip])
    } else if let Some(n) = newlines::count_text(&buf[..skip]) {
        n
    } else {
        // Leave the binary line to the normal reader, preserving its context.
        skip = skip_before(memchr(0, &buf[..skip]).unwrap());
        newlines::count(&buf[..skip])
    };
    reader.consume(skip);
    Ok(lines)
}

fn read_utf8_logical_line<R: BufRead>(
    reader: &mut R,
    line: &mut Vec<u8>,
) -> io::Result<(bool, LineTerminator)> {
    line.clear();
    if reader.read_until(b'\n', line)? == 0 {
        return Ok((false, LineTerminator::None));
    }
    let mut terminator = LineTerminator::None;
    if line.last() == Some(&b'\n') {
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
            terminator = LineTerminator::CrLf;
        } else {
            terminator = LineTerminator::Lf;
        }
    }
    Ok((true, terminator))
}

fn prepare_matcher_line(
    buffer: &mut Vec<u8>,
    line: &[u8],
    is_first: bool,
    terminator: LineTerminator,
) -> (usize, usize) {
    buffer.clear();
    buffer.reserve(line.len().saturating_add(2));
    if !is_first {
        buffer.push(b'\n');
    }
    let line_start = buffer.len();
    buffer.extend_from_slice(line);
    let matcher_line_length = line.len() + usize::from(matches!(terminator, LineTerminator::CrLf));
    match terminator {
        LineTerminator::None => {}
        LineTerminator::Lf => buffer.push(b'\n'),
        LineTerminator::CrLf => buffer.extend_from_slice(b"\r\n"),
    }
    (line_start, matcher_line_length)
}

fn matcher_matches_line<M: LineMatcher>(
    matcher: &M,
    contextual: &[u8],
    line_start: usize,
    line_length: usize,
) -> bool {
    if !matcher.supports_block_search() {
        return matcher.is_match(contextual);
    }

    let line_end = line_start.saturating_add(line_length);
    let mut at = 0;
    while at <= contextual.len() {
        let Some(found) = matcher.find_at(contextual, at) else {
            return false;
        };
        if found.start < at || found.end < found.start || found.end > contextual.len() {
            return false;
        }
        let belongs_to_line = if found.start == found.end {
            found.start >= line_start && found.start <= line_end
        } else {
            found.start < line_end && found.end > line_start
        };
        if belongs_to_line {
            return true;
        }
        if found.start == contextual.len() {
            return false;
        }
        at = found.end.max(found.start.saturating_add(1));
    }
    false
}

fn logical_line_bytes(mut bytes: &[u8]) -> &[u8] {
    if bytes.last() == Some(&b'\n') {
        bytes = &bytes[..bytes.len() - 1];
        if bytes.last() == Some(&b'\r') {
            bytes = &bytes[..bytes.len() - 1];
        }
    }
    bytes
}

fn context_start(haystack: &[u8], line_start: usize, before: usize) -> usize {
    let mut start = line_start;
    for _ in 0..before {
        if start == 0 {
            break;
        }
        let previous_end = start - 1;
        start = memrchr(b'\n', &haystack[..previous_end])
            .map(|offset| offset + 1)
            .unwrap_or(0);
    }
    start
}

fn context_end(haystack: &[u8], line_full_end: usize, after: usize) -> usize {
    let mut end = line_full_end;
    for _ in 0..after {
        if end >= haystack.len() {
            break;
        }
        end = memchr(b'\n', &haystack[end..])
            .map(|offset| end + offset + 1)
            .unwrap_or(haystack.len());
    }
    end
}

fn is_cancelled(cancelled: Option<&AtomicBool>) -> bool {
    cancelled.is_some_and(|flag| flag.load(Ordering::Relaxed))
}

#[derive(Clone, Copy)]
enum Utf16Endian {
    Little,
    Big,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LineTerminator {
    None,
    Lf,
    CrLf,
}

struct Utf16LineReader<R> {
    reader: R,
    endian: Utf16Endian,
    read_buffer: Vec<u8>,
    position: usize,
    length: usize,
    decoder: Utf16Decoder,
    pending_cr: bool,
}

impl<R: Read> Utf16LineReader<R> {
    fn new(reader: R, endian: Utf16Endian) -> Self {
        Self {
            reader,
            endian,
            read_buffer: vec![0; READ_BUFFER_SIZE],
            position: 0,
            length: 0,
            decoder: Utf16Decoder::default(),
            pending_cr: false,
        }
    }

    /// Reads one logical UTF-16 line, converting it to UTF-8 lossily.
    fn read_line(&mut self, output: &mut Vec<u8>) -> io::Result<(bool, LineTerminator)> {
        let mut saw_input = false;
        loop {
            let Some(first) = self.read_byte()? else {
                if !saw_input {
                    return Ok((false, LineTerminator::None));
                }
                self.flush_pending(output);
                return Ok((true, LineTerminator::None));
            };
            saw_input = true;
            let Some(second) = self.read_byte()? else {
                self.flush_pending(output);
                append_replacement(output);
                return Ok((true, LineTerminator::None));
            };
            let unit = match self.endian {
                Utf16Endian::Little => u16::from_le_bytes([first, second]),
                Utf16Endian::Big => u16::from_be_bytes([first, second]),
            };
            if unit == 0x000A {
                let terminator = if self.pending_cr {
                    LineTerminator::CrLf
                } else {
                    LineTerminator::Lf
                };
                self.pending_cr = false;
                self.decoder.finish(output);
                return Ok((true, terminator));
            }
            if self.pending_cr {
                self.decoder.push(0x000D, output);
                self.pending_cr = false;
            }
            if unit == 0x000D {
                self.pending_cr = true;
            } else {
                self.decoder.push(unit, output);
            }
        }
    }

    fn read_byte(&mut self) -> io::Result<Option<u8>> {
        if self.position == self.length {
            self.length = self.reader.read(&mut self.read_buffer)?;
            self.position = 0;
            if self.length == 0 {
                return Ok(None);
            }
        }
        let byte = self.read_buffer[self.position];
        self.position += 1;
        Ok(Some(byte))
    }

    fn flush_pending(&mut self, output: &mut Vec<u8>) {
        if self.pending_cr {
            self.decoder.push(0x000D, output);
            self.pending_cr = false;
        }
        self.decoder.finish(output);
    }
}

#[derive(Default)]
struct Utf16Decoder {
    pending_high_surrogate: Option<u16>,
}

impl Utf16Decoder {
    fn push(&mut self, unit: u16, output: &mut Vec<u8>) {
        if let Some(high) = self.pending_high_surrogate.take() {
            if (0xDC00..=0xDFFF).contains(&unit) {
                let scalar = 0x1_0000 + (((high as u32 - 0xD800) << 10) | (unit as u32 - 0xDC00));
                append_char(
                    char::from_u32(scalar).expect("valid UTF-16 surrogate pair"),
                    output,
                );
                return;
            }
            append_replacement(output);
        }
        if (0xD800..=0xDBFF).contains(&unit) {
            self.pending_high_surrogate = Some(unit);
        } else if (0xDC00..=0xDFFF).contains(&unit) {
            append_replacement(output);
        } else {
            append_char(
                char::from_u32(unit as u32).expect("non-surrogate UTF-16 unit"),
                output,
            );
        }
    }

    fn finish(&mut self, output: &mut Vec<u8>) {
        if self.pending_high_surrogate.take().is_some() {
            append_replacement(output);
        }
    }
}

fn append_replacement(output: &mut Vec<u8>) {
    output.extend_from_slice("�".as_bytes());
}

fn append_char(character: char, output: &mut Vec<u8>) {
    let mut encoded = [0_u8; 4];
    output.extend_from_slice(character.encode_utf8(&mut encoded).as_bytes());
}

#[cfg(test)]
mod tests {
    use super::{
        BinaryDetection, CancelReader, LineMatcher, LineSink, NativeScanner, ScanControl, ScanLine,
        ScanMode, ScannerOptions,
    };
    use crate::native_matcher::{MatchRange, MatcherOptions, NativeMatcher};
    use std::cell::Cell;
    use std::io::{self, BufRead, BufReader, Cursor, Read, Seek, SeekFrom};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[test]
    fn filename_prefilter_accepts_case_folds_and_late_binary() {
        for (pattern, has_anchor, hit) in [
            ("qfoo|qsink", true, "QſinK"),
            // The only common letter has a non-ASCII fold: it isn't a
            // necessary *ASCII byte* in a UTF-8 match.
            ("sky|so", false, "ſo"),
            ("ka|kb", false, "Kb"),
            ("foo|bar", false, "FOO"),
        ] {
            let matcher = NativeMatcher::build(
                pattern,
                MatcherOptions {
                    ignore_case: true,
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(matcher.required_ascii_case_pair().is_some(), has_anchor);
            for binary in [BinaryDetection::Quit, BinaryDetection::Text] {
                let mut scanner = NativeScanner::new(ScannerOptions {
                    mode: ScanMode::FilesWithMatches,
                    binary_detection: binary,
                    ..Default::default()
                });
                for (text, nul) in [(hit, false), (hit, true), ("miss", false), ("miss", true)] {
                    let mut bytes = vec![b'!'; super::READ_BUFFER_SIZE - 1];
                    bytes.extend_from_slice(text.as_bytes());
                    bytes.resize(super::READ_BUFFER_SIZE + 512 * 1024 + 20, b'!');
                    if nul {
                        bytes.push(0)
                    }
                    let result = scanner
                        .literal_file_match(
                            &mut Cursor::new(bytes),
                            &matcher,
                            matcher.literal_overlap().unwrap(),
                            None,
                        )
                        .unwrap()
                        .unwrap();
                    let suppressed = nul && binary == BinaryDetection::Quit;
                    assert_eq!(result.binary, suppressed);
                    assert_eq!(result.match_count, u64::from(text == hit && !suppressed));
                }
            }
        }
    }

    #[test]
    fn filename_literal_search_preserves_boundaries_binary_policy_and_unicode_folding() {
        let matcher = NativeMatcher::build(
            "wxsqlite|line-hq02-viewer|wxsqlite3|sqlite3mc|kelvin",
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
        for boundary in [
            super::READ_BUFFER_SIZE,
            super::READ_BUFFER_SIZE + 512 * 1024,
        ] {
            for hit in ["WXSQLITE", "ſQLite3mc", "Kelvin", "missing"] {
                for split in 1..hit.len() {
                    let mut input = vec![b'!'; boundary - split];
                    input.extend_from_slice(hit.as_bytes());
                    input.extend_from_slice(" 日本語".as_bytes());
                    let result = scanner
                        .literal_file_match(&mut Cursor::new(&input), &matcher, overlap, None)
                        .unwrap()
                        .unwrap();
                    assert_eq!(
                        result.match_count,
                        u64::from(hit != "missing"),
                        "{boundary} {hit} {split}"
                    );
                }
            }
        }
        let mut late_binary = vec![b'x'; 2 * 1024 * 1024];
        late_binary[..9].copy_from_slice(b"sqlite3mc");
        late_binary.push(0);
        let result = scanner
            .literal_file_match(&mut Cursor::new(late_binary), &matcher, overlap, None)
            .unwrap()
            .unwrap();
        assert!(result.binary);
        assert_eq!(result.match_count, 0);
        for input in [&b"\xff\xfeS\0"[..], &b"\x1f\x8bxxxx"[..]] {
            let mut file = Cursor::new(input);
            assert!(
                scanner
                    .literal_file_match(&mut file, &matcher, overlap, None)
                    .unwrap()
                    .is_none()
            );
            assert_eq!(file.position(), 0);
        }
        for pattern in ["^wxsqlite", r"sqlite\d+", r"\Asqlite\z"] {
            assert!(
                NativeMatcher::build(pattern, MatcherOptions::default())
                    .unwrap()
                    .literal_overlap()
                    .is_none()
            );
        }
    }

    #[test]
    fn pipeline_records_preserve_search_modes_context_and_anchors() {
        let records: &[&[u8]] = &[
            b"before\r\n",
            b"needle first\n",
            b"middle\n",
            b"needle last\n",
            b"after\n",
        ];
        let input = records.concat();
        let options = [
            ScannerOptions::default(),
            ScannerOptions {
                before_context: 1,
                after_context: 1,
                ..ScannerOptions::default()
            },
            ScannerOptions {
                mode: ScanMode::Count,
                ..ScannerOptions::default()
            },
            ScannerOptions {
                mode: ScanMode::FilesWithMatches,
                ..ScannerOptions::default()
            },
            ScannerOptions {
                max_matches: Some(1),
                after_context: 2,
                ..ScannerOptions::default()
            },
        ];
        for options in options {
            for pattern in ["needle", r"\Abefore", r"^needle.*$", "missing"] {
                let matcher = NativeMatcher::build(pattern, MatcherOptions::default()).unwrap();
                let mut expected = RecordingSink::default();
                let expected_result = NativeScanner::new(options)
                    .scan_reader(Cursor::new(&input), &matcher, &mut expected, None)
                    .unwrap();
                let mut scanner = super::PipelineScanner::new(options);
                let mut actual = RecordingSink::default();
                for record in records {
                    scanner.push(record, &matcher, &mut actual, None).unwrap();
                }
                assert_eq!(actual.events, expected.events, "{pattern}");
                assert_eq!(scanner.result, expected_result, "{pattern}");
                assert!(scanner.state.before.len() <= options.before_context);
            }
        }
    }

    #[test]
    fn pipeline_multiline_empty_unicode_and_cancellation() {
        let matcher = NativeMatcher::build("needle|^$", MatcherOptions::default()).unwrap();
        let mut scanner = super::PipelineScanner::new(ScannerOptions::default());
        let mut sink = RecordingSink::default();
        scanner
            .push(
                "needle 日本語\r\n\nneedle final\n".as_bytes(),
                &matcher,
                &mut sink,
                None,
            )
            .unwrap();
        assert_eq!(
            sink.events,
            [
                Event::Match(1, "needle 日本語".into()),
                Event::Match(2, "".into()),
                Event::Match(3, "needle final".into())
            ]
        );
        let cancelled = AtomicBool::new(true);
        scanner
            .push(b"needle\n", &matcher, &mut sink, Some(&cancelled))
            .unwrap();
        assert!(scanner.result.cancelled);
        assert!(scanner.finished);
        assert_eq!(sink.events.len(), 3);
    }

    #[derive(Default)]
    struct RecordingSink {
        events: Vec<Event>,
    }

    fn compress(bytes: &[u8]) -> Vec<u8> {
        zstd::stream::encode_all(bytes, 1).unwrap()
    }

    #[test]
    fn literal_stream_skip_matches_line_reader_for_context_limits_and_binary() {
        let matcher = NativeMatcher::build(
            "needle|kelvin",
            MatcherOptions {
                ignore_case: true,
                ..Default::default()
            },
        )
        .unwrap();
        let mut input = "abc 日本語\r\n".repeat(300);
        input.push_str(&"x".repeat(1031));
        input.push_str("Kelvin\r\nab\nNEEDLE\n");
        input.push_str(&"no match\n".repeat(800));
        input.push_str("needle last");
        for tail in ["", "\r\nmore\n\0binary\nneedle"] {
            let data = format!("{input}{tail}");
            for options in [
                ScannerOptions::default(),
                ScannerOptions {
                    line_number: false,
                    before_context: 3,
                    after_context: 2,
                    ..Default::default()
                },
                ScannerOptions {
                    before_context: 3,
                    after_context: 2,
                    ..Default::default()
                },
                ScannerOptions {
                    before_context: 90,
                    after_context: 4,
                    max_matches: Some(1),
                    ..Default::default()
                },
                ScannerOptions {
                    mode: ScanMode::Count,
                    ..Default::default()
                },
                ScannerOptions {
                    mode: ScanMode::FilesWithMatches,
                    ..Default::default()
                },
            ] {
                let scan = |capacity| {
                    let reader = BufReader::with_capacity(capacity, data.as_bytes());
                    let mut sink = RecordingSink::default();
                    let result = NativeScanner::new(options)
                        .scan_utf8_stream(reader, &matcher, &mut sink, None, Default::default())
                        .unwrap();
                    if !options.line_number {
                        for event in &mut sink.events {
                            if let Event::Match(n, _) | Event::Context(n, _) = event {
                                *n = 0;
                            }
                        }
                    }
                    (result, sink.events)
                };
                // Always below the block probe threshold.
                let reference = scan(127);
                for capacity in [257, 511, 1033, 65536] {
                    assert_eq!(scan(capacity), reference, "capacity={capacity}");
                }
            }
        }
    }

    #[test]
    fn zstd_matches_plain_text_options_and_encodings() {
        let matcher = NativeMatcher::build("needle", MatcherOptions::default()).unwrap();
        let mut utf16 = vec![0xff, 0xfe];
        for unit in "before\r\nneedle 日本語\r\nafter\nneedle".encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        let inputs: &[&[u8]] = &[
            b"before\r\nneedle\r\nafter\nneedle",
            b"\xef\xbb\xbfneedle\ninvalid \xff needle\n",
            &utf16,
            b"",
        ];
        let options = [
            ScannerOptions::default(),
            ScannerOptions {
                before_context: 1,
                after_context: 1,
                ..ScannerOptions::default()
            },
            ScannerOptions {
                mode: ScanMode::Count,
                ..ScannerOptions::default()
            },
            ScannerOptions {
                mode: ScanMode::FilesWithMatches,
                ..ScannerOptions::default()
            },
            ScannerOptions {
                max_matches: Some(1),
                after_context: 1,
                ..ScannerOptions::default()
            },
        ];
        for input in inputs {
            for options in options {
                let mut plain = RecordingSink::default();
                let mut zipped = RecordingSink::default();
                let expected = NativeScanner::new(options)
                    .scan_reader(Cursor::new(input), &matcher, &mut plain, None)
                    .unwrap();
                let actual = NativeScanner::new(options)
                    .scan_reader(Cursor::new(compress(input)), &matcher, &mut zipped, None)
                    .unwrap();
                assert_eq!(zipped.events, plain.events);
                assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn zstd_concatenated_and_skippable_frames() {
        let mut input = 0x184D_2A5Fu32.to_le_bytes().to_vec();
        input.extend_from_slice(&3u32.to_le_bytes());
        input.extend_from_slice(b"tag");
        input.extend(compress(b"needle one\n"));
        input.extend(compress(b"needle two\n"));
        let matcher = CountingNeedle::new("needle");
        let mut sink = RecordingSink::default();
        NativeScanner::new(ScannerOptions::default())
            .scan_reader(Cursor::new(input), &matcher, &mut sink, None)
            .unwrap();
        assert_eq!(
            sink.events,
            [
                Event::Match(1, "needle one".into()),
                Event::Match(2, "needle two".into())
            ]
        );
    }

    #[test]
    fn zstd_short_reads_and_decompressed_buffer_boundaries() {
        struct ShortReader(Cursor<Vec<u8>>);
        impl Read for ShortReader {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                let limit = buffer.len().min(1);
                self.0.read(&mut buffer[..limit])
            }
        }
        impl Seek for ShortReader {
            fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
                self.0.seek(position)
            }
        }
        let mut input = vec![b'a'; 65_533];
        input.extend_from_slice("needle 日本語\r\nneedle final".as_bytes());
        let compressed = compress(&input);
        let matcher = NativeMatcher::build("needle", MatcherOptions::default()).unwrap();
        let mut expected = RecordingSink::default();
        NativeScanner::default()
            .scan_reader(Cursor::new(&input), &matcher, &mut expected, None)
            .unwrap();
        let mut actual = RecordingSink::default();
        NativeScanner::default()
            .scan_reader(
                ShortReader(Cursor::new(compressed.clone())),
                &matcher,
                &mut actual,
                None,
            )
            .unwrap();
        assert_eq!(actual.events, expected.events);
        let predicate = LinePredicate(|line: &[u8]| line.windows(6).any(|part| part == b"needle"));
        let mut actual = RecordingSink::default();
        NativeScanner::default()
            .scan_reader(
                ShortReader(Cursor::new(compressed)),
                &predicate,
                &mut actual,
                None,
            )
            .unwrap();
        assert_eq!(actual.events, expected.events);
    }

    #[test]
    fn zstd_regex_anchors_preserve_file_and_line_boundaries() {
        let input = b"needle first\r\nneedle middle\nneedle last";
        for pattern in [
            r"\Aneedle",
            r"last\z",
            r"^needle.*$",
            r"needle\r$",
            r"first|last",
        ] {
            let matcher = NativeMatcher::build(pattern, MatcherOptions::default()).unwrap();
            let mut expected = RecordingSink::default();
            NativeScanner::default()
                .scan_reader(Cursor::new(input), &matcher, &mut expected, None)
                .unwrap();
            let mut actual = RecordingSink::default();
            NativeScanner::default()
                .scan_reader(Cursor::new(compress(input)), &matcher, &mut actual, None)
                .unwrap();
            assert_eq!(actual.events, expected.events, "{pattern}");
        }
    }

    #[test]
    fn zstd_binary_and_text_modes_use_decompressed_bytes() {
        let input = compress(b"needle\0data\n");
        let matcher = CountingNeedle::new("needle");
        let mut sink = RecordingSink::default();
        let result = NativeScanner::new(ScannerOptions::default())
            .scan_reader(Cursor::new(&input), &matcher, &mut sink, None)
            .unwrap();
        assert!(result.binary);
        assert!(sink.events.is_empty());
        let result = NativeScanner::new(ScannerOptions {
            binary_detection: BinaryDetection::Text,
            ..ScannerOptions::default()
        })
        .scan_reader(Cursor::new(input), &matcher, &mut sink, None)
        .unwrap();
        assert_eq!(result.match_count, 1);
    }

    #[test]
    fn zstd_damage_is_an_error_and_scanner_can_be_reused() {
        let matcher = CountingNeedle::new("needle");
        let mut scanner = NativeScanner::new(ScannerOptions::default());
        let mut sink = RecordingSink::default();
        let good = compress(b"needle\n");
        for bad in [&good[..good.len() - 1], b"\x28\xb5\x2f\xfdgarbage"] {
            assert!(
                scanner
                    .scan_reader(Cursor::new(bad), &matcher, &mut sink, None)
                    .is_err()
            );
        }
        sink.events.clear();
        scanner
            .scan_reader(Cursor::new(b"needle plain\n"), &matcher, &mut sink, None)
            .unwrap();
        assert_eq!(sink.events, [Event::Match(1, "needle plain".into())]);
    }

    #[test]
    fn zstd_stream_matcher_and_sink_stop_without_decoding_tail() {
        let mut input = compress(b"needle\n");
        // A corrupt following frame must not be read after the sink stops.
        input.extend_from_slice(b"\x28\xb5\x2f\xfdgarbage");
        let matcher = LinePredicate(|line: &[u8]| line.starts_with(b"needle"));
        let mut sink = StopOnMatchSink::default();
        NativeScanner::new(ScannerOptions::default())
            .scan_reader(Cursor::new(input), &matcher, &mut sink, None)
            .unwrap();
        assert_eq!(sink.matched, 1);
    }

    #[test]
    fn zstd_cancellation_during_compressed_read_is_not_an_error() {
        struct CancellingReader<'a> {
            input: Cursor<Vec<u8>>,
            flag: &'a AtomicBool,
        }
        impl Read for CancellingReader<'_> {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                let limit = buffer.len().min(4);
                let read = self.input.read(&mut buffer[..limit])?;
                self.flag.store(true, Ordering::Relaxed);
                Ok(read)
            }
        }
        impl Seek for CancellingReader<'_> {
            fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
                self.input.seek(position)
            }
        }
        let flag = AtomicBool::new(false);
        let reader = CancellingReader {
            input: Cursor::new(compress(b"needle\n")),
            flag: &flag,
        };
        let mut sink = RecordingSink::default();
        let result = NativeScanner::new(ScannerOptions::default())
            .scan_reader(
                reader,
                &CountingNeedle::new("needle"),
                &mut sink,
                Some(&flag),
            )
            .unwrap();
        assert!(result.cancelled);
        assert!(sink.events.is_empty());
    }

    #[derive(Debug, Eq, PartialEq)]
    enum Event {
        Match(u64, String),
        Context(u64, String),
        Break,
    }

    impl LineSink for RecordingSink {
        fn matched(&mut self, line: ScanLine<'_>) -> io::Result<ScanControl> {
            self.events.push(Event::Match(
                line.line_number,
                line.text_lossy().into_owned(),
            ));
            Ok(ScanControl::Continue)
        }

        fn context(&mut self, line: ScanLine<'_>) -> io::Result<ScanControl> {
            self.events.push(Event::Context(
                line.line_number,
                line.text_lossy().into_owned(),
            ));
            Ok(ScanControl::Continue)
        }

        fn context_break(&mut self) -> io::Result<ScanControl> {
            self.events.push(Event::Break);
            Ok(ScanControl::Continue)
        }
    }

    #[derive(Default)]
    struct StopOnMatchSink {
        matched: usize,
    }

    impl LineSink for StopOnMatchSink {
        fn matched(&mut self, _line: ScanLine<'_>) -> io::Result<ScanControl> {
            self.matched += 1;
            Ok(ScanControl::Stop)
        }

        fn context(&mut self, _line: ScanLine<'_>) -> io::Result<ScanControl> {
            Ok(ScanControl::Continue)
        }

        fn context_break(&mut self) -> io::Result<ScanControl> {
            Ok(ScanControl::Continue)
        }
    }

    struct GeneratedLargeReader {
        position: usize,
        length: usize,
        bytes_read: Arc<AtomicUsize>,
        first_request: Arc<AtomicUsize>,
    }

    impl Read for GeneratedLargeReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.first_request
                .compare_exchange(0, buffer.len(), Ordering::Relaxed, Ordering::Relaxed)
                .ok();
            let read = buffer.len().min(self.length.saturating_sub(self.position));
            if read == 0 {
                return Ok(0);
            }
            const PREFIX: &[u8] = b"hit\nnext\n";
            for (offset, byte) in buffer[..read].iter_mut().enumerate() {
                let position = self.position + offset;
                *byte = PREFIX.get(position).copied().unwrap_or(b'x');
            }
            self.position += read;
            self.bytes_read.fetch_add(read, Ordering::Relaxed);
            Ok(read)
        }
    }

    impl Seek for GeneratedLargeReader {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            let next = match position {
                SeekFrom::Start(offset) => i128::from(offset),
                SeekFrom::Current(offset) => self.position as i128 + i128::from(offset),
                SeekFrom::End(offset) => self.length as i128 + i128::from(offset),
            };
            if next < 0 || next > self.length as i128 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "seek outside generated reader",
                ));
            }
            self.position = usize::try_from(next).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "seek position is too large")
            })?;
            Ok(self.position as u64)
        }
    }

    struct NeedleSet {
        needles: Vec<Vec<u8>>,
    }

    impl NeedleSet {
        fn new(values: &[&str]) -> Self {
            Self {
                needles: values
                    .iter()
                    .map(|value| value.as_bytes().to_vec())
                    .collect(),
            }
        }
    }

    impl LineMatcher for NeedleSet {
        fn is_match(&self, line: &[u8]) -> bool {
            self.needles
                .iter()
                .any(|needle| line.windows(needle.len()).any(|window| window == needle))
        }

        fn supports_block_search(&self) -> bool {
            true
        }

        fn find_at(&self, haystack: &[u8], at: usize) -> Option<MatchRange> {
            let mut best: Option<MatchRange> = None;
            for needle in &self.needles {
                if needle.is_empty() {
                    continue;
                }
                if let Some(offset) = haystack[at..]
                    .windows(needle.len())
                    .position(|window| window == needle)
                {
                    let start = at + offset;
                    let candidate = MatchRange {
                        start,
                        end: start + needle.len(),
                    };
                    if best.is_none_or(|current| candidate.start < current.start) {
                        best = Some(candidate);
                    }
                }
            }
            best
        }
    }

    struct LinePredicate<F>(F);

    impl<F> LineMatcher for LinePredicate<F>
    where
        F: Fn(&[u8]) -> bool,
    {
        fn supports_block_search(&self) -> bool {
            false
        }

        fn find_at(&self, _haystack: &[u8], _at: usize) -> Option<MatchRange> {
            None
        }

        fn is_match(&self, line: &[u8]) -> bool {
            self.0(line)
        }
    }

    struct CountingNeedle {
        needle: Vec<u8>,
        calls: Cell<usize>,
    }

    impl CountingNeedle {
        fn new(needle: &str) -> Self {
            Self {
                needle: needle.as_bytes().to_vec(),
                calls: Cell::new(0),
            }
        }
    }

    impl LineMatcher for CountingNeedle {
        fn supports_block_search(&self) -> bool {
            true
        }

        fn find_at(&self, haystack: &[u8], at: usize) -> Option<MatchRange> {
            self.calls.set(self.calls.get().saturating_add(1));
            haystack[at..]
                .windows(self.needle.len())
                .position(|window| window == self.needle)
                .map(|relative| MatchRange {
                    start: at + relative,
                    end: at + relative + self.needle.len(),
                })
        }

        fn is_match(&self, line: &[u8]) -> bool {
            line.windows(self.needle.len())
                .any(|window| window == self.needle)
        }
    }

    struct EofMatcher;

    impl LineMatcher for EofMatcher {
        fn supports_block_search(&self) -> bool {
            true
        }

        fn find_at(&self, haystack: &[u8], at: usize) -> Option<MatchRange> {
            (at <= haystack.len()).then_some(MatchRange {
                start: haystack.len(),
                end: haystack.len(),
            })
        }

        fn is_match(&self, _line: &[u8]) -> bool {
            false
        }
    }

    struct CancellingMatcher<'a> {
        flag: &'a AtomicBool,
        calls: Cell<usize>,
    }

    struct CancelDuringRead<'a> {
        cancelled: &'a AtomicBool,
        calls: &'a Cell<usize>,
    }

    impl Read for CancelDuringRead<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.calls.set(self.calls.get() + 1);
            let bytes = b"unterminated";
            let length = buffer.len().min(bytes.len());
            buffer[..length].copy_from_slice(&bytes[..length]);
            self.cancelled.store(true, Ordering::Relaxed);
            Ok(length)
        }
    }

    impl LineMatcher for CancellingMatcher<'_> {
        fn supports_block_search(&self) -> bool {
            true
        }

        fn find_at(&self, haystack: &[u8], at: usize) -> Option<MatchRange> {
            self.calls.set(self.calls.get().saturating_add(1));
            self.flag.store(true, Ordering::Relaxed);
            haystack[at..]
                .iter()
                .position(|byte| *byte == b'h')
                .map(|relative| MatchRange {
                    start: at + relative,
                    end: at + relative + 1,
                })
        }

        fn is_match(&self, _line: &[u8]) -> bool {
            false
        }
    }

    fn scan(
        options: ScannerOptions,
        input: &[u8],
        matcher: &impl LineMatcher,
    ) -> (super::ScanResult, RecordingSink) {
        let mut scanner = NativeScanner::new(options);
        let mut sink = RecordingSink::default();
        let result = scanner
            .scan_reader(Cursor::new(input), matcher, &mut sink, None)
            .expect("scan should succeed");
        (result, sink)
    }

    fn utf16le(text: &str) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn block_path_emits_context_and_separator() {
        let matcher = NeedleSet::new(&["two", "six"]);
        let (result, sink) = scan(
            ScannerOptions {
                before_context: 1,
                after_context: 1,
                ..ScannerOptions::default()
            },
            b"zero\none\ntwo\none\nfour\nfive\nsix\nseven\n",
            &matcher,
        );
        assert_eq!(result.match_count, 2);
        assert_eq!(
            sink.events,
            vec![
                Event::Context(2, "one".to_owned()),
                Event::Match(3, "two".to_owned()),
                Event::Context(4, "one".to_owned()),
                Event::Break,
                Event::Context(6, "five".to_owned()),
                Event::Match(7, "six".to_owned()),
                Event::Context(8, "seven".to_owned()),
            ],
        );
    }

    #[test]
    fn dense_context_matches_fall_back_to_bounded_streaming() {
        let input = b"hit\n".repeat(super::MAX_COLLECTED_BLOCK_MATCHES + 1);
        let matcher = NeedleSet::new(&["hit"]);
        let mut scanner = NativeScanner::new(ScannerOptions {
            before_context: 1,
            after_context: 1,
            ..ScannerOptions::default()
        });
        let mut sink = StopOnMatchSink::default();
        let result = scanner
            .scan_reader(Cursor::new(input), &matcher, &mut sink, None)
            .expect("dense context scan should succeed");
        assert!(result.stopped);
        assert_eq!(sink.matched, 1);
    }

    #[test]
    fn max_count_keeps_matching_after_context_as_a_match() {
        let matcher = NeedleSet::new(&["two", "four"]);
        let (result, sink) = scan(
            ScannerOptions {
                after_context: 2,
                max_matches: Some(1),
                ..ScannerOptions::default()
            },
            b"zero\none\ntwo\none\nfour\nfive\n",
            &matcher,
        );
        assert_eq!(result.match_count, 2);
        assert_eq!(
            sink.events,
            vec![
                Event::Match(3, "two".to_owned()),
                Event::Context(4, "one".to_owned()),
                Event::Match(5, "four".to_owned()),
            ],
        );
    }

    #[test]
    fn block_collection_stops_when_mode_and_context_allow_it() {
        let input = b"hit\nhit\nhit\nhit\nhit\n";

        let files_matcher = CountingNeedle::new("hit");
        let (files, _) = scan(
            ScannerOptions {
                mode: ScanMode::FilesWithMatches,
                ..ScannerOptions::default()
            },
            input,
            &files_matcher,
        );
        assert_eq!(files.match_count, 1);
        assert_eq!(files_matcher.calls.get(), 1);

        let count_matcher = CountingNeedle::new("hit");
        let (count, _) = scan(
            ScannerOptions {
                mode: ScanMode::Count,
                max_matches: Some(1),
                ..ScannerOptions::default()
            },
            input,
            &count_matcher,
        );
        assert_eq!(count.match_count, 1);
        assert_eq!(count_matcher.calls.get(), 1);

        let standard_matcher = CountingNeedle::new("hit");
        let (standard, sink) = scan(
            ScannerOptions {
                max_matches: Some(1),
                after_context: 2,
                ..ScannerOptions::default()
            },
            input,
            &standard_matcher,
        );
        assert_eq!(standard.candidate_count, 3);
        assert_eq!(standard.match_count, 3);
        assert_eq!(standard_matcher.calls.get(), 3);
        assert_eq!(sink.events.len(), 3);
    }

    #[test]
    fn eof_zero_width_match_maps_to_an_unterminated_final_line_once() {
        let matcher = EofMatcher;
        let (result, sink) = scan(ScannerOptions::default(), b"final", &matcher);
        assert_eq!(result.match_count, 1);
        assert_eq!(sink.events, vec![Event::Match(1, "final".to_owned())]);

        let (result, sink) = scan(ScannerOptions::default(), b"final\n", &matcher);
        assert_eq!(result.match_count, 0);
        assert!(sink.events.is_empty());
    }

    #[test]
    fn cancellation_between_block_candidates_suppresses_late_output() {
        let cancelled = AtomicBool::new(false);
        let matcher = CancellingMatcher {
            flag: &cancelled,
            calls: Cell::new(0),
        };
        let mut scanner = NativeScanner::default();
        let mut sink = RecordingSink::default();
        let result = scanner
            .scan_reader(
                Cursor::new(b"hello\nhello\n"),
                &matcher,
                &mut sink,
                Some(&cancelled),
            )
            .expect("cancellation should not be an error");
        assert!(result.cancelled);
        assert_eq!(matcher.calls.get(), 1);
        assert!(sink.events.is_empty());
    }

    #[test]
    fn buffered_line_read_does_not_retry_a_cancellation_forever() {
        let cancelled = AtomicBool::new(false);
        let calls = Cell::new(0);
        let source = CancelDuringRead {
            cancelled: &cancelled,
            calls: &calls,
        };
        let mut reader = BufReader::with_capacity(4, CancelReader::new(source, Some(&cancelled)));
        let mut line = Vec::new();

        let error = reader
            .read_until(b'\n', &mut line)
            .expect_err("cancellation must terminate read_until");

        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn count_and_files_with_matches_short_circuit_output_correctly() {
        let input = b"one\ntwo\nthree\ntwo\n";
        let count_matcher = NeedleSet::new(&["two"]);
        let (count, count_sink) = scan(
            ScannerOptions {
                mode: ScanMode::Count,
                ..ScannerOptions::default()
            },
            input,
            &count_matcher,
        );
        assert_eq!(count.match_count, 2);
        assert!(count_sink.events.is_empty());

        let files_matcher = NeedleSet::new(&["two"]);
        let (files, files_sink) = scan(
            ScannerOptions {
                mode: ScanMode::FilesWithMatches,
                ..ScannerOptions::default()
            },
            input,
            &files_matcher,
        );
        assert_eq!(files.match_count, 1);
        assert_eq!(files_sink.events, vec![Event::Match(2, "two".to_owned())]);
    }

    #[test]
    fn quit_binary_mode_discards_block_path_output() {
        let matcher = NeedleSet::new(&["hello"]);
        let (result, sink) = scan(
            ScannerOptions::default(),
            b"hello\n\0later\nhello\n",
            &matcher,
        );
        assert!(result.binary);
        assert!(sink.events.is_empty());

        let matcher = NeedleSet::new(&["hello"]);
        let (result, sink) = scan(
            ScannerOptions {
                binary_detection: BinaryDetection::Text,
                ..ScannerOptions::default()
            },
            b"hello\n\0later\nhello\n",
            &matcher,
        );
        assert!(!result.binary);
        assert_eq!(result.match_count, 2);
        assert_eq!(
            sink.events,
            vec![
                Event::Match(1, "hello".to_owned()),
                Event::Match(3, "hello".to_owned()),
            ],
        );
    }

    #[test]
    fn quit_binary_mode_discards_large_streaming_output() {
        let mut input = vec![b'x'; super::MAX_BLOCK_BYTES + 1024];
        input[..4].copy_from_slice(b"hit\n");
        input[super::MAX_BLOCK_BYTES + 512] = 0;
        let matcher = NeedleSet::new(&["hit"]);
        let (result, sink) = scan(ScannerOptions::default(), &input, &matcher);
        assert!(result.binary);
        assert!(sink.events.is_empty());
    }

    #[test]
    fn byte_slice_path_keeps_utf8_bom_and_binary_semantics_without_a_copy() {
        let matcher = NeedleSet::new(&["hello"]);
        let mut scanner = NativeScanner::default();
        let mut sink = RecordingSink::default();
        let result = scanner
            .scan_bytes(b"\xEF\xBB\xBFskip\nhello\n", &matcher, &mut sink, None)
            .expect("scan should succeed");
        assert_eq!(result.match_count, 1);
        assert_eq!(sink.events, vec![Event::Match(2, "hello".to_owned())]);
        assert!(scanner.file_buffer.is_empty());

        let mut sink = RecordingSink::default();
        let result = scanner
            .scan_bytes(b"hello\n\0", &matcher, &mut sink, None)
            .expect("scan should succeed");
        assert!(result.binary);
        assert!(sink.events.is_empty());
    }

    #[test]
    fn utf16_bom_is_decoded_for_line_matchers() {
        let le = NeedleSet::new(&["hello"]);
        let (le_result, le_sink) = scan(
            ScannerOptions::default(),
            &[
                0xFF, 0xFE, b'h', 0, b'i', 0, b'\n', 0, b'h', 0, b'e', 0, b'l', 0, b'l', 0, b'o', 0,
            ],
            &le,
        );
        assert_eq!(le_result.match_count, 1);
        assert_eq!(le_sink.events, vec![Event::Match(2, "hello".to_owned())]);

        let be = NeedleSet::new(&["hello"]);
        let (be_result, be_sink) = scan(
            ScannerOptions::default(),
            &[
                0xFE, 0xFF, 0, b'h', 0, b'i', 0, b'\n', 0, b'h', 0, b'e', 0, b'l', 0, b'l', 0, b'o',
            ],
            &be,
        );
        assert_eq!(be_result.match_count, 1);
        assert_eq!(be_sink.events, vec![Event::Match(2, "hello".to_owned())]);
    }

    #[test]
    fn invalid_utf8_is_available_lossily() {
        let matcher = LinePredicate(|line: &[u8]| line.starts_with(b"hi"));
        let (result, sink) = scan(ScannerOptions::default(), b"hi \xFF\nother\n", &matcher);
        assert_eq!(result.match_count, 1);
        assert_eq!(sink.events, vec![Event::Match(1, "hi �".to_owned())]);
    }

    #[test]
    fn reused_storage_never_exposes_the_previous_input() {
        let matcher = NeedleSet::new(&["hit"]);
        let mut scanner = NativeScanner::default();
        let mut long = vec![b'\n'; super::READ_BUFFER_SIZE * 3];
        long.extend_from_slice(b"hit\n");
        let zipped = compress(b"hit\n");
        for (data, expected, binary) in [
            (long.as_slice(), 1, false),
            (b"x\0", 0, true),
            (b"x", 0, false),
            (b"", 0, false),
            (b"\xff\xfeh\0i\0t\0", 1, false),
            (zipped.as_slice(), 1, false),
            (b"\x28", 0, false),
            (b"hit", 1, false),
        ] {
            let mut sink = RecordingSink::default();
            let result = scanner
                .scan_reader(Cursor::new(data), &matcher, &mut sink, None)
                .unwrap();
            assert_eq!((result.match_count, result.binary), (expected, binary));
            assert_eq!(sink.events.len() as u64, expected);
        }
    }

    #[test]
    fn size_hint_does_not_limit_reads_or_hide_late_binary_data() {
        let mut bytes = vec![b'\n'; 3 * super::READ_BUFFER_SIZE];
        bytes.extend_from_slice(b"hit");
        let matcher = NeedleSet::new(&["hit"]);
        let mut scanner = NativeScanner::default();
        for hint in [1, 65536, 65537, 131072, 400000, u64::MAX] {
            let mut sink = RecordingSink::default();
            scanner
                .scan_input(Cursor::new(&bytes), hint, &matcher, &mut sink, None)
                .unwrap();
            let last_line = (3 * super::READ_BUFFER_SIZE + 1) as u64;
            assert_eq!(sink.events, [Event::Match(last_line, "hit".into())]);
        }
        bytes.push(0);
        let mut sink = RecordingSink::default();
        let result = scanner
            .scan_input(Cursor::new(bytes), u64::MAX, &matcher, &mut sink, None)
            .unwrap();
        assert!(result.binary);
        assert!(sink.events.is_empty());
    }

    #[test]
    fn buffered_probe_and_size_cap_allow_early_sink_stop() {
        let total = super::MAX_BLOCK_BYTES * 2;
        let bytes_read = Arc::new(AtomicUsize::new(0));
        let first_request = Arc::new(AtomicUsize::new(0));
        let reader = GeneratedLargeReader {
            position: 0,
            length: total,
            bytes_read: Arc::clone(&bytes_read),
            first_request: Arc::clone(&first_request),
        };
        let matcher = NeedleSet::new(&["hit"]);
        let mut scanner = NativeScanner::new(ScannerOptions {
            binary_detection: BinaryDetection::Text,
            ..ScannerOptions::default()
        });
        scanner.prefer_large_file_reads();
        let mut sink = StopOnMatchSink::default();
        let result = scanner
            .scan_reader(reader, &matcher, &mut sink, None)
            .expect("large streaming fallback should succeed");

        assert!(result.stopped);
        assert_eq!(sink.matched, 1);
        let first_request = first_request.load(Ordering::Relaxed);
        assert!(first_request > 0 && first_request <= super::READ_BUFFER_SIZE);
        assert!(bytes_read.load(Ordering::Relaxed) < total);
        assert!(scanner.file_buffer.is_empty());
        assert_eq!(scanner.file_buffer.capacity(), 0);
    }

    #[test]
    fn utf16_stream_preserves_absolute_file_anchors() {
        let starts_at_file = NativeMatcher::build("\\Aneedle", MatcherOptions::default())
            .expect("pattern should compile");
        let (result, sink) = scan(
            ScannerOptions::default(),
            &utf16le("first\nneedle\n"),
            &starts_at_file,
        );
        assert_eq!(result.match_count, 0);
        assert!(sink.events.is_empty());

        let ends_at_file = NativeMatcher::build("needle\\z", MatcherOptions::default())
            .expect("pattern should compile");
        let (result, sink) = scan(
            ScannerOptions::default(),
            &utf16le("needle\nlast"),
            &ends_at_file,
        );
        assert_eq!(result.match_count, 0);
        assert!(sink.events.is_empty());

        let (result, sink) = scan(
            ScannerOptions::default(),
            &utf16le("needle\n"),
            &ends_at_file,
        );
        assert_eq!(result.match_count, 0);
        assert!(sink.events.is_empty());

        let (result, sink) = scan(
            ScannerOptions::default(),
            &utf16le("first\nneedle"),
            &ends_at_file,
        );
        assert_eq!(result.match_count, 1);
        assert_eq!(sink.events, vec![Event::Match(2, "needle".to_owned())]);

        let before_crlf = NativeMatcher::build("needle\\r$", MatcherOptions::default())
            .expect("pattern should compile");
        let (result, sink) = scan(
            ScannerOptions::default(),
            &utf16le("needle\r\n"),
            &before_crlf,
        );
        assert_eq!(result.match_count, 1);
        assert_eq!(sink.events, vec![Event::Match(1, "needle".to_owned())]);

        let empty_line =
            NativeMatcher::build("^$", MatcherOptions::default()).expect("pattern should compile");
        let (result, sink) = scan(
            ScannerOptions::default(),
            &utf16le("first\nsecond"),
            &empty_line,
        );
        assert_eq!(result.match_count, 0);
        assert!(sink.events.is_empty());

        let (result, sink) = scan(
            ScannerOptions::default(),
            &utf16le("first\n\nsecond"),
            &empty_line,
        );
        assert_eq!(result.match_count, 1);
        assert_eq!(sink.events, vec![Event::Match(2, String::new())]);
    }

    #[test]
    fn cancellation_is_a_non_error_terminal_condition() {
        let cancelled = AtomicBool::new(true);
        let matcher = NeedleSet::new(&["hello"]);
        let mut scanner = NativeScanner::default();
        let mut sink = RecordingSink::default();
        let result = scanner
            .scan_reader(
                Cursor::new(b"hello\n"),
                &matcher,
                &mut sink,
                Some(&cancelled),
            )
            .expect("cancellation should not be reported as a read error");
        assert!(result.cancelled);
        assert!(sink.events.is_empty());
    }
}
