// Argument and file validation shared by the tools.

import * as fs from "fs";
import * as path from "path";

export type ToolArgs = Record<string, unknown> | undefined;

export function requireStr(args: ToolArgs, key: string): string {
  const v = args && args[key];
  if (typeof v !== "string" || !v.trim()) {
    throw new Error(`argument "${key}" (string) is required`);
  }
  return v;
}

export function optStr(args: ToolArgs, key: string): string | undefined {
  const v = args && args[key];
  return typeof v === "string" && v ? v : undefined;
}

export function optInt(
  args: ToolArgs,
  key: string,
  dflt: number,
  min: number,
  max: number
): number {
  const v = args && args[key];
  if (typeof v !== "number" || !Number.isFinite(v)) return dflt;
  return Math.min(max, Math.max(min, Math.floor(v)));
}

export function optBool(args: ToolArgs, key: string): boolean | undefined {
  const v = args && args[key];
  return typeof v === "boolean" ? v : undefined;
}

export function requireBool(args: ToolArgs, key: string): boolean {
  const v = args && args[key];
  if (typeof v !== "boolean") {
    throw new Error(`argument "${key}" (boolean) is required`);
  }
  return v;
}

/** A required finite number (e.g. one coordinate of a location). */
export function requireNum(args: ToolArgs, key: string): number {
  const v = args && args[key];
  if (typeof v !== "number" || !Number.isFinite(v)) {
    throw new Error(`argument "${key}" (number) is required`);
  }
  return v;
}

/**
 * An optional array of non-empty strings, capped at `max` entries.
 * Returns undefined when the argument is absent or not an array.
 */
export function optStrArray(
  args: ToolArgs,
  key: string,
  max: number
): string[] | undefined {
  const v = args && args[key];
  if (!Array.isArray(v)) return undefined;
  const out = v
    .filter((x): x is string => typeof x === "string" && x.trim().length > 0)
    .map((x) => x);
  if (out.length > max) {
    throw new Error(`argument "${key}" accepts at most ${max} entries`);
  }
  return out;
}

/// Largest file fb_send_image will hand to the library (Facebook's
/// own Messenger attachment ceiling is ~25 MB).
export const MAX_UPLOAD_BYTES = 25 * 1024 * 1024;

/// Media paths must live inside BOOM_HOME when it is set (same rule
/// as the Zalo bridge) so a bot cannot exfiltrate arbitrary files.
/// The path is resolved through symlinks BEFORE the prefix check —
/// the pre-TS version compared the unresolved path, so a symlink
/// inside BOOM_HOME could point anywhere on disk and pass.
export function checkedFile(filePath: string): string {
  if (!fs.existsSync(filePath)) throw new Error(`file not found: ${filePath}`);
  const resolved = fs.realpathSync(path.resolve(filePath));
  const home = process.env.BOOM_HOME;
  if (home) {
    const homeReal = fs.realpathSync(path.resolve(home));
    if (!resolved.startsWith(homeReal + path.sep)) {
      throw new Error("file_path must resolve inside BOOM_HOME");
    }
  }
  const size = fs.statSync(resolved).size;
  if (size > MAX_UPLOAD_BYTES) {
    throw new Error(
      `file too large: ${size} bytes (limit ${MAX_UPLOAD_BYTES})`
    );
  }
  return resolved;
}
