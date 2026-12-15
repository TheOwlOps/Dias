/**
 * P2 SPIKE runner — one bounded Baileys session attempt against a given
 * multi-file auth dir. Used for runs 1/2/3 (fresh / restart / fake-registered).
 *
 * Usage:
 *   node dist/run.js --label run1 --auth-dir <dir> [--timeout-ms 35000]
 *                    [--proxy | --no-proxy] [--qr-file <path>] [--summary-file <path>]
 *
 * Every observation is printed as one JSON line on stdout (the shell
 * redirects stdout+stderr into spike/logs/<label>.log). The final line is
 * prefixed SPIKE_SUMMARY for grep-ability, and the same object is written
 * to --summary-file when given.
 */
import { createHash } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import makeWASocket, {
  useMultiFileAuthState,
  fetchLatestBaileysVersion,
  type AuthenticationCreds,
} from "@whiskeysockets/baileys";
import { HttpsProxyAgent } from "https-proxy-agent";
import pino from "pino";
import { classifyClose, statusCodeOf } from "./classify.js";

// ---------- args ----------
const args = new Map<string, string>();
let proxyFlag: boolean | undefined;
for (let i = 2; i < process.argv.length; i++) {
  const a = process.argv[i];
  if (a === "--proxy") proxyFlag = true;
  else if (a === "--no-proxy") proxyFlag = false;
  else if (a.startsWith("--")) args.set(a.slice(2), process.argv[++i] ?? "");
}
const label = args.get("label") ?? "run";
const authDir = args.get("auth-dir");
if (!authDir) {
  console.error("missing --auth-dir");
  process.exit(2);
}
const timeoutMs = Number(args.get("timeout-ms") ?? 35_000);
const connectTimeoutMs = Number(args.get("connect-timeout-ms") ?? 20_000);
const qrFile = args.get("qr-file");
const summaryFile = args.get("summary-file");
// Optional pinned WA version, e.g. --wa-version 2,3000,1043857760. When
// given, the (on this VM very slow, ~78s) fetchLatestBaileysVersion call is
// skipped entirely and the pinned version goes straight to makeWASocket.
const pinnedVersion = args
  .get("wa-version")
  ?.split(",")
  .map((n) => Number(n.trim())) as [number, number, number] | undefined;
const proxyUrl = process.env.HTTPS_PROXY ?? process.env.https_proxy ?? process.env.HTTP_PROXY;
const useProxy = proxyFlag ?? Boolean(proxyUrl);

// ---------- logging ----------
const t0 = Date.now();
function log(kind: string, data: Record<string, unknown> = {}): void {
  console.log(JSON.stringify({ t: `+${Date.now() - t0}ms`, run: label, kind, ...data }));
}
const sha256File = (p: string): string =>
  createHash("sha256").update(readFileSync(p)).digest("hex");

function keyPresence(creds: Partial<AuthenticationCreds> | undefined) {
  return {
    registered: creds?.registered ?? null,
    meId: creds?.me?.id ?? null,
    meName: (creds?.me as { name?: string } | undefined)?.name ?? null,
    noiseKey: Boolean((creds as never as { noiseKey?: { private?: unknown } })?.noiseKey?.private),
    identityKey: Boolean(
      (creds as never as { signedIdentityKey?: { private?: unknown } })?.signedIdentityKey?.private,
    ),
    signedPreKey: Boolean(
      (creds as never as { signedPreKey?: { keyId?: unknown } })?.signedPreKey?.keyId !== undefined,
    ),
    registrationId: (creds as never as { registrationId?: number })?.registrationId ?? null,
  };
}

// ---------- pre-load snapshot of what's already on disk ----------
const credsPath = join(authDir, "creds.json");
const preExists = existsSync(credsPath);
log("pre_load_disk_state", {
  authDir,
  credsJsonExists: preExists,
  credsSha256Before: preExists ? sha256File(credsPath) : null,
  credsOnDisk: preExists
    ? keyPresence(JSON.parse(readFileSync(credsPath, "utf8")) as AuthenticationCreds)
    : null,
  proxyMode: useProxy ? "https-proxy-agent" : "direct",
  proxyEnvPresent: Boolean(proxyUrl),
  nodeVersion: process.version,
});

// ---------- load auth state (this IS the restore under test) ----------
const { state, saveCreds } = await useMultiFileAuthState(authDir);
log("auth_state_loaded", { credsInMemory: keyPresence(state.creds) });

