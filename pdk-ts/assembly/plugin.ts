import { LogLevel, log, readUtf8FromPtr, stringToPackedBytes } from "./abi";
import { Json } from "./json";
import { Event, Manifest, Response } from "./types";

export type ManifestFn = () => Manifest;
export type EventFn = (event: Event) => Response | null;

let _manifestFn: ManifestFn | null = null;
let _eventFn: EventFn | null = null;

/**
 * Registers the plugin's `manifest` and `onEvent` handlers.
 * Call this once at module top level in your plugin's entry file.
 */
export namespace Plugin {
  export function register(manifestFn: ManifestFn, eventFn: EventFn): void {
    _manifestFn = manifestFn;
    _eventFn = eventFn;
  }
}

function handleInit(): i64 {
  const fn = _manifestFn;
  if (fn === null) {
    log(LogLevel.Error, "Plugin.register(manifest, onEvent) was not called");
    return 0;
  }
  const manifest = fn();
  return stringToPackedBytes(manifest.toJson().stringify());
}

function handleEvent(ptr: i32, len: i32): i64 {
  if (ptr == 0 || len <= 0) {
    return 0;
  }
  const fn = _eventFn;
  if (fn === null) {
    log(LogLevel.Error, "Plugin.register(manifest, onEvent) was not called");
    return 0;
  }

  const raw = readUtf8FromPtr(ptr, len);
  const parsed = Json.parse(raw);
  if (parsed === null) {
    const err = Json.lastError();
    log(
      LogLevel.Error,
      "failed to parse event JSON: " + (err !== null ? err : "unknown")
    );
    return 0;
  }

  const event = Event.fromJson(parsed);
  if (event === null) {
    log(LogLevel.Error, "invalid event payload: missing `event` field");
    return 0;
  }

  const response = fn(event);
  if (response === null) {
    return 0;
  }
  return stringToPackedBytes(response.toJson().stringify());
}

/** Exported by `assembly/exports.ts` as `sweep_init`. */
export function sweepInit(): i64 {
  const packed = handleInit();
  __collect();
  return packed;
}

/** Exported by `assembly/exports.ts` as `sweep_event`. */
export function sweepEvent(ptr: i32, len: i32): i64 {
  const packed = handleEvent(ptr, len);
  __collect();
  return packed;
}
