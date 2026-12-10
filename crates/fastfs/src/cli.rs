use crate::{dispatch, text_search_ffi::TextSearch, wire::Emitter};
use std::{
    ffi::c_void,
    io::{self, BufRead, BufWriter, Write},
};

pub(crate) struct Output<'a> {
    out: BufWriter<io::StdoutLock<'a>>,
    err: io::StderrLock<'a>,
    failed: Option<io::Error>,
}

fn take<'a>(bytes: &mut &'a [u8], n: usize) -> io::Result<&'a [u8]> {
    let (v, rest) = bytes
        .split_at_checked(n)
        .ok_or(io::ErrorKind::InvalidData)?;
    *bytes = rest;
    Ok(v)
}
fn number(bytes: &mut &[u8]) -> io::Result<u32> {
    Ok(u32::from_le_bytes(take(bytes, 4)?.try_into().unwrap()))
}
fn field<'a>(bytes: &mut &'a [u8]) -> io::Result<&'a [u8]> {
    let n = number(bytes)?;
    take(bytes, n as usize)
}

pub(crate) enum Record<'a> {
    Line(&'a [u8]),
    Error {
        path: Option<&'a [u8]>,
        message: &'a [u8],
    },
}

/// Decode the same native events for console, pipe client and MCP. A sink
/// can stop mid-batch without inspecting or formatting its remaining records.
pub(crate) fn decode_event<'a>(
    mut data: &'a [u8],
    mut sink: impl FnMut(Record<'a>) -> io::Result<bool>,
) -> io::Result<bool> {
    match take(&mut data, 1)?[0] {
        kind @ (1 | 2) => {
            let count = number(&mut data)?;
            for _ in 0..count {
                if kind == 1 {
                    take(&mut data, 20)?;
                }
                if !sink(Record::Line(field(&mut data)?))? {
                    return Ok(false);
                }
            }
        }
        3 => {
            field(&mut data)?; // code
            field(&mut data)?; // category
            let message = field(&mut data)?;
            let len = number(&mut data)?;
            let path = if len == u32::MAX {
                None
            } else {
                Some(take(&mut data, len as usize)?)
            };
            if !sink(Record::Error { path, message })? {
                return Ok(false);
            }
        }
        5 => {
            number(&mut data)?;
        } // dispatch already records the search status
        _ => return Err(io::ErrorKind::InvalidData.into()),
    }
    if !data.is_empty() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(true)
}

impl Output<'_> {
    pub(crate) fn console() -> Self {
        Self {
            out: BufWriter::new(io::stdout().lock()),
            err: io::stderr().lock(),
            failed: None,
        }
    }
    pub(crate) fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
    pub(crate) fn event(&mut self, data: &[u8]) -> io::Result<()> {
        decode_event(data, |record| {
            match record {
                Record::Line(bytes) => {
                    self.out.write_all(bytes)?;
                    self.out.write_all(b"\n")?;
                }
                Record::Error { path, message } => {
                    self.out.flush()?;
                    self.err.write_all(b"fastfs: ")?;
                    if let Some(path) = path {
                        self.err.write_all(path)?;
                        self.err.write_all(b": ")?;
                    }
                    self.err.write_all(message)?;
                    self.err.write_all(b"\n")?;
                }
            }
            Ok(true)
        })?;
        Ok(())
    }
}

extern "system" fn print_event(ptr: *const u8, len: usize, ctx: *mut c_void) -> i32 {
    // Emitter borrows these bytes for this synchronous callback only. The
    // context lives on run_cli's stack and is never accessed on worker threads.
    let out = unsafe { &mut *ctx.cast::<Output<'_>>() };
    let data = unsafe { std::slice::from_raw_parts(ptr, len) };
    match out.event(data) {
        Ok(()) => 0,
        Err(e) => {
            out.failed = Some(e);
            1
        }
    }
}

#[cfg(windows)]
fn redirected_input() -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType};
    // NUL (e.g. a detached shell) is not a pipe or redirected file.
    matches!(
        unsafe { GetFileType(io::stdin().as_raw_handle()) },
        FILE_TYPE_DISK | FILE_TYPE_PIPE
    )
}
#[cfg(not(windows))]
fn redirected_input() -> bool {
    !std::io::IsTerminal::is_terminal(&io::stdin())
}

fn stdin_rg(args: &[String], emitter: &mut Emitter) -> bool {
    let mut search = match TextSearch::new(args, emitter) {
        Ok(Some(s)) => s,
        Ok(None) => return false, // explicitly named files; ignore redirected stdin
        Err(()) => return true,
    };
    let mut input = io::stdin().lock();
    let mut line = Vec::new();
    while !search.is_finished() && !emitter.is_stopped() {
        line.clear();
        match input.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => search.push(&line, emitter),
            Err(e) => {
                emitter.error("Stdin", "ReadError", e.to_string(), None);
                break;
            }
        }
    }
    search.finish(emitter);
    true
}

/// Console entry point. The executable links the Rust core; no DLL or PowerShell host is required.
pub fn run_cli(argv: &[String]) -> u8 {
    let Some((command, args)) = argv.split_first() else {
        eprintln!("Usage: fastfs <ls|touch|find|cat|sed|rg|mcp> [arguments]");
        return 2;
    };
    if command == "mcp" {
        if !args.is_empty() {
            eprintln!("Usage: fastfs mcp (stdio; relative paths use the server working directory)");
            return 2;
        }
        return match crate::mcp::serve() {
            Ok(()) => 0,
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => 0,
            Err(e) => {
                eprintln!("fastfs: mcp: {e}");
                2
            }
        };
    }
    #[cfg(windows)]
    if command == "--resident" {
        return match crate::resident::client(args) {
            Ok(status) => status,
            Err(e) => {
                eprintln!("fastfs: resident: {e}");
                2
            }
        };
    }
    if matches!(command.as_str(), "-h" | "--help") {
        println!(
            "Usage: fastfs [--resident] <ls|touch|find|cat|sed|rg> [arguments]\nfastfs mcp: run the read-only MCP server over stdio\n--resident: use the installed Windows startup agent for file reads\nExamples: fastfs sed -n 10,20p README.md\n          fastfs --resident rg -n PATTERN ."
        );
        return 0;
    }
    if command == "--version" {
        println!("fastfs {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }
    let mut output = Output::console();
    let mut emitter = Emitter::new(print_event, (&mut output as *mut Output<'_>).cast(), None);
    if !(command == "rg"
        && (redirected_input() || args.iter().any(|s| s == "-"))
        && stdin_rg(args, &mut emitter))
    {
        dispatch(command, args, &mut emitter);
    }
    emitter.finish();
    if let Some(e) = output.failed.take().or_else(|| output.out.flush().err()) {
        if e.kind() == io::ErrorKind::BrokenPipe {
            return 0;
        }
        let _ = writeln!(output.err, "fastfs: {e}");
        return 2;
    }
    if emitter.error_count != 0 {
        return 2;
    }
    u8::from(command == "rg" && !emitter.search_matched)
}