// ---------- optional explicit WA version fetch (evidence for proxy behaviour) ----------
// makeWASocket would do this internally anyway; doing it explicitly makes
// the through-proxy behaviour visible in the log instead of silent.
// NOTE (Baileys 7.x): fetchLatestBaileysVersion takes a RequestInit for the
// global fetch — there is no http.Agent slot. On this VM, Node's fetch
// honours the proxy env via NODE_USE_ENV_PROXY=1 (set in the environment).
// The WebSocket path is the one that needs the explicit agent (below).
const agent = useProxy && proxyUrl ? new HttpsProxyAgent(proxyUrl) : undefined;
let waVersion: [number, number, number] | undefined = pinnedVersion;
if (pinnedVersion) {
  log("wa_version_pinned", { version: pinnedVersion, note: "fetchLatestBaileysVersion skipped" });
} else {
  try {
    const fetched = await fetchLatestBaileysVersion({});
    waVersion = fetched.version as [number, number, number];
    log("wa_version_fetch", { ok: true, version: waVersion, isLatest: fetched.isLatest });
  } catch (err) {
    log("wa_version_fetch", {
      ok: false,
      error: err instanceof Error ? err.message : String(err),
      note: "Baileys will fall back to its bundled default version",
    });
  }
}

// ---------- socket ----------
const summary = {
  label,
  proxyMode: useProxy ? "https-proxy-agent" : "direct",
  qrEmitted: false,
  qrLength: 0,
  sawConnecting: false,
  sawOpen: false,
  closeSequence: [] as Array<Record<string, unknown>>,
  credsUpdates: 0,
  errors: [] as string[],
};
let finished = false;
let qrSeenAt = 0;

const sock = makeWASocket({
  auth: state,
  version: waVersion,
  connectTimeoutMs,
  agent,
  fetchAgent: agent,
  printQRInTerminal: false,
  markOnlineOnConnect: false,
  syncFullHistory: false,
  browser: ["Dias Spike (Baileys session-restore)", "Chrome", "1.0.0"],
  logger: pino({ level: "warn" }),
});

sock.ev.on("creds.update", async () => {
  summary.credsUpdates++;
  try {
    await saveCreds();
    log("creds_update_saved", { count: summary.credsUpdates });
  } catch (err) {
    summary.errors.push(`saveCreds: ${err instanceof Error ? err.message : String(err)}`);
    log("creds_update_save_error", { error: summary.errors[summary.errors.length - 1] });
  }
});

sock.ev.on("connection.update", (update) => {
  const { connection, qr, lastDisconnect } = update;
  if (qr) {
    summary.qrEmitted = true;
    summary.qrLength = qr.length;
    if (!qrSeenAt) {
      qrSeenAt = Date.now();
      if (qrFile) writeFileSync(qrFile, qr, "utf8");
    }
    log("connection_update", { connection: connection ?? null, qrLength: qr.length, qrSavedTo: qrFile ?? null });
    // Unregistered flow proven once the QR exists; linger briefly for any
    // immediate follow-up update, then finish.
    setTimeout(() => void finish("qr_emitted"), 3_000).unref();
  } else {
    log("connection_update", { connection: connection ?? null });
  }
  if (connection === "connecting") summary.sawConnecting = true;
  if (connection === "open") {
    summary.sawOpen = true;
    void finish("connection_open");
  }
  if (connection === "close") {
    const cls = classifyClose(lastDisconnect?.error);
    const entry = {
      statusCode: statusCodeOf(lastDisconnect?.error) ?? null,
      verdict: cls.verdict,
      reasonName: cls.reasonName,
      stateDead: cls.stateDead,
      error: lastDisconnect?.error instanceof Error ? lastDisconnect.error.message : null,
    };
    summary.closeSequence.push(entry);
    log("connection_close", entry);
    setTimeout(() => void finish("connection_closed"), 750).unref();
  }
});

async function finish(reason: string): Promise<void> {
  if (finished) return;
  finished = true;
  // post-run disk snapshot
  const postExists = existsSync(credsPath);
  const post = {
    finishReason: reason,
    ...summary,
    credsJsonExistsAfter: postExists,
    credsSha256After: postExists ? sha256File(credsPath) : null,
    credsSha256Before: preExists ? sha256File(credsPath) : null,
    credsSemanticsAfter: postExists
      ? keyPresence(JSON.parse(readFileSync(credsPath, "utf8")) as AuthenticationCreds)
      : null,
    elapsedMs: Date.now() - t0,
  };
  log("SPIKE_SUMMARY", post as unknown as Record<string, unknown>);
  if (summaryFile) writeFileSync(summaryFile, JSON.stringify(post, null, 2), "utf8");
  try {
    sock.end(undefined);
  } catch {
    /* already closed */
  }
  setTimeout(() => process.exit(0), 250).unref();
}

setTimeout(() => void finish("timeout"), timeoutMs).unref();
log("socket_created", { timeoutMs, connectTimeoutMs });
