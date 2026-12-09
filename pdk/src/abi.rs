//! Low-level WebAssembly ABI helpers for Sweep plugins (ABI version 1).
//!
//! Handles linear-memory allocation (`sweep_alloc` / `sweep_free`), packed
//! `(ptr << 32) | len` pointers, and the raw `sweep` host imports.

use core::fmt;
use serde_json::Value;

/// ABI version implemented by this PDK.
pub const ABI_VERSION: u32 = 1;

/// Plugin API version implemented by this PDK.
pub const API_VERSION: &str = "1.10";

/// Errors returned by `sweep-pdk` host calls and serialization helpers.
#[derive(Debug)]
pub enum Error {
    /// Failed to serialize a request or deserialize a response.
    Json(serde_json::Error),
    /// The host returned an explicit `{"error": "..."}` payload.
    Host(String),
    /// The host returned a JSON value that did not match the expected shape.
    UnexpectedResponse(&'static str),
    /// Failed to decode a Base64 payload.
    Base64(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Json(err) => write!(f, "json error: {err}"),
            Error::Host(msg) => write!(f, "host error: {msg}"),
            Error::UnexpectedResponse(expected) => {
                write!(f, "unexpected host response (expected {expected})")
            }
            Error::Base64(msg) => write!(f, "base64 error: {msg}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Json(err) => Some(err),
            Error::Host(_) | Error::UnexpectedResponse(_) | Error::Base64(_) => None,
        }
    }
}

impl From<serde_json::Error> for Error {
    fn from(err: serde_json::Error) -> Self {
        Error::Json(err)
    }
}

/// Log severity levels matching Sweep's `sweep.log` import.
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    Debug = 0,
    Info = 1,
    Warn = 2,
    Error = 3,
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "sweep")]
unsafe extern "C" {
    #[link_name = "host_call"]
    fn raw_host_call(ptr: i32, len: i32) -> i64;
    #[link_name = "log"]
    fn raw_log(level: i32, ptr: i32, len: i32);
}

/// Packs `(ptr, len)` into the ABI's `i64` representation `(ptr << 32) | len`.
///
/// Returns `0` when `ptr` is null and `len` is `0`.
pub fn pack_ptr(ptr: *const u8, len: usize) -> i64 {
    if ptr.is_null() && len == 0 {
        return 0;
    }
    (((ptr as u32) as u64) << 32 | ((len as u32) as u64)) as i64
}

/// Unpacks a non-zero packed pointer into `(ptr, len)`.
///
/// Returns `None` for `0` (the ABI sentinel for "nothing" / `null`).
pub fn unpack_ptr(packed: i64) -> Option<(*mut u8, usize)> {
    if packed == 0 {
        return None;
    }
    let raw = packed as u64;
    let ptr = (raw >> 32) as u32 as usize as *mut u8;
    let len = (raw & 0xFFFF_FFFF) as u32 as usize;
    Some((ptr, len))
}

/// Transfers ownership of `bytes` to Sweep, returning a packed pointer.
///
/// Sweep will later release the buffer by calling `sweep_free(ptr, len)`.
/// Uses `into_boxed_slice` so capacity matches `len` when reconstructed in `sweep_free`.
pub fn into_packed_bytes(bytes: Vec<u8>) -> i64 {
    if bytes.is_empty() {
        return 0;
    }
    let boxed = bytes.into_boxed_slice();
    let len = boxed.len();
    let ptr = Box::into_raw(boxed) as *mut u8;
    pack_ptr(ptr, len)
}

/// Allocates `len` bytes in linear memory for Sweep to write into.
///
/// Backed by a `Vec<u8>` converted to an exact-sized boxed slice so `sweep_free`
/// can reconstruct `Vec::from_raw_parts(ptr, len, len)` with matching capacity.
#[unsafe(no_mangle)]
pub extern "C" fn sweep_alloc(len: i32) -> i32 {
    let Ok(size) = usize::try_from(len) else {
        return 0;
    };
    if size == 0 {
        return core::ptr::NonNull::<u8>::dangling().as_ptr() as i32;
    }
    let boxed = vec![0u8; size].into_boxed_slice();
    Box::into_raw(boxed) as *mut u8 as i32
}

/// Releases a buffer previously allocated by `sweep_alloc` or returned from an export.
#[unsafe(no_mangle)]
pub extern "C" fn sweep_free(ptr: i32, len: i32) {
    if ptr == 0 || len <= 0 {
        return;
    }
    let size = len as usize;
    // SAFETY: `ptr` was produced by `sweep_alloc(len)` or `into_packed_bytes` with
    // exact capacity `size`, and Sweep guarantees it is freed at most once.
    unsafe {
        drop(Vec::from_raw_parts(
            ptr as u32 as usize as *mut u8,
            size,
            size,
        ));
    }
}

/// Invokes Sweep's `host_call` import with a JSON request and parses the JSON response.
///
/// A `0` return from the host is mapped to `Value::Null`. Any non-zero response
/// buffer allocated by the host is freed via `sweep_free`.
///
/// On non-`wasm32` targets, delegates to the thread-local [`crate::testing::MockHost`]
/// when active (panicking if called outside `MockHost::run`).
#[cfg(target_arch = "wasm32")]
pub fn host_call(request: &Value) -> Result<Value, Error> {
    let payload = serde_json::to_vec(request)?;
    // SAFETY: `payload` stays alive for the duration of the synchronous host call.
    let packed = unsafe { raw_host_call(payload.as_ptr() as i32, payload.len() as i32) };
    let Some((res_ptr, res_len)) = unpack_ptr(packed) else {
        return Ok(Value::Null);
    };

    // SAFETY: Sweep wrote `res_len` valid bytes into a buffer allocated by `sweep_alloc`.
    let parsed = unsafe {
        let slice = core::slice::from_raw_parts(res_ptr as *const u8, res_len);
        serde_json::from_slice::<Value>(slice)
    };
    sweep_free(res_ptr as usize as i32, res_len as i32);
    Ok(parsed?)
}

/// Invokes Sweep's `host_call` import with a JSON request and parses the JSON response.
///
/// On non-`wasm32` targets, delegates to the thread-local [`crate::testing::MockHost`]
/// when active (panicking if called outside `MockHost::run`).
#[cfg(not(target_arch = "wasm32"))]
pub fn host_call(request: &Value) -> Result<Value, Error> {
    crate::testing::dispatch_host_call(request)
}

/// Sends a UTF-8 log message to Sweep at `level`.
#[cfg(target_arch = "wasm32")]
pub fn log(level: LogLevel, message: &str) {
    // SAFETY: `message` stays valid for the duration of the synchronous host call.
    unsafe {
        raw_log(level as i32, message.as_ptr() as i32, message.len() as i32);
    }
}

/// Sends a UTF-8 log message to Sweep at `level`.
///
/// On non-`wasm32` targets, records into the active [`crate::testing::MockHost`] if one
/// is installed on the current thread (no-op otherwise).
#[cfg(not(target_arch = "wasm32"))]
pub fn log(level: LogLevel, message: &str) {
    crate::testing::record_log(level, message);
}
