//! Opt-in adapter for a command string escaped once for cmd.exe /c by
//! exec_command. Never guess from argv: the escaped quotes can be intentional.
use std::{io, slice};
use windows_sys::Win32::{
    Foundation::LocalFree, System::Environment::GetCommandLineW, UI::Shell::CommandLineToArgvW,
};

pub(super) fn args() -> io::Result<Vec<String>> {
    // GetCommandLineW returns the process-owned, NUL-terminated command line.
    let raw = unsafe { wide_slice(GetCommandLineW()) };
    let mut quoted = false;
    let end_program = raw
        .iter()
        .position(|&c| {
            if c == 34 {
                quoted = !quoted;
            }
            !quoted && matches!(c, 9 | 32)
        })
        .unwrap_or(raw.len());
    // Use a dummy argv[0]: Windows parses the executable name differently
    // from arguments. Do not decode or depend on its path.
    let mut decoded = vec![b'x' as u16];
    let mut slashes = 0;
    for &c in &raw[end_program..] {
        if c == 92 {
            slashes += 1;
            continue;
        }
        // The outer Windows quoting pass encodes N backslashes before a
        // quote as 2*N+1 backslashes. Undo that pass only, preserving all
        // other characters, including repeated whitespace and UTF-16 pairs.
        let n = if c == 34 && slashes % 2 == 1 {
            slashes / 2
        } else {
            slashes
        };
        decoded.extend(std::iter::repeat_n(92, n));
        decoded.push(c);
        slashes = 0;
    }
    decoded.extend(std::iter::repeat_n(92, slashes));
    decoded.push(0);
    let mut argc = 0;
    let argv = unsafe { CommandLineToArgvW(decoded.as_ptr(), &mut argc) };
    if argv.is_null() {
        return Err(io::Error::last_os_error());
    }
    // CommandLineToArgvW allocates a single LocalFree-compatible block.
    let fields = unsafe { slice::from_raw_parts(argv, argc as usize) };
    let result: Result<Vec<_>, _> = fields
        .iter()
        .skip(2)
        .map(|&p| String::from_utf16(unsafe { wide_slice(p) }))
        .collect();
    unsafe {
        LocalFree(argv.cast());
    }
    result.map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

unsafe fn wide_slice<'a>(ptr: *const u16) -> &'a [u16] {
    let mut n = 0;
    while unsafe { *ptr.add(n) } != 0 {
        n += 1;
    }
    unsafe { slice::from_raw_parts(ptr, n) }
}
