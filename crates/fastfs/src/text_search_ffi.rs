//! Incremental, same-thread PowerShell text search. No callbacks are retained
//! between FFI calls, and only the cancellation state is shared across threads.
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::EventCallback;
use crate::cancellation::{CancellationState, FastFsCancellationToken};
use crate::wire::Emitter;

pub struct FastFsTextSearch {
    search: TextSearch,
    cancellation: Option<CancellationState>,
    matched: bool,
    errors: bool,
}

pub(crate) enum TextSearch {
    Simple(Box<crate::search::TextSearch>),
    Extended(Box<crate::advanced_search::TextSearch>),
}
impl TextSearch {
    pub(crate) fn new(args: &[String], emitter: &mut Emitter) -> Result<Option<Self>, ()> {
        let args = crate::search_args::normalize(args);
        if crate::search_args::extended(&args) {
            crate::advanced_search::TextSearch::new(&args, emitter)
                .map(|s| s.map(|s| Self::Extended(Box::new(s))))
        } else {
            crate::search::TextSearch::new(&args, emitter)
                .map(|s| s.map(|s| Self::Simple(Box::new(s))))
        }
    }
    pub(crate) fn push(&mut self, bytes: &[u8], emitter: &mut Emitter) {
        match self {
            Self::Simple(s) => s.push(bytes, emitter),
            Self::Extended(s) => s.push(bytes, emitter),
        }
    }
    pub(crate) fn finish(&mut self, emitter: &mut Emitter) {
        match self {
            Self::Simple(s) => s.finish(emitter),
            Self::Extended(s) => s.finish(emitter),
        }
    }
    pub(crate) fn is_finished(&self) -> bool {
        match self {
            Self::Simple(s) => s.is_finished(),
            Self::Extended(s) => s.is_finished(),
        }
    }
}

/// Creates a search; returns 10 for explicit file operands, 1 for reported
/// errors, 2 for invalid FFI arguments, and 3 for a caught panic.
///
/// # Safety
/// Request bytes and output must be valid for this call; the cancellation token
/// must remain live during creation. The callback must not unwind into Rust.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn fastfs_text_search_create(
    request: *const u8,
    request_len: usize,
    callback: Option<EventCallback>,
    context: *mut c_void,
    cancellation: *const FastFsCancellationToken,
    output: *mut *mut FastFsTextSearch,
) -> i32 {
    if output.is_null() || (request.is_null() && request_len != 0) {
        return 2;
    }
    // SAFETY: The caller supplies a valid out pointer.
    unsafe {
        *output = std::ptr::null_mut();
    }
    let Some(callback) = callback else {
        return 2;
    };
    // SAFETY: The token is null or remains live during this call.
    let cancellation = unsafe { cancellation.as_ref() }.map(FastFsCancellationToken::state);
    catch_unwind(AssertUnwindSafe(|| {
        let mut emitter = Emitter::new(callback, context, cancellation.clone());
        // SAFETY: The caller supplies request_len readable bytes.
        let bytes = if request_len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(request, request_len) }
        };
        let result = match crate::parse_request(bytes) {
            Ok(request) if request.command == "rg" => TextSearch::new(&request.args, &mut emitter),
            _ => {
                emitter.error(
                    "InvalidRequest",
                    "InvalidArgument",
                    "Invalid text search request",
                    None,
                );
                Err(())
            }
        };
        emitter.finish();
        if emitter.is_stopped() {
            return 130;
        }
        match result {
            Ok(Some(search)) => {
                // SAFETY: Transfer the unique allocation through the valid out pointer.
                unsafe {
                    *output = Box::into_raw(Box::new(FastFsTextSearch {
                        search,
                        cancellation,
                        matched: false,
                        errors: false,
                    }));
                }
                0
            }
            Ok(None) => 10,
            Err(()) => 1,
        }
    }))
    .unwrap_or(3)
}

/// Searches one newline-terminated UTF-8 text record, or finishes the stream.
///
/// # Safety
/// Handle must be live and exclusively accessed; bytes must be valid for this
/// call. No callback may unwind into Rust or destroy/reenter this handle.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn fastfs_text_search_push(
    handle: *mut FastFsTextSearch,
    bytes: *const u8,
    length: usize,
    finish: u8,
    callback: Option<EventCallback>,
    context: *mut c_void,
) -> i32 {
    let Some(callback) = callback else {
        return 2;
    };
    if handle.is_null() || (bytes.is_null() && length != 0) {
        return 2;
    }
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: The caller guarantees exclusive access to a live handle.
        let state = unsafe { &mut *handle };
        let mut emitter = Emitter::new(callback, context, state.cancellation.clone());
        if emitter.is_stopped() {
            return 130;
        }
        if finish != 0 {
            state.search.finish(&mut emitter);
        } else {
            // SAFETY: The caller supplies length readable bytes.
            let bytes = if length == 0 {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(bytes, length) }
            };
            state.search.push(bytes, &mut emitter);
        }
        state.matched |= emitter.search_matched;
        state.errors |= emitter.error_count > 0;
        if finish != 0 {
            emitter.search_matched = state.matched;
            if state.errors && emitter.error_count == 0 {
                emitter.error_count = 1;
            }
            emitter.search_status();
        }
        emitter.finish();
        if emitter.is_stopped() {
            130
        } else if emitter.error_count != 0 {
            1
        } else if state.search.is_finished() {
            11
        } else {
            0
        }
    }))
    .unwrap_or(3)
}

/// Releases a text search.
///
/// # Safety
/// Handle must be null or a live allocation returned by create, not yet freed.
/// There must be no concurrent calls on the handle.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn fastfs_text_search_destroy(handle: *mut FastFsTextSearch) {
    if !handle.is_null() {
        // SAFETY: The caller transfers back the unique allocation.
        drop(unsafe { Box::from_raw(handle) });
    }
}
