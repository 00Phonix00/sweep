import { LogLevel, log } from "./abi";

/**
 * Custom AssemblyScript abort handler that forwards diagnostics to `sweep.log`
 * at Error level before trapping with `unreachable()`, avoiding an `env.abort` import.
 */
export function sweepAbort(
  message: string | null = null,
  fileName: string | null = null,
  lineNumber: u32 = 0,
  columnNumber: u32 = 0
): void {
  const msg = message !== null ? message : "abort";
  const file = fileName !== null ? fileName : "";
  const full =
    file.length > 0
      ? msg + " (" + file + ":" + lineNumber.toString() + ":" + columnNumber.toString() + ")"
      : msg;
  log(LogLevel.Error, full);
  unreachable();
}
