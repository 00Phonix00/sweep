export interface SweepLogEntry {
  level: number;
  message: string;
}

export interface SweepPluginInstance {
  module: WebAssembly.Module;
  instance: WebAssembly.Instance;
  exports: WebAssembly.Exports;
  logs: SweepLogEntry[];
  hostCalls: Record<string, unknown>[];
  readGuestUtf8(ptr: number, len: number): string;
  writeGuestUtf8(str: string): bigint;
  sweepInit(): Record<string, unknown>;
  sweepEvent(eventObj: Record<string, unknown> | string): Record<string, unknown> | null;
}

export type HostCallHandler = (req: Record<string, unknown>) => unknown;

export interface MockHostOptions {
  players?: Record<string, unknown>[];
  servers?: Record<string, unknown>[];
  permissions?: [string, string][];
  data?: Record<string, unknown>;
  config?: Record<string, unknown>;
  proxyInfo?: { online: number; max: number; version: string };
  timeMs?: number;
  onHostCall?: HostCallHandler;
}

export interface MockHost {
  players: Record<string, unknown>[];
  servers: Record<string, unknown>[];
  permissions: Set<string>;
  data: Map<string, unknown>;
  handle: HostCallHandler;
}

export function packPtr(ptr: number, len: number): bigint;
export function unpackPtr(packed: bigint): { ptr: number; len: number } | null;
export function makePlayer(overrides?: Record<string, unknown>): Record<string, unknown>;
export function makeServer(overrides?: Record<string, unknown>): Record<string, unknown>;
export function createMockHost(options?: MockHostOptions): MockHost;
export function instantiateSweepPlugin(
  wasmBytes: BufferSource,
  onHostCall?: HostCallHandler
): Promise<SweepPluginInstance>;
export function loadSweepPlugin(
  wasmPath: string | URL,
  onHostCall?: HostCallHandler
): Promise<SweepPluginInstance>;
