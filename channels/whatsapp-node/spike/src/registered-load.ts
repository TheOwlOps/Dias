/**
 * P2 SPIKE — registered-state restore branch (auth layer ONLY).
 *
 * Loads an auth dir whose creds.json was edited to look paired
 * (registered:true, me:{id,name}) from the persist run's real creds, and
 * proves Baileys' restore branch consumes it as-is: registered flag and me
 * survive the load, and the identity keys / registrationId are NOT
 * regenerated. This proves state-layer restore only — it does NOT prove a
 * live session (no socket is created; the server handshake is a separate,
 * network-gated question).
 *
 * Usage:
 *   node dist/registered-load.js --dir <authDir> --expect-registration-id <n>
 *                                 --expect-me-id <jid>
 */
import { useMultiFileAuthState, type AuthenticationCreds } from "@whiskeysockets/baileys";

const args = new Map<string, string>();
for (let i = 2; i < process.argv.length; i++) {
  const a = process.argv[i];
  if (a.startsWith("--")) args.set(a.slice(2), process.argv[++i] ?? "");
}
const dir = args.get("dir");
const expectRegId = Number(args.get("expect-registration-id"));
const expectMeId = args.get("expect-me-id");
if (!dir || !expectMeId || Number.isNaN(expectRegId)) {
  console.error("usage: registered-load.js --dir <authDir> --expect-registration-id <n> --expect-me-id <jid>");
  process.exit(2);
}

const { state } = await useMultiFileAuthState(dir);
const creds = state.creds as AuthenticationCreds & {
  noiseKey?: { private?: Buffer };
  signedIdentityKey?: { private?: Buffer };
  registrationId?: number;
};
const loaded = {
  registered: creds.registered ?? null,
  meId: creds.me?.id ?? null,
  meName: (creds.me as { name?: string } | undefined)?.name ?? null,
  registrationId: creds.registrationId ?? null,
  noiseKeyPresent: Boolean(creds.noiseKey?.private),
  identityKeyPresent: Boolean(creds.signedIdentityKey?.private),
};
console.log(JSON.stringify({ dir, loaded }));

const failures: string[] = [];
const check = (cond: boolean, what: string) => {
  console.log(JSON.stringify({ check: what, ok: cond }));
  if (!cond) failures.push(what);
};
check(loaded.registered === true, "authState.creds.registered === true after load");
check(loaded.meId === expectMeId, `authState.creds.me.id === ${expectMeId}`);
check(
  loaded.registrationId === expectRegId,
  `registrationId unchanged from persist run (${expectRegId}) — identity not regenerated`,
);
check(loaded.noiseKeyPresent && loaded.identityKeyPresent, "noise/identity keys still present after load");

const verdict = failures.length === 0 ? "PASS" : "FAIL";
console.log(`REGISTERED_LOAD ${verdict}${failures.length ? ` — failed: ${failures.join("; ")}` : ""}`);
process.exit(failures.length === 0 ? 0 : 1);
