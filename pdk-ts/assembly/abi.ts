import { Json, JsonValue } from "./json";

/** ABI version implemented by this PDK. */
export const ABI_VERSION: u32 = 1;

/** Plugin API version implemented by this PDK. */
export const API_VERSION: string = "1.10";

/** Log severity levels matching Sweep's `sweep.log` import. */
export enum LogLevel {
  Debug = 0,
  Info = 1,
  Warn = 2,
  Error = 3,
}

@external("sweep", "host_call")
declare function rawHostCall(ptr: i32, len: i32): i64;

@external("sweep", "log")
declare function rawLog(level: i32, ptr: i32, len: i32): void;

/** Packs `(ptr, len)` into the ABI's `i64` representation `(ptr << 32) | len`. */
export function packPtr(ptr: usize, len: i32): i64 {
  if (ptr == 0 && len == 0) {
    return 0;
  }
  return ((<i64>(<u32>ptr)) << 32) | (<i64>(<u32>len));
}

/** Extracts the 32-bit guest pointer from a packed `i64`. */
export function unpackPtrPtr(packed: i64): i32 {
  return <i32>(<u32>(<u64>packed >> 32));
}

/** Extracts the 32-bit byte length from a packed `i64`. */
export function unpackPtrLen(packed: i64): i32 {
  return <i32>(<u32>(<u64>packed & 0xffff_ffff));
}

/**
 * Allocates `len` bytes in linear memory for Sweep to write inputs or host-call results.
 */
export function sweepAlloc(len: i32): i32 {
  if (len < 0) {
    return 0;
  }
  if (len == 0) {
    // Non-zero sentinel; sweepFree ignores len <= 0.
    return 8;
  }
  return <i32>heap.alloc(<usize>len);
}

/**
 * Releases a buffer previously allocated by `sweepAlloc` or returned from an export.
 */
export function sweepFree(ptr: i32, len: i32): void {
  if (ptr == 0 || len <= 0) {
    return;
  }
  heap.free(changetype<usize>(<u32>ptr));
}

/**
 * Encodes `s` as UTF-8 into a `heap.alloc` buffer and returns a packed `(ptr << 32) | len`.
 * Sweep takes ownership and releases it via `sweep_free`.
 */
export function stringToPackedBytes(s: string): i64 {
  const byteLen = String.UTF8.byteLength(s, false);
  if (byteLen <= 0) {
    return 0;
  }
  const ptr = heap.alloc(<usize>byteLen);
  String.UTF8.encodeUnsafe(changetype<usize>(s), s.length, ptr, false);
  return packPtr(ptr, byteLen);
}

/** Decodes `len` UTF-8 bytes starting at `ptr` into an AssemblyScript string. */
export function readUtf8FromPtr(ptr: i32, len: i32): string {
  if (ptr == 0 || len <= 0) {
    return "";
  }
  return String.UTF8.decodeUnsafe(changetype<usize>(<u32>ptr), <usize>len, false);
}

/** Sends a UTF-8 log message to Sweep at `level`. */
export function log(level: LogLevel, message: string): void {
  const buf = String.UTF8.encode(message, false);
  rawLog(<i32>level, <i32>changetype<usize>(buf), buf.byteLength);
}

/**
 * Invokes Sweep's `host_call` import with a JSON string and returns the raw response JSON string
 * (or `null` if the host returned `0`).
 */
export function hostCallRaw(jsonPayload: string): string | null {
  const buf = String.UTF8.encode(jsonPayload, false);
  const packed = rawHostCall(<i32>changetype<usize>(buf), buf.byteLength);
  if (packed == 0) {
    return null;
  }
  const resPtr = unpackPtrPtr(packed);
  const resLen = unpackPtrLen(packed);
  const result = readUtf8FromPtr(resPtr, resLen);
  sweepFree(resPtr, resLen);
  return result;
}

/**
 * Invokes Sweep's `host_call` import with a `JsonValue` request and parses the JSON response.
 * Returns `JsonValue.nullValue()` when the host returns `0` (`null`).
 */
export function hostCall(request: JsonValue): JsonValue {
  const raw = hostCallRaw(request.stringify());
  if (raw === null) {
    return JsonValue.nullValue();
  }
  const parsed = Json.parse(raw);
  if (parsed === null) {
    const errMsg = Json.lastError();
    log(LogLevel.Error, "failed to parse host_call JSON response: " + (errMsg !== null ? errMsg : "unknown"));
    return JsonValue.nullValue();
  }
  return parsed;
}
