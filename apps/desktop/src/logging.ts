import { invoke } from "@tauri-apps/api/core";

type LogLevel = "error" | "warn" | "info";

const MAX_FIELD_LENGTH = 16 * 1024;
const DEDUPE_WINDOW_MS = 5_000;
const MAX_DEPTH = 4;

type DedupeRecord = {
  lastLogged: number;
  count: number;
};

const recent = new Map<string, DedupeRecord>();

function truncate(value: string): string {
  if (value.length <= MAX_FIELD_LENGTH) return value;
  return `${value.slice(0, MAX_FIELD_LENGTH)}… (truncated)`;
}

function isSensitiveKey(key: string): boolean {
  const lower = key.toLowerCase();
  return [
    "password",
    "passphrase",
    "secret",
    "token",
    "authorization",
    "privatekey",
    "private_key",
    "apikey",
    "api_key",
  ].some((needle) => lower.includes(needle));
}

/** Copies a value into JSON-safe data, dropping circular references and
 * redacting credential-looking keys before it can reach the log file. */
function sanitize(value: unknown, depth: number, seen: WeakSet<object>): unknown {
  if (value === null || value === undefined) return null;
  if (typeof value === "string") return truncate(value);
  if (typeof value === "number" || typeof value === "boolean") return value;
  if (typeof value === "bigint") return value.toString();
  if (typeof value === "function") return "[function]";
  if (typeof value === "symbol") return value.toString();
  if (depth >= MAX_DEPTH) return "[max depth]";
  if (value instanceof Error) {
    return { name: value.name, message: truncate(value.message), stack: value.stack ? truncate(value.stack) : undefined };
  }
  if (typeof value === "object") {
    if (seen.has(value)) return "[circular]";
    seen.add(value);
    try {
      if (Array.isArray(value)) {
        return value.slice(0, 50).map((item) => sanitize(item, depth + 1, seen));
      }
      const result: Record<string, unknown> = {};
      for (const [key, item] of Object.entries(value as Record<string, unknown>).slice(0, 50)) {
        result[key] = isSensitiveKey(key) ? "[redacted]" : sanitize(item, depth + 1, seen);
      }
      return result;
    } finally {
      seen.delete(value);
    }
  }
  return String(value);
}

function errorText(cause: unknown): string {
  if (cause instanceof Error) return cause.message || cause.name;
  if (typeof cause === "string") return cause;
  if (cause === null || cause === undefined) return "unknown error";
  try {
    return JSON.stringify(sanitize(cause, 0, new WeakSet())) ?? String(cause);
  } catch {
    return String(cause);
  }
}

function stackText(cause: unknown): string | undefined {
  if (cause instanceof Error) return cause.stack ? truncate(cause.stack) : undefined;
  return undefined;
}

function send(level: LogLevel, source: string, message: string, stack?: string, context?: unknown) {
  const payload: Record<string, unknown> = {
    level,
    source: truncate(source),
    message: truncate(message),
  };
  if (stack) payload.stack = stack;
  if (context !== undefined) payload.context = sanitize(context, 0, new WeakSet());
  void invoke("log_frontend_error", payload).catch(() => {
    // Logging must never turn into a second failure; the original error is
    // still shown in the UI.
  });
}

/** How long the two-second session poll collapses repeated failures.
 *
 * A daemon that is starting or briefly unreachable fails the poll on every
 * tick; keeping the first and one summary every half minute keeps that from
 * drowning the log, while shorter-lived errors keep the default window.
 */
export const POLL_DEDUPE_WINDOW_MS = 30_000;

/** Reports a frontend failure through the desktop file logger.
 *
 * Identical failures inside a five-second window (or a caller-supplied longer
 * one) are collapsed into one entry with a count, so a polling loop against an
 * unavailable daemon does not write a line every tick.
 */
export function logError(
  source: string,
  cause: unknown,
  context?: Record<string, unknown>,
  level: LogLevel = "error",
  dedupeWindowMs: number = DEDUPE_WINDOW_MS,
) {
  const message = errorText(cause);
  const key = `${level}:${source}:${message}`;
  const now = Date.now();
  const record = recent.get(key);
  if (record && now - record.lastLogged < dedupeWindowMs) {
    record.count += 1;
    return;
  }
  const previousCount = record?.count ?? 0;
  recent.set(key, { lastLogged: now, count: 0 });
  if (recent.size > 200) {
    for (const [entryKey, entry] of recent) {
      if (now - entry.lastLogged > Math.max(dedupeWindowMs, DEDUPE_WINDOW_MS) * 6) recent.delete(entryKey);
    }
  }
  const contextWithCount = previousCount > 0
    ? { ...(context ?? {}), suppressed_repeats: previousCount }
    : context;
  send(level, source, message, stackText(cause), contextWithCount);
}

/** Clears the dedupe memory for a source, used when a failure resolves so a
 * later recurrence is reported immediately. */
export function logResolved(source: string, operation?: string) {
  for (const key of recent.keys()) {
    if (key.includes(`:${source}:`)) recent.delete(key);
  }
  send("info", source, "recovered", undefined, operation ? { operation } : undefined);
}

/** Installs handlers for uncaught synchronous errors and unhandled promise
 * rejections, which never pass through a catch block. */
export function installGlobalErrorHandlers() {
  window.addEventListener("error", (event) => {
    logError("window.error", event.error ?? event.message, {
      filename: event.filename,
      lineno: event.lineno,
      colno: event.colno,
    });
  });
  window.addEventListener("unhandledrejection", (event) => {
    logError("window.unhandledrejection", event.reason);
  });
}
