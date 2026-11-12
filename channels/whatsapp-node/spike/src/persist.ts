/**
 * P2 SPIKE — persistence round-trip proof for useMultiFileAuthState,
 * NETWORK-FREE. This is the proof run1 could not reach: run1's socket never
 * got a creds.update, so saveCreds() was never triggered by the socket and
 * nothing was persisted. Here we drive the exact store API the bridge will
 * use, explicitly:
 *
 *   --mode write  (process A): load a FRESH auth dir, await saveCreds(),
 *                 write one `session` key and one `app-state-sync-key` key
 *                 through state.keys.set, read them back, and record file
 *                 list + creds.json sha256 + semantic creds fields + an
 *                 identity-key fingerprint (sha256 of key material — the
 *                 material itself is never logged) to --meta-file.
 *   --mode read   (process B): load the SAME dir in a new process and assert
 *                 creds.json sha256, semantic fields, identity fingerprint
 *                 and both stored keys match process A's record exactly.
 *
 * Usage:
 *   node dist/persist.js --mode write --dir <authDir> --meta-file <path>
 *   node dist/persist.js --mode read  --dir <authDir> --meta-file <path>
 */
import { createHash } from "node:crypto";
import { existsSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { useMultiFileAuthState, BufferJSON, type AuthenticationCreds } from "@whiskeysockets/baileys";

// ---------- args ----------
const args = new Map<string, string>();
for (let i = 2; i < process.argv.length; i++) {
  const a = process.argv[i];
  if (a.startsWith("--")) args.set(a.slice(2), process.argv[++i] ?? "");
}
const mode = args.get("mode");
const dir = args.get("dir");
const metaFile = args.get("meta-file");
if ((mode !== "write" && mode !== "read") || !dir || !metaFile) {
  console.error("usage: persist.js --mode write|read --dir <authDir> --meta-file <path>");
  process.exit(2);
}

const SESSION_ID = "spike-session-1";
const SESSION_VALUE = { spikeMarker: "persist-proof", n: 42 };
const SYNC_KEY_ID = "spike-sync-key-1";
const SYNC_KEY_BYTES = Buffer.from("spike-key-data-0123456789abcdef", "utf8");
const SYNC_KEY_VALUE = {
  keyData: SYNC_KEY_BYTES,
  fingerprint: { rawId: 4242, currentIndex: 0, deviceIndexes: [0] },
  timestamp: 1_700_000_000,
};

const sha256Buf = (b: Buffer | string): string => createHash("sha256").update(b).digest("hex");
const sha256File = (p: string): string => sha256Buf(readFileSync(p));

type CredsLoose = AuthenticationCreds & {
  noiseKey?: { private?: Buffer };
  signedIdentityKey?: { private?: Buffer };
  registrationId?: number;
};

function semantics(creds: Partial<AuthenticationCreds>) {
  const c = creds as CredsLoose;
  return {
    registered: creds.registered ?? null,
    meId: creds.me?.id ?? null,
    meName: (creds.me as { name?: string } | undefined)?.name ?? null,
    noiseKeyPresent: Boolean(c.noiseKey?.private),
    identityKeyPresent: Boolean(c.signedIdentityKey?.private),
    signedPreKeyKeyId:
      (creds as { signedPreKey?: { keyId?: number } }).signedPreKey?.keyId ?? null,
    registrationId: c.registrationId ?? null,
  };
}

/** sha256 over the private identity material — proves equality without logging secrets. */
function identityFingerprint(creds: Partial<AuthenticationCreds>): string | null {
  const c = creds as CredsLoose;
  if (!c.noiseKey?.private || !c.signedIdentityKey?.private) return null;
  return sha256Buf(Buffer.concat([Buffer.from(c.noiseKey.private), Buffer.from(c.signedIdentityKey.private)]));
}

function syncKeyBytes(value: unknown): number[] | null {
  const kd = (value as { keyData?: unknown } | null)?.keyData;
  if (!kd) return null;
  return Array.from(Buffer.from(kd as Uint8Array));
}

const failures: string[] = [];
const check = (cond: boolean, what: string) => {
  console.log(JSON.stringify({ check: what, ok: cond }));
  if (!cond) failures.push(what);
};

const credsPath = join(dir, "creds.json");
const { state, saveCreds } = await useMultiFileAuthState(dir);

if (mode === "write") {
  console.log(JSON.stringify({ mode, dir, phase: "loaded-fresh-state", semantics: semantics(state.creds) }));

  // (a) explicit saveCreds — the call run1 never got to make via creds.update.
  await saveCreds();
  check(existsSync(credsPath), "creds.json exists after explicit saveCreds()");

  // Write one key of each flavour the bridge relies on, through state.keys.
  await state.keys.set({
    session: { [SESSION_ID]: SESSION_VALUE },
    "app-state-sync-key": { [SYNC_KEY_ID]: SYNC_KEY_VALUE },
  } as never);
  const gotSession = await state.keys.get("session", [SESSION_ID]);
  const gotSync = await state.keys.get("app-state-sync-key", [SYNC_KEY_ID]);
  check(
    JSON.stringify(gotSession[SESSION_ID]) === JSON.stringify(SESSION_VALUE),
    "session key set/get round-trips within process A",
  );
  check(
    JSON.stringify(syncKeyBytes(gotSync[SYNC_KEY_ID])) === JSON.stringify(Array.from(SYNC_KEY_BYTES)),
    "app-state-sync-key set/get round-trips within process A",
  );

  const files = readdirSync(dir).sort();
  const meta = {
    dir,
    files,
    credsSha256: sha256File(credsPath),
    semantics: semantics(state.creds),
    identityFingerprint: identityFingerprint(state.creds),
    sessionValue: SESSION_VALUE,
    syncKeyBytes: Array.from(SYNC_KEY_BYTES),
    nodeVersion: process.version,
  };
  writeFileSync(metaFile, JSON.stringify(meta, null, 2), "utf8");
  console.log(JSON.stringify({ mode, phase: "recorded", ...meta }));

  const verdict = failures.length === 0 ? "PASS" : "FAIL";
  console.log(`PERSIST_A ${verdict}${failures.length ? ` — failed: ${failures.join("; ")}` : ""}`);
  process.exit(failures.length === 0 ? 0 : 1);
} else {
  // (b) process B: fresh load of the same dir; assert equality with A's record.
  const meta = JSON.parse(readFileSync(metaFile, "utf8")) as {
    files: string[];
    credsSha256: string;
    semantics: ReturnType<typeof semantics>;
    identityFingerprint: string | null;
    sessionValue: unknown;
    syncKeyBytes: number[];
  };
  check(existsSync(credsPath), "creds.json exists on reload");
  check(sha256File(credsPath) === meta.credsSha256, "creds.json sha256 identical to process A");
  check(
    JSON.stringify(readdirSync(dir).sort()) === JSON.stringify(meta.files),
    "auth dir file list identical to process A",
  );
  const loaded = semantics(state.creds);
  console.log(JSON.stringify({ mode, phase: "loaded", semantics: loaded }));
  check(
    JSON.stringify(loaded) === JSON.stringify(meta.semantics),
    "loaded creds semantic fields identical to process A",
  );
  check(
    identityFingerprint(state.creds) === meta.identityFingerprint,
    "identity key material identical to process A (fingerprint match)",
  );
  const gotSession = await state.keys.get("session", [SESSION_ID]);
  check(
    JSON.stringify(gotSession[SESSION_ID]) === JSON.stringify(meta.sessionValue),
    "session key survives process restart",
  );
  const gotSync = await state.keys.get("app-state-sync-key", [SYNC_KEY_ID]);
  check(
    JSON.stringify(syncKeyBytes(gotSync[SYNC_KEY_ID])) === JSON.stringify(meta.syncKeyBytes),
    "app-state-sync-key survives process restart",
  );
  // BufferJSON sanity: the on-disk creds parse through the same reviver Baileys uses.
  const reparsed = JSON.parse(readFileSync(credsPath, "utf8"), BufferJSON.reviver) as AuthenticationCreds;
  check(
    semantics(reparsed).registrationId === meta.semantics.registrationId,
    "on-disk creds.json parses via BufferJSON.reviver with same registrationId",
  );

  const verdict = failures.length === 0 ? "PASS" : "FAIL";
  console.log(`PERSIST_B ${verdict}${failures.length ? ` — failed: ${failures.join("; ")}` : ""}`);
  process.exit(failures.length === 0 ? 0 : 1);
}
