#!/usr/bin/env node
// Boom browser-automation sidecar — Bot Browser v2 (pool).
//
// A persistent JSON-RPC 2.0 process over stdio (one JSON object per
// line, the hand-rolled style of channels/facebook-personal/server.js)
// spawned lazily by boom-core's browser tools
// (crates/boom-core/src/tools/browser.rs), which own its lifecycle:
// the sidecar exits when stdin closes.
//
// v1 of this sidecar drove ONE browser with ONE page shared by every
// caller. v2 is a per-bot pool built on one rule from the Bot Browser
// v2 design (~/workspace/analysis/boom/bot-browser-v2-design.md):
// OWNERSHIP IS PERMANENT, LIVENESS IS RENTED. Every bot owns a profile
// on disk at $BOOM_HOME/bots/<bot_id>/browser/ (its storage-state.json
// lives there); live Chromium resources are pooled and released when
// the bot goes idle — closing or evicting a bot never loses its
// logins, because the next context is created from the saved state.
//
// Pool shape:
//   * a small array of Chromium processes ("shards"), each hosting up
//     to 6 BrowserContexts; one context per bot; one page per context.
//     Shards launch lazily and close when they hold no contexts.
//   * tiers: hot = has an open page, warm = context alive, page
//     closed, cold = nothing live, state on disk only. A periodic
//     sweep cools idle bots (hot -> warm after BOOM_BROWSER_HOT_IDLE_MS,
//     warm -> cold after BOOM_BROWSER_WARM_IDLE_MS), and `open`
//     enforces the caps by cooling/evicting the LRU *other* bot — the
//     requester is most-recently-used by definition, never its own
//     victim. Caps default from total RAM (<=9GB: hot 2 / warm 6;
//     <=17GB: hot 4 / warm 12; else hot 8 / warm 24).
//
// Persistence coverage (honest limit): Playwright storageState covers
// cookies + localStorage — the login state of most sites. IndexedDB
// and service-worker state are NOT captured; full persistent-context
// profiles are a later step.
//
// Methods (every method takes an optional bot_id, default "default"):
//   open     {bot_id?, url}               navigate, then snapshot
//   snapshot {bot_id?}                    {title, url, text, elements[]}
//   click    {bot_id?, ref}               click a snapshot ref, then snapshot
//   type     {bot_id?, ref, text, submit} fill a field, then snapshot
//            {bot_id?, fields: [{ref, text}…], submit} batch-fill up
//            to 12 fields in one call (per-field results ride on the
//            returned snapshot's `fields`); selects resolve by label,
//            then value, then numeric index (selectOption)
//   close    {bot_id?}                    cool the bot fully (profile kept)
//   status   {}                           pool observability payload
//
// v2 (live view + takeover) methods:
//   view_start  {bot_id?}                 start a CDP screencast of the
//                                         bot's page; frames arrive as
//                                         stdio notifications:
//                                         {"jsonrpc":"2.0","method":"frame",
//                                          "params":{bot_id, jpeg_base64,
//                                          width, height}}
//   view_stop   {bot_id?}                 stop the screencast
//   input       {bot_id?, kind, ...}      human input on the viewed page:
//                                         kind "mouse" {action: down|up|
//                                         move|wheel, x, y, button?,
//                                         deltaX?, deltaY?} or kind "key"
//                                         {key, text?}, via CDP Input.*
//   control_set {bot_id?, held}           action barrier: while held, the
//                                         BOT methods open/click/type are
//                                         REFUSED with CONTROL_HELD (never
//                                         queued) — one driver at a time.
//                                         Releasing control also clears
//                                         any help request (release
//                                         implies resolved).
//   help_set    {bot_id?, reason|null}    set/clear a help request (the
//                                         bot is stuck: 2FA, login wall);
//                                         surfaced in `status`.
//   fill_login  {bot_id?, username, password}
//                                         fill the page's login form.
//                                         SECRECY RULE: the credential
//                                         values are never logged, never
//                                         echoed into results, snapshots
//                                         or status (snapshots omit
//                                         password-field values entirely).
//
// Downloads are intercepted per context: each event re-reads
// $BOOM_HOME/browser-permissions.json. Policy mirrors boom-core's
// contract in tools/browser.rs: a missing file or missing "download"
// key allows the download, "download":"deny" cancels it, and a file
// that exists but is not valid JSON denies gated actions rather
// than silently allowing. Allowed downloads save into
// $BOOM_HOME/bots/<bot_id>/downloads/ subject to quotas
// (BOOM_BROWSER_DOWNLOAD_MAX_FILE_MB / _MAX_TOTAL_MB / _MAX_FILES).
// Outcomes — saved, denied, failed, quota_exceeded — are recorded
// and surfaced as `downloads` in `status`.
//
// Requests still serialize on one queue, but every call has a
// deadline (BOOM_BROWSER_CALL_TIMEOUT_MS): a wedged call fails with
// CALL_TIMEOUT, its bot is recycled, and the queue moves on.
// Shutdown is deadline-bounded (BOOM_BROWSER_SHUTDOWN_TIMEOUT_MS)
// and force-kills shard roots, so a wedged call cannot hang exit.
//
// Shard launch note: Chromium sandbox flags (--no-sandbox /
// --disable-setuid-sandbox) are only added when running as root or
// when BOOM_BROWSER_NO_SANDBOX=1 — on a normal desktop account the
// Chromium sandbox stays ON.
//
// v3 (memory hardening): shard processes are spawned DIRECTLY (exact
// root PID known) and attached with chromium.connectOverCDP —
// playwright's launch() does not expose the browser PID, and without
// a PID there is no honest memory accounting. The sweep measures
// each shard's process-tree RSS (one process-table read per sweep:
// /proc on Linux, `ps` on macOS, a CIM query on Windows; where
// measurement is unavailable the watchdog stays inert and status
// reports rss_mb: null — it never guesses). Caps bound the NUMBER of
// live bots and idleness reclaims idle memory, but a pathological
// page or slow Chromium growth inside a long-lived shard is only
// bounded by actually measuring it: a shard over its RSS cap
// (BOOM_BROWSER_SHARD_RSS_CAP_MB, default 600 PER HOSTED BOT — a
// shard serving N bots may use N times that), a pool over its
// budget (BOOM_BROWSER_POOL_RSS_BUDGET_MB, default 25% of RAM,
// floor 800MB), or a shard older than BOOM_BROWSER_SHARD_MAX_AGE_MS
// (default 2h) with no hot bots gets RECYCLED — bot state saved
// first, process tree killed, shard dropped; bots reopen lazily
// from profile + last URL, so a recycle is invisible except a page
// reload. A shard hosting a bot a human is driving (control held)
// or watching (active view) is never recycled. At most one shard is
// recycled per sweep. Status carries per-shard details (pid, rss_mb,
// age, bots), the pool RSS + budget, and the recycle counters.
//
// Snapshot refs (e1, e2, ...) are assigned per snapshot and the live
// element handles are stored page-side on window.__boomRefs, so a ref
// stays valid until the next snapshot or navigation — per bot, since
// each bot has its own page.
//
// Errors are JSON-RPC error objects: {code, message, data:{code}}
// where data.code is a stable machine string the Rust side maps to
// honest tool errors: CHROMIUM_NOT_FOUND, NO_PAGE, BAD_REF,
// BAD_TARGET, NAV_FAILED, INVALID_PARAMS, INTERNAL, CONTROL_HELD
// (rpc code -32001, while a human holds the bot's wheel),
// NO_SUCH_OPTION (type on a <select> matched no option; the message
// lists the real options), and NO_LOGIN_FORM (fill_login found no
// login form on the page).

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import net from "node:net";
import dns from "node:dns";
import http from "node:http";
import readline from "node:readline";
import { createHash } from "node:crypto";
import { spawn as spawnChild, execFile } from "node:child_process";
import { chromium } from "playwright-core";

const MAX_TEXT_CHARS = 8000;
const MAX_ELEMENTS = 200;
const MAX_BATCH_FIELDS = 12;
const MAX_SNAPSHOT_OPTIONS = 20;
const NAV_TIMEOUT_MS = envInt("BOOM_BROWSER_NAV_TIMEOUT_MS", 60_000);
const MAX_CONTEXTS_PER_SHARD = 6;
const SAVE_DEBOUNCE_MS = 2_000;
const MAX_BOT_ID_CHARS = 128;
const MAX_TRACKED_URLS = 512;
// Per-call deadline: boom-core's RPC timeout is 90s; the longest
// legitimate call is open() (NAV_TIMEOUT_MS 60s + settle + snapshot);
// 75s clears that with headroom and fails a wedged call before core
// gives up.
const CALL_TIMEOUT_MS = envInt("BOOM_BROWSER_CALL_TIMEOUT_MS", 75_000);
const OP_TIMEOUT_MS = envInt("BOOM_BROWSER_OP_TIMEOUT_MS", 15_000);
const SHUTDOWN_TIMEOUT_MS = envInt("BOOM_BROWSER_SHUTDOWN_TIMEOUT_MS", 5_000);
// Download quotas: 25MB aligns with the project's other attachment caps.
const DOWNLOAD_MAX_FILE_BYTES = envInt("BOOM_BROWSER_DOWNLOAD_MAX_FILE_MB", 25) * 2 ** 20;
const DOWNLOAD_MAX_TOTAL_BYTES = envInt("BOOM_BROWSER_DOWNLOAD_MAX_TOTAL_MB", 250) * 2 ** 20;
const DOWNLOAD_MAX_FILES = envInt("BOOM_BROWSER_DOWNLOAD_MAX_FILES", 50);
const DOWNLOAD_SAVE_TIMEOUT_MS = envInt("BOOM_BROWSER_DOWNLOAD_SAVE_TIMEOUT_MS", 120_000);

function envInt(name, fallback) {
  const n = Number.parseInt(process.env[name] ?? "", 10);
  return Number.isFinite(n) && n > 0 ? n : fallback;
}

// Pool caps: how many bots may be hot (page open) / warm (context
// alive) at once. Derived from total RAM unless the operator (or the
// Rust manager passing its env through) overrides them.
function deriveCaps() {
  const gb = os.totalmem() / 2 ** 30;
  let hot = 8;
  let warm = 24;
  if (gb <= 9) {
    hot = 2;
    warm = 6;
  } else if (gb <= 17) {
    hot = 4;
    warm = 12;
  }
  hot = envInt("BOOM_BROWSER_HOT_CAP", hot);
  warm = envInt("BOOM_BROWSER_WARM_CAP", warm);
  if (warm < hot) warm = hot;
  return { hot, warm };
}
const CAPS = deriveCaps();
const HOT_IDLE_MS = envInt("BOOM_BROWSER_HOT_IDLE_MS", 2 * 60_000);
const WARM_IDLE_MS = envInt("BOOM_BROWSER_WARM_IDLE_MS", 5 * 60_000);
const SWEEP_MS = envInt("BOOM_BROWSER_SWEEP_MS", 20_000);

// Watchdog knobs. The recycle decisions themselves are pure
// functions (planRecycle below) over per-sweep measurements.
const SHARD_RSS_CAP_MB = envInt("BOOM_BROWSER_SHARD_RSS_CAP_MB", 600);
const POOL_RSS_BUDGET_MB = envInt(
  "BOOM_BROWSER_POOL_RSS_BUDGET_MB",
  Math.max(800, Math.floor((os.totalmem() / 2 ** 20) * 0.25))
);
const SHARD_MAX_AGE_MS = envInt("BOOM_BROWSER_SHARD_MAX_AGE_MS", 2 * 60 * 60_000);

const sleepMs = (ms) => new Promise((r) => setTimeout(r, ms));

function withDeadline(promise, ms, label, dataCode) {
  // Ensure the losing promise's later rejection can't crash the process.
  Promise.resolve(promise).catch(() => {});
  let timer = null;
  const timeout = new Promise((_, reject) => {
    timer = setTimeout(() => {
      reject(new RpcError(-32000, dataCode, `${label} did not complete within ${ms}ms`));
    }, ms);
    if (timer.unref) timer.unref();
  });
  return Promise.race([promise, timeout]).finally(() => clearTimeout(timer));
}

class RpcError extends Error {
  constructor(rpcCode, dataCode, message) {
    super(message);
    this.rpcCode = rpcCode;
    this.dataCode = dataCode;
  }
}
const invalidParams = (m) => new RpcError(-32602, "INVALID_PARAMS", m);
const internal = (m) => new RpcError(-32000, "INTERNAL", m);

// ---------------------------------------------------------------------------
// Egress proxy relay (pattern from channels/facebook-personal/login-browser.js)
//
// Some egress proxies demand PREEMPTIVE Basic auth on CONNECT (the curl
// style). Chromium only answers 407 challenges, so its tunnels die with
// ERR_TUNNEL_CONNECTION_FAILED. This relay accepts plain CONNECTs from
// the local Chromium and re-issues them upstream with the
// Proxy-Authorization header attached from the start. One relay serves
// every shard (the egress proxy env applies process-wide).
// ---------------------------------------------------------------------------
async function startAuthRelay(proxyUrl) {
  const u = new URL(proxyUrl);
  const upstreamHost = await dns.promises
    .lookup(u.hostname, { family: 4 })
    .then((r) => r.address, () => u.hostname);
  const upstreamPort = Number(u.port || 3128);
  const auth =
    "Basic " +
    Buffer.from(
      `${decodeURIComponent(u.username || "")}:${decodeURIComponent(u.password || "")}`
    ).toString("base64");
  const server = http.createServer((req, res) => {
    res.writeHead(501);
    res.end();
  });
  server.on("connect", (req, clientSocket, head) => {
    const target = req.url;
    const upstream = net.connect(upstreamPort, upstreamHost, () => {
      upstream.write(
        `CONNECT ${target} HTTP/1.1\r\nHost: ${target}\r\n` +
          `Proxy-Authorization: ${auth}\r\nProxy-Connection: keep-alive\r\n\r\n`
      );
      if (head && head.length) upstream.write(head);
    });
    let buf = Buffer.alloc(0);
    const onData = (chunk) => {
      buf = Buffer.concat([buf, chunk]);
      const idx = buf.indexOf("\r\n\r\n");
      if (idx === -1) return;
      upstream.off("data", onData);
      const statusLine = buf.slice(0, buf.indexOf("\r\n")).toString("latin1");
      const rest = buf.slice(idx + 4);
      if (/ 200 /.test(statusLine)) {
        clientSocket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
        if (rest.length) clientSocket.write(rest);
        upstream.pipe(clientSocket);
        clientSocket.pipe(upstream);
      } else {
        clientSocket.write("HTTP/1.1 502 Bad Gateway\r\n\r\n");
        clientSocket.destroy();
        upstream.destroy();
      }
    };
    upstream.on("data", onData);
    upstream.on("error", () => clientSocket.destroy());
    clientSocket.on("error", () => upstream.destroy());
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return { port: server.address().port, close: () => server.close() };
}

// ---------------------------------------------------------------------------
// Env proxy: when http_proxy/https_proxy is set, Chromium must go
// through it. With credentials in the URL the auth relay above is
// required; without credentials Chromium talks to the proxy directly.
// Resolved once and shared by every shard.
// ---------------------------------------------------------------------------
let proxyOptPromise = null;
let sharedRelay = null;
function getProxyOption() {
  if (!proxyOptPromise) {
    proxyOptPromise = (async () => {
      // Boom core hands the sidecar a ready-to-use proxy in
      // BOOM_EGRESS_PROXY: either the upstream URL (no credentials)
      // or the core's own credential-free local CONNECT relay
      // (when the upstream needs preemptive auth). It always wins
      // over the raw env vars — it is the same egress, resolved by
      // the core from env AND from Boom's own settings file, which
      // a GUI-launched app has no shell env to inherit from.
      const boomEgress = (process.env.BOOM_EGRESS_PROXY || "").trim();
      if (boomEgress) {
        try {
          const u = new URL(boomEgress);
          return { server: `${u.protocol}//${u.host}` };
        } catch {
          // fall through to the env path below
        }
      }
      const raw =
        process.env.https_proxy ||
        process.env.HTTPS_PROXY ||
        process.env.http_proxy ||
        process.env.HTTP_PROXY ||
        "";
      if (!raw) return null;
      let u;
      try {
        u = new URL(raw);
      } catch {
        return null;
      }
      if (u.username || u.password) {
        const relay = await startAuthRelay(raw);
        sharedRelay = relay;
        return { server: `http://127.0.0.1:${relay.port}` };
      }
      return { server: `${u.protocol}//${u.host}` };
    })();
  }
  return proxyOptPromise;
}

// ---------------------------------------------------------------------------
// Chromium executable resolution:
//   1. $BOOM_CHROMIUM_PATH
//   2. Playwright browser cache (~/.cache/ms-playwright on Linux,
//      ~/Library/Caches/ms-playwright on macOS,
//      %LOCALAPPDATA%\ms-playwright on Windows) — headless-shell builds
//      FIRST (no live view exists yet, and the shell is ~30-40%
//      lighter than full Chromium), then full chromium-* builds
//   3. Common system Chrome/Chromium installs
// Returns null when nothing exists (the caller then lets playwright
// try its own default resolution before reporting CHROMIUM_NOT_FOUND).
// ---------------------------------------------------------------------------
function playwrightCacheDir() {
  if (process.platform === "win32") {
    const local = process.env.LOCALAPPDATA || path.join(os.homedir(), "AppData", "Local");
    return path.join(local, "ms-playwright");
  }
  if (process.platform === "darwin") {
    return path.join(os.homedir(), "Library", "Caches", "ms-playwright");
  }
  return path.join(os.homedir(), ".cache", "ms-playwright");
}

function shellRelativeBinaries() {
  // Inside a chromium_headless_shell-<rev> build dir.
  if (process.platform === "win32") {
    return [
      path.join("chrome-headless-shell-win64", "chrome-headless-shell.exe"),
      path.join("chrome-win", "headless_shell.exe"),
    ];
  }
  if (process.platform === "darwin") {
    return [
      path.join("chrome-headless-shell-mac", "chrome-headless-shell"),
      path.join("chrome-mac", "headless_shell"),
    ];
  }
  return [
    path.join("chrome-headless-shell-linux64", "chrome-headless-shell"),
    path.join("chrome-linux", "headless_shell"),
    path.join("chrome-linux64", "headless_shell"),
  ];
}

function fullRelativeBinaries() {
  // Inside a chromium-<rev> build dir.
  if (process.platform === "win32") {
    return [
      path.join("chrome-win64", "chrome.exe"),
      path.join("chrome-win", "chrome.exe"),
    ];
  }
  if (process.platform === "darwin") {
    return [
      path.join("chrome-mac", "Chromium.app", "Contents", "MacOS", "Chromium"),
    ];
  }
  return [
    path.join("chrome-linux64", "chrome"),
    path.join("chrome-linux", "chrome"),
  ];
}

function systemChromeCandidates() {
  if (process.platform === "win32") {
    const pf = process.env.ProgramFiles || "C:\\Program Files";
    const pf86 = process.env["ProgramFiles(x86)"] || "C:\\Program Files (x86)";
    const local = process.env.LOCALAPPDATA || "";
    return [
      path.join(pf, "Google", "Chrome", "Application", "chrome.exe"),
      path.join(pf86, "Google", "Chrome", "Application", "chrome.exe"),
      path.join(local, "Google", "Chrome", "Application", "chrome.exe"),
      path.join(pf, "Microsoft", "Edge", "Application", "msedge.exe"),
      path.join(pf86, "Microsoft", "Edge", "Application", "msedge.exe"),
      path.join(pf, "Chromium", "Application", "chrome.exe"),
    ];
  }
  if (process.platform === "darwin") {
    return [
      "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
      "/Applications/Chromium.app/Contents/MacOS/Chromium",
      path.join(os.homedir(), "Applications", "Google Chrome.app", "Contents", "MacOS", "Google Chrome"),
    ];
  }
  return [
    "/usr/bin/google-chrome",
    "/usr/bin/google-chrome-stable",
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
    "/snap/bin/chromium",
  ];
}

function findChromium() {
  const envPath = process.env.BOOM_CHROMIUM_PATH;
  if (envPath && fs.existsSync(envPath)) return envPath;
  const cache = playwrightCacheDir();
  let entries = [];
  try {
    entries = fs.readdirSync(cache);
  } catch {
    // No cache dir — fall through to system installs.
  }
  const rev = (s) => Number(s.split("-").pop()) || 0;
  const shells = entries
    .filter((d) => /^chromium_headless_shell-\d+$/.test(d))
    .sort((a, b) => rev(b) - rev(a));
  for (const build of shells) {
    for (const rel of shellRelativeBinaries()) {
      const candidate = path.join(cache, build, rel);
      if (fs.existsSync(candidate)) return candidate;
    }
  }
  const fulls = entries
    .filter((d) => /^chromium-\d+$/.test(d))
    .sort((a, b) => rev(b) - rev(a));
  for (const build of fulls) {
    for (const rel of fullRelativeBinaries()) {
      const candidate = path.join(cache, build, rel);
      if (fs.existsSync(candidate)) return candidate;
    }
  }
  for (const candidate of systemChromeCandidates()) {
    if (fs.existsSync(candidate)) return candidate;
  }
  return null;
}

// ---------------------------------------------------------------------------
// Per-bot profiles on disk. BOOM_HOME resolution matches the Rust
// side's boom_home_dir(): $BOOM_HOME, else ~/.boom.
// ---------------------------------------------------------------------------
function boomHome() {
  const h = (process.env.BOOM_HOME || "").trim();
  return h || path.join(os.homedir(), ".boom");
}

// Bot ids are model-supplied free text; they must never become a path
// traversal. Ids that are already filename-safe keep their name (so a
// human can find a bot's profile); anything else is sanitized and
// suffixed with a short hash so two different ids never share a dir.
function sanitizeBotIdParts(botId) {
  const cleaned = botId.replace(/[^A-Za-z0-9._-]+/g, "_").replace(/^\.+/, "");
  if (cleaned && cleaned === botId) return { name: cleaned, verbatim: true };
  const hash = createHash("sha1").update(botId).digest("hex").slice(0, 8);
  return { name: cleaned ? `${cleaned}-${hash}` : `bot-${hash}`, verbatim: false };
}

function botDir(botId) {
  const { name, verbatim } = sanitizeBotIdParts(botId);
  // Verbatim ids keep bots/<id>/. Sanitised ids live under .sanitized/ —
  // a leading-dot directory a verbatim id can never produce (leading
  // dots are stripped during sanitisation, and a verbatim id must equal
  // its cleaned form) — so a crafted id like "a/b" can never collide
  // with the literal safe id "a_b-<hash of a/b>" and inherit its profile.
  // Pre-fix sanitised profiles under bots/<cleaned>-<hash>/ are orphaned
  // by this move (affected bots log in once more); real Boom bot ids are
  // filename-safe and unaffected.
  return verbatim
    ? path.join(boomHome(), "bots", name)
    : path.join(boomHome(), "bots", ".sanitized", name);
}

function profileDir(botId) {
  return path.join(botDir(botId), "browser");
}
function stateFile(botId) {
  return path.join(profileDir(botId), "storage-state.json");
}

// ---------------------------------------------------------------------------
// Pool state. `bots` tracks LIVE bots only (hot/warm); a cold bot has
// no entry — its profile persists on disk. `lastUrls` survives cooling
// for the life of the process so a rehydrated bot reopens where it was.
// ---------------------------------------------------------------------------
const shards = []; // { browser, botIds: Set<botId>, pid, proc, userDataDir, startedAt, rssMb }
// Every spawned Chromium root process, from spawn until exit —
// including shards still launching and shards whose destroyShard is
// in flight. The hard-kill sweeps (shutdown, the process "exit"
// hook) consult THIS set, not `shards`: a shard leaves `shards` the
// moment its teardown starts, which is exactly when it most needs
// killing, and a still-launching shard is not in `shards` at all.
const shardRootProcs = new Set();
let shardSeq = 0;
const recycleStats = { total: 0, last_at_ms: null, last_reason: null };
let lastPoolRssMb = null; // pool tree RSS at the last measured sweep
const bots = new Map(); // botId -> { shard, context, page|null, usedAt, cdp, cdpPage, viewing }
const lastUrls = new Map(); // botId -> last known http(s) URL
const saveTimers = new Map(); // botId -> debounce Timeout

function noteLastUrl(botId, url) {
  lastUrls.set(botId, url);
  if (lastUrls.size <= MAX_TRACKED_URLS) return;
  for (const id of lastUrls.keys()) {
    if (lastUrls.size <= MAX_TRACKED_URLS) break;
    if (!bots.has(id)) lastUrls.delete(id);
  }
}

// v2 state that must survive a bot cooling (its live entry is deleted
// on cold), so it lives in its own maps, keyed by bot id:
//   controlHeld  — the action barrier: a human is driving this bot.
//   helpRequests — the bot asked for help ({reason, since_ms}).
// Download outcomes are pool-wide observability, newest last, capped.
const controlHeld = new Map(); // botId -> true
const helpRequests = new Map(); // botId -> { reason, since_ms }
const downloadRecords = []; // { bot_id, filename, url, state, path? }
const MAX_DOWNLOAD_RECORDS = 20;

function pageOpen(b) {
  return Boolean(b && b.page && !b.page.isClosed());
}
function tierOf(b) {
  return pageOpen(b) ? "hot" : "warm";
}
function safeUrl(page) {
  try {
    const u = page.url();
    return typeof u === "string" ? u : null;
  } catch {
    return null;
  }
}

// A live entry whose browser died underneath it is dropped lazily;
// the next ensure recreates it from the on-disk state.
function liveBot(botId) {
  const b = bots.get(botId);
  if (!b) return null;
  if (!b.shard.browser.isConnected()) {
    b.shard.botIds.delete(botId);
    bots.delete(botId);
    return null;
  }
  return b;
}

// ---------------------------------------------------------------------------
// Process-table measurement (the watchdog's eyes). One read per sweep
// serves every shard: pid -> { ppid, rssKb }. Returns null when the
// platform's table cannot be read — the watchdog then stays inert
// and status reports rss_mb: null. It never guesses.
// ---------------------------------------------------------------------------
async function readProcessTable() {
  try {
    if (process.platform === "linux") {
      const table = new Map();
      for (const name of await fs.promises.readdir("/proc")) {
        if (!/^\d+$/.test(name)) continue;
        const pid = Number(name);
        try {
          const stat = await fs.promises.readFile(`/proc/${pid}/stat`, "utf8");
          // comm (field 2) may contain spaces/parens: fields after
          // the LAST ')' are state, ppid, ... in order.
          const rest = stat.slice(stat.lastIndexOf(")") + 2).split(" ");
          const ppid = Number(rest[1]);
          const status = await fs.promises.readFile(`/proc/${pid}/status`, "utf8");
          const m = /^VmRSS:\s+(\d+)\s*kB/m.exec(status);
          table.set(pid, { ppid, rssKb: m ? Number(m[1]) : 0 });
        } catch {
          // The process exited mid-read; skip it.
        }
      }
      return table;
    }
    if (process.platform === "darwin") {
      const out = await new Promise((resolve, reject) => {
        execFile("ps", ["-axo", "pid=,ppid=,rss="], { maxBuffer: 16 * 2 ** 20, timeout: 10_000 }, (e, stdout) =>
          e ? reject(e) : resolve(stdout)
        );
      });
      const table = new Map();
      for (const line of String(out).split("\n")) {
        const parts = line.trim().split(/\s+/);
        if (parts.length !== 3) continue;
        const [pid, ppid, rss] = parts.map(Number);
        if (Number.isFinite(pid)) table.set(pid, { ppid, rssKb: rss || 0 });
      }
      return table;
    }
    if (process.platform === "win32") {
      const out = await new Promise((resolve, reject) => {
        execFile(
          "powershell.exe",
          [
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Get-CimInstance Win32_Process | Select-Object ProcessId,ParentProcessId,WorkingSetSize | ConvertTo-Json -Compress",
          ],
          { maxBuffer: 32 * 2 ** 20, timeout: 10_000 },
          (e, stdout) => (e ? reject(e) : resolve(stdout))
        );
      });
      const parsed = JSON.parse(String(out));
      const rows = Array.isArray(parsed) ? parsed : [parsed];
      const table = new Map();
      for (const r of rows) {
        const pid = Number(r && r.ProcessId);
        if (!Number.isFinite(pid)) continue;
        table.set(pid, {
          ppid: Number(r.ParentProcessId) || 0,
          rssKb: Math.round((Number(r.WorkingSetSize) || 0) / 1024),
        });
      }
      return table;
    }
  } catch {
    return null;
  }
  return null;
}

// Descendant pids of rootPid (root included), from a table snapshot.
function subtreePids(table, rootPid) {
  const children = new Map();
  for (const [pid, info] of table) {
    const list = children.get(info.ppid);
    if (list) list.push(pid);
    else children.set(info.ppid, [pid]);
  }
  const out = [];
  const stack = [rootPid];
  while (stack.length) {
    const pid = stack.pop();
    out.push(pid);
    for (const c of children.get(pid) || []) stack.push(c);
  }
  return out;
}

// Total RSS (MB, 1 decimal) of rootPid's process tree; null when the
// root is absent from the table (it already exited — no measurement,
// not zero).
function subtreeRssMb(table, rootPid) {
  if (!table.has(rootPid)) return null;
  let kb = 0;
  for (const pid of subtreePids(table, rootPid)) {
    const info = table.get(pid);
    if (info) kb += info.rssKb;
  }
  return Math.round((kb / 1024) * 10) / 10;
}

// The watchdog decision, pure like the eviction helpers: given
// per-shard measurements, pick AT MOST ONE shard to recycle this
// sweep (plus the reason), or null. Priority: a shard over its own
// RSS cap (fattest first) -> the pool over budget (fattest shard)
// -> an over-age shard with no hot bots (oldest). Protected shards
// (a human is driving or watching one of their bots) are invisible
// to every rule.
function planRecycle(infos, cfg) {
  const open = infos.filter((i) => !i.protected);
  // The shard cap is a PER-BOT allowance, not a flat per-process
  // one: a shard hosts up to MAX_CONTEXTS_PER_SHARD bots, and two
  // healthy contexts legitimately exceed a single bot's cap (two
  // bots measured ~630 MB against the 600 MB default — the flat cap
  // recycled the whole shard and cooled BOTH bots for normal use).
  // The pool budget below still bounds the aggregate.
  const over = open.filter(
    (i) =>
      i.rssMb != null &&
      i.rssMb > cfg.shardCapMb * Math.max(1, i.botCount ?? 1),
  );
  if (over.length) {
    return { info: over.reduce((a, b) => (b.rssMb > a.rssMb ? b : a)), reason: "shard_rss_cap" };
  }
  const total = infos.reduce((n, i) => n + (i.rssMb || 0), 0);
  if (total > cfg.poolBudgetMb) {
    const fat = open.filter((i) => i.rssMb != null);
    if (fat.length) {
      return { info: fat.reduce((a, b) => (b.rssMb > a.rssMb ? b : a)), reason: "pool_rss_budget" };
    }
  }
  const stale = open.filter((i) => i.ageMs > cfg.maxAgeMs && i.hotCount === 0);
  if (stale.length) {
    return { info: stale.reduce((a, b) => (b.ageMs > a.ageMs ? b : a)), reason: "shard_max_age" };
  }
  return null;
}

function processAlive(pid) {
  if (!pid) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    return Boolean(e && e.code === "EPERM");
  }
}

// Kill a whole process tree (used for recycles and teardown when the
// browser does not exit on its own: browser.close() on a CDP-attached
// browser only disconnects — the spawned process keeps running).
async function killProcessTree(rootPid) {
  if (!rootPid) return;
  if (process.platform === "win32") {
    await new Promise((resolve) => {
      execFile("taskkill", ["/PID", String(rootPid), "/T", "/F"], () => resolve());
    });
    return;
  }
  const table = await readProcessTable();
  const pids = table ? subtreePids(table, rootPid) : [rootPid];
  for (const pid of pids) {
    try {
      process.kill(pid, "SIGTERM");
    } catch {}
  }
  await sleepMs(1_200);
  for (const pid of pids) {
    if (processAlive(pid)) {
      try {
        process.kill(pid, "SIGKILL");
      } catch {}
    }
  }
}

// ---------------------------------------------------------------------------
// Shard lifecycle. Shards are spawned directly (not via
// chromium.launch) so the pool owns an exact root PID + kill handle;
// Playwright then attaches over CDP. Chromium writes the chosen
// debugging port to <user-data-dir>/DevToolsActivePort (spawned with
// --remote-debugging-port=0), which is what connectOverCDP dials.
// The user-data-dir is pool scratch under $BOOM_HOME/browser-pool/
// (claimed at startup below via claimPoolScratchDir — a live owner
// keeps its dir, a second instance uses a per-instance dir) — bot
// identity lives in the per-bot storageState profiles; bots always
// get fresh isolated contexts, never the browser's default context.
// ---------------------------------------------------------------------------
function poolScratchDir() {
  return POOL_SCRATCH_DIR;
}

async function launchShard() {
  const executablePath = findChromium();
  if (!executablePath) {
    throw new RpcError(
      -32001,
      "CHROMIUM_NOT_FOUND",
      "could not launch a Chromium/Chrome executable " +
        `(looked at BOOM_CHROMIUM_PATH, the Playwright cache at ${playwrightCacheDir()}, ` +
        "and system Chrome/Chromium installs)"
    );
  }
  const isShell = /headless/i.test(executablePath);
  const userDataDir = path.join(poolScratchDir(), `shard-${++shardSeq}`);
  fs.mkdirSync(userDataDir, { recursive: true });
  // On a normal desktop account the Chromium sandbox stays ON; it is
  // dropped only where Chromium cannot run with it (root) or the
  // operator explicitly opted in.
  const runningAsRoot = typeof process.getuid === "function" && process.getuid() === 0;
  const sandboxDisabled = process.env.BOOM_BROWSER_NO_SANDBOX === "1" || runningAsRoot;
  const args = [
    "--disable-dev-shm-usage",
    "--no-first-run",
    "--mute-audio",
    "--window-size=1280,900",
    `--user-data-dir=${userDataDir}`,
    "--remote-debugging-port=0",
  ];
  if (sandboxDisabled) {
    args.push("--no-sandbox", "--disable-setuid-sandbox");
    console.error(
      `browser: Chromium sandbox disabled (${runningAsRoot ? "running as root — root cannot run Chromium's sandbox" : "BOOM_BROWSER_NO_SANDBOX=1 explicit opt-in"})`
    );
  }
  // The headless-shell binary is headless-only; a full Chromium
  // needs the flag.
  if (!isShell) args.push("--headless=new");
  const proxyOpt = await getProxyOption();
  if (proxyOpt && proxyOpt.server) {
    // The egress-proxy case: the auth relay (or the plain proxy)
    // becomes a spawn flag, and cert acceptance moves to the flag
    // too (contexts keep ignoreHTTPSErrors as before).
    args.push(`--proxy-server=${proxyOpt.server}`, "--ignore-certificate-errors");
  }
  args.push("about:blank");
  const proc = spawnChild(executablePath, args, {
    stdio: ["ignore", "ignore", "pipe"],
    windowsHide: true,
  });
  // Chromium's stderr is drained and discarded: Playwright's launch
  // path kept it out of the sidecar's stderr too (only the sidecar's
  // own log lines belong there).
  if (proc.stderr) proc.stderr.on("data", () => {});
  const fail = (detail) => {
    try {
      proc.kill("SIGKILL");
    } catch {}
    try {
      fs.rmSync(userDataDir, { recursive: true, force: true });
    } catch {}
    return new RpcError(
      -32001,
      "CHROMIUM_NOT_FOUND",
      `could not launch a Chromium/Chrome executable (${executablePath}): ${detail}`
    );
  };
  shardRootProcs.add(proc);
  proc.once("exit", () => {
    shardRootProcs.delete(proc);
  });
  let exited = false;
  proc.once("exit", () => {
    exited = true;
  });
  proc.on("error", () => {
    exited = true;
  });
  let port = 0;
  const portDeadline = Date.now() + 20_000;
  while (!port && Date.now() < portDeadline) {
    if (exited) throw fail("the process exited before opening its DevTools port");
    try {
      const content = fs.readFileSync(path.join(userDataDir, "DevToolsActivePort"), "utf8");
      port = Number(content.split("\n")[0]) || 0;
    } catch {
      await sleepMs(100);
    }
  }
  if (!port) throw fail("timed out waiting for DevToolsActivePort");
  let browser;
  try {
    browser = await chromium.connectOverCDP(`http://127.0.0.1:${port}`, { timeout: 20_000 });
  } catch (e) {
    throw fail(`CDP attach failed: ${String(e).slice(0, 300)}`);
  }
  const shard = {
    browser,
    botIds: new Set(),
    pid: proc.pid || null,
    proc,
    userDataDir,
    startedAt: Date.now(),
    rssMb: null,
  };
  shards.push(shard);
  return shard;
}

async function pickShard() {
  for (const s of [...shards]) {
    if (!s.browser.isConnected() || (s.proc && s.proc.exitCode !== null)) {
      await destroyShard(s);
    }
  }
  for (const s of shards) {
    if (s.botIds.size < MAX_CONTEXTS_PER_SHARD) return s;
  }
  return launchShard();
}

// Full teardown of one shard: detach/close the browser, kill the
// process tree if it lingers (a CDP browser.close() only
// disconnects), and drop the scratch profile dir.
async function destroyShard(shard) {
  const i = shards.indexOf(shard);
  if (i !== -1) shards.splice(i, 1);
  try {
    await withDeadline(shard.browser.close(), OP_TIMEOUT_MS, "browser.close()", "OP_TIMEOUT");
  } catch {}
  if (shard.pid && processAlive(shard.pid)) {
    await killProcessTree(shard.pid);
  }
  if (shard.userDataDir) {
    try {
      await fs.promises.rm(shard.userDataDir, {
        recursive: true,
        force: true,
        maxRetries: 3,
        retryDelay: 200,
      });
    } catch {}
  }
}

async function maybeCloseShard(shard) {
  if (shard.botIds.size > 0) return;
  await destroyShard(shard);
}

function countWhere(pred) {
  let n = 0;
  for (const b of bots.values()) if (pred(b)) n++;
  return n;
}

// Eviction victim among the OTHER bots: warm bots before hot ones
// (cooling a warm bot frees a whole context, not just a page), then
// least-recently-used. The requester is excluded — it is by definition
// the most recently used.
function lruVictim(exceptBotId, { hotOnly = false } = {}) {
  let best = null;
  for (const [id, b] of bots) {
    if (id === exceptBotId) continue;
    const rank = pageOpen(b) ? 1 : 0;
    if (hotOnly && rank === 0) continue;
    if (
      !best ||
      rank < best.rank ||
      (rank === best.rank && b.usedAt < best.usedAt)
    ) {
      best = { id, rank, usedAt: b.usedAt };
    }
  }
  return best ? best.id : null;
}

// ---------------------------------------------------------------------------
// Persistence: storageState covers cookies + localStorage (most
// sites' login state). IndexedDB / service workers are NOT captured —
// that is the documented v1 limit, not a bug. Saves are best-effort:
// a failed save must never fail the call that triggered it.
// ---------------------------------------------------------------------------
async function saveBotState(botId) {
  const b = bots.get(botId);
  if (!b || !b.context) return;
  try {
    const dir = profileDir(botId);
    // storage-state.json is login state (cookies + localStorage) —
    // same 0600 treatment as the rest of Boom's secrets-bearing
    // state; chmod is best-effort (no-op-ish on Windows).
    fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
    try { fs.chmodSync(dir, 0o700); } catch {}
    await withDeadline(
      b.context.storageState({ path: stateFile(botId) }),
      OP_TIMEOUT_MS,
      "storageState()",
      "OP_TIMEOUT"
    );
    try { fs.chmodSync(stateFile(botId), 0o600); } catch {}
    // Identity note so `status` can map a profile dir back to its bot
    // id even when the id had to be sanitized for the filesystem.
    try {
      fs.writeFileSync(
        path.join(dir, "profile.json"),
        JSON.stringify({ bot_id: botId }),
        { mode: 0o600 }
      );
      try { fs.chmodSync(path.join(dir, "profile.json"), 0o600); } catch {}
    } catch {}
  } catch {}
}

function scheduleSave(botId) {
  const existing = saveTimers.get(botId);
  if (existing) clearTimeout(existing);
  const timer = setTimeout(() => {
    saveTimers.delete(botId);
    enqueue(() => saveBotState(botId));
  }, SAVE_DEBOUNCE_MS);
  if (timer.unref) timer.unref();
  saveTimers.set(botId, timer);
}

// ---------------------------------------------------------------------------
// Live view (screencast) + human input, over a per-page CDP session.
//
// One CDP session is cached per bot entry and shared by the
// screencast and by `input`. The screencast frame listener is
// attached once, when the session is created; it emits ONLY while
// `b.viewing` is set, and acks every frame (an unacked frame stalls
// Chromium's screencast). Frames are stdio notifications — they are
// written straight to stdout from the CDP event, outside the request
// queue, so a slow request can never delay an ack.
// ---------------------------------------------------------------------------
async function stopViewQuiet(b) {
  if (!b) return;
  const wasViewing = b.viewing;
  b.viewing = false;
  if (wasViewing && b.cdp) {
    try {
      await b.cdp.send("Page.stopScreencast");
    } catch {}
  }
  if (b.cdp) {
    try {
      await b.cdp.detach();
    } catch {}
    b.cdp = null;
    b.cdpPage = null;
  }
}

async function cdpSessionFor(botId, b) {
  if (b.cdp && b.cdpPage === b.page && pageOpen(b)) return b.cdp;
  if (b.cdp) {
    try {
      await b.cdp.detach();
    } catch {}
    b.cdp = null;
    b.cdpPage = null;
  }
  const page = b.page;
  const session = await withDeadline(b.context.newCDPSession(page), OP_TIMEOUT_MS, "newCDPSession()", "OP_TIMEOUT");
  session.on("Page.screencastFrame", (ev) => {
    if (!b.viewing || b.cdp !== session) return;
    const meta = ev.metadata || {};
    send({
      jsonrpc: "2.0",
      method: "frame",
      params: {
        bot_id: botId,
        jpeg_base64: ev.data,
        width: Math.round(meta.deviceWidth || 0),
        height: Math.round(meta.deviceHeight || 0),
      },
    });
    session
      .send("Page.screencastFrameAck", { sessionId: ev.sessionId })
      .catch(() => {});
  });
  page.once("close", () => {
    if (b.cdpPage === page) {
      b.viewing = false;
      b.cdp = null;
      b.cdpPage = null;
    }
  });
  b.cdp = session;
  b.cdpPage = page;
  return session;
}

// ---------------------------------------------------------------------------
// Action barrier: while a human holds control of a bot's browser, the
// bot's own actions (open/click/type) are refused immediately — never
// queued for later. One driver at a time.
// ---------------------------------------------------------------------------
function assertNotHeld(botId) {
  if (controlHeld.get(botId)) {
    throw new RpcError(
      -32001,
      "CONTROL_HELD",
      "CONTROL_HELD: the user is driving this bot's browser"
    );
  }
}

// ---------------------------------------------------------------------------
// Downloads. The permission file is re-read for EVERY event (an admin
// flipping a setting takes effect on the next download, no restart):
//   $BOOM_HOME/browser-permissions.json
//   {"visit": "allow|ask|deny", "submit": ..., "download": ...,
//    "fill_login": ...}
// Only "download" is consulted here. This mirrors boom-core's
// contract in tools/browser.rs (a missing file or key allows the
// action; a file that is not valid JSON denies gated actions rather
// than silently allowing). One deliberate divergence: a file that
// exists but cannot be READ (permissions, transient I/O) denies
// here, where core allows — fail closed. fill_login is gated on the
// Rust side, not here.
// ---------------------------------------------------------------------------
function downloadPolicy() {
  let raw;
  try {
    raw = fs.readFileSync(
      path.join(boomHome(), "browser-permissions.json"),
      "utf8"
    );
  } catch (e) {
    return e && e.code === "ENOENT" ? "allow" : "deny";
  }
  let parsed;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return "deny";
  }
  const v = parsed && parsed.download;
  return typeof v === "string" ? v.trim().toLowerCase() : "allow";
}

function downloadDirStats(dir) {
  let files = 0;
  let bytes = 0;
  try {
    for (const name of fs.readdirSync(dir)) {
      try {
        const st = fs.statSync(path.join(dir, name));
        if (st.isFile()) {
          files += 1;
          bytes += st.size;
        }
      } catch {}
    }
  } catch {}
  return { files, bytes };
}

const reservedDownloadPaths = new Set();

function sanitizeDownloadName(name) {
  const base = String(name || "download")
    .split(/[\\/]/)
    .pop()
    .replace(/[\x00-\x1f\x7f]/g, "")
    .replace(/^\.+/, "")
    .trim();
  return (base || "download").slice(0, 200);
}

function dedupePath(dir, name) {
  let dest = path.join(dir, name);
  if (!fs.existsSync(dest) && !reservedDownloadPaths.has(dest)) {
    reservedDownloadPaths.add(dest);
    return dest;
  }
  const ext = path.extname(name);
  const stem = name.slice(0, name.length - ext.length) || "download";
  for (let i = 1; i < 1000; i++) {
    dest = path.join(dir, `${stem}-${i}${ext}`);
    if (!fs.existsSync(dest) && !reservedDownloadPaths.has(dest)) {
      reservedDownloadPaths.add(dest);
      return dest;
    }
  }
  dest = path.join(dir, `${stem}-${Date.now()}${ext}`);
  reservedDownloadPaths.add(dest);
  return dest;
}

function pushDownloadRecord(rec) {
  downloadRecords.push(rec);
  while (downloadRecords.length > MAX_DOWNLOAD_RECORDS) {
    downloadRecords.shift();
  }
}

async function handleDownload(botId, download) {
  let filename = "download";
  let url = "";
  try {
    filename = sanitizeDownloadName(download.suggestedFilename());
  } catch {}
  try {
    url = download.url();
  } catch {}
  try {
    if (downloadPolicy() === "deny") {
      try { await download.cancel(); } catch {}
      pushDownloadRecord({ bot_id: botId, filename, url, state: "denied" });
      return;
    }
    const dir = path.join(botDir(botId), "downloads");
    fs.mkdirSync(dir, { recursive: true });
    if (downloadDirStats(dir).files >= DOWNLOAD_MAX_FILES) {
      try { await download.cancel(); } catch {}
      pushDownloadRecord({ bot_id: botId, filename, url, state: "quota_exceeded", reason: "file_count" });
      return;
    }
    const dest = dedupePath(dir, filename);
    try {
      // Bounded: a wedged saveAs must not pin the reserved name (or
      // the handler) forever. On timeout the record lands as
      // "failed" via the outer catch; the file itself may still
      // arrive later and is then counted by the next event's stats.
      await withDeadline(download.saveAs(dest), DOWNLOAD_SAVE_TIMEOUT_MS, "download saveAs()", "OP_TIMEOUT");
      const st = fs.statSync(dest);
      const stats = downloadDirStats(dir);
      if (st.size > DOWNLOAD_MAX_FILE_BYTES || stats.bytes > DOWNLOAD_MAX_TOTAL_BYTES) {
        try { fs.rmSync(dest, { force: true }); } catch {}
        pushDownloadRecord({
          bot_id: botId,
          filename: path.basename(dest),
          url,
          state: "quota_exceeded",
          reason: st.size > DOWNLOAD_MAX_FILE_BYTES ? "file_size" : "total_size",
        });
      } else {
        pushDownloadRecord({
          bot_id: botId,
          filename: path.basename(dest),
          url,
          state: "saved",
          path: dest,
          size_bytes: st.size,
        });
      }
    } finally {
      reservedDownloadPaths.delete(dest);
    }
  } catch (e) {
    // A failed/cancelled download is recorded, never thrown: the
    // pool and the request that triggered it carry on.
    pushDownloadRecord({ bot_id: botId, filename, url, state: "failed" });
    console.error(
      `browser: download for bot "${botId}" did not complete: ${String(e).slice(0, 200)}`
    );
  }
}

// ---------------------------------------------------------------------------
// Login-form finder for fill_login. Runs inside the page and returns
// handles: the first VISIBLE password input, and the nearest visible
// text-like input BEFORE it in DOM order (the username field). The
// values being filled never pass through here — this only locates
// elements.
// ---------------------------------------------------------------------------
function findLoginFieldsInPage() {
  const visible = (el) => {
    const rect = el.getBoundingClientRect();
    const cs = getComputedStyle(el);
    return (
      rect.width > 0 &&
      rect.height > 0 &&
      cs.visibility !== "hidden" &&
      cs.display !== "none" &&
      !el.disabled
    );
  };
  const inputs = Array.from(document.querySelectorAll("input"));
  let password = null;
  let pwIndex = -1;
  for (let i = 0; i < inputs.length; i++) {
    const t = (inputs[i].getAttribute("type") || "").toLowerCase();
    if (t === "password" && visible(inputs[i])) {
      password = inputs[i];
      pwIndex = i;
      break;
    }
  }
  let username = null;
  if (password) {
    for (let i = pwIndex - 1; i >= 0; i--) {
      const t = (inputs[i].getAttribute("type") || "text").toLowerCase();
      if (
        ["text", "email", "tel", "url", "search"].includes(t) &&
        visible(inputs[i])
      ) {
        username = inputs[i];
        break;
      }
    }
  }
  return { username, password };
}

// ---------------------------------------------------------------------------
// Tier transitions
// ---------------------------------------------------------------------------
async function coolToWarm(botId) {
  const b = bots.get(botId);
  if (!b) return;
  await stopViewQuiet(b);
  if (pageOpen(b)) {
    const url = safeUrl(b.page);
    if (url && /^https?:\/\//i.test(url)) noteLastUrl(botId, url);
    try {
      await withDeadline(b.page.close(), OP_TIMEOUT_MS, "page.close()", "OP_TIMEOUT");
      b.page = null;
    } catch {
      // The page did not close within the deadline: keep the entry
      // honestly hot (the page may still be alive) instead of
      // reporting warm while a zombie page lingers in the context;
      // the next sweep retries the cool.
    }
  }
  await saveBotState(botId);
}

async function coolToCold(botId) {
  const b = bots.get(botId);
  if (!b) return;
  await stopViewQuiet(b);
  if (pageOpen(b)) {
    const url = safeUrl(b.page);
    if (url && /^https?:\/\//i.test(url)) noteLastUrl(botId, url);
  }
  await saveBotState(botId);
  const shard = b.shard;
  bots.delete(botId);
  shard.botIds.delete(botId);
  try {
    await withDeadline(b.context.close(), OP_TIMEOUT_MS, "context.close()", "OP_TIMEOUT");
  } catch {}
  await maybeCloseShard(shard);
}

async function ensureBot(botId) {
  const existing = liveBot(botId);
  if (existing) return existing;
  // Enforce the warm cap before creating a context: cold-evict the
  // LRU other bots until there is room.
  while (bots.size >= CAPS.warm) {
    const victim = lruVictim(botId);
    if (!victim) break;
    await coolToCold(victim);
  }
  const shard = await pickShard();
  const proxyOpt = await getProxyOption();
  // Cert validation stays ON by default; it is relaxed only when a
  // proxy is in play (the sandbox egress proxy TLS-intercepts with a
  // private CA — the documented environment pattern) or the operator
  // explicitly opted in via BOOM_BROWSER_IGNORE_HTTPS_ERRORS=1.
  const ignoreHTTPSErrors =
    process.env.BOOM_BROWSER_IGNORE_HTTPS_ERRORS === "1" || Boolean(proxyOpt && proxyOpt.server);
  const opts = {
    ignoreHTTPSErrors,
    viewport: { width: 1280, height: 900 },
    locale: "en-US",
  };
  const sf = stateFile(botId);
  const hasState = fs.existsSync(sf);
  if (hasState) opts.storageState = sf;
  let context;
  try {
    context = await shard.browser.newContext(opts);
  } catch (e) {
    if (!hasState) throw internal(`could not create browser context: ${String(e).slice(0, 300)}`);
    // A corrupt saved state must not brick the bot forever: retry
    // with a clean context (the bot will have to log in again).
    console.error(`browser: saved state for bot "${botId}" failed to load (${String(e).slice(0, 200)}); starting clean`);
    delete opts.storageState;
    context = await shard.browser.newContext(opts);
  }
  // A concurrent ensure for the same bot (e.g. an abandoned call
  // whose handler resumed after its CALL_TIMEOUT) may have registered
  // an entry while this context was being created: never overwrite
  // it — close the duplicate context and defer to that entry.
  const raced = liveBot(botId);
  if (raced) {
    try {
      await context.close();
    } catch {}
    return raced;
  }
  shard.botIds.add(botId);
  const entry = { shard, context, page: null, usedAt: Date.now() };
  bots.set(botId, entry);
  return entry;
}

async function ensureBotPage(botId) {
  const b = await ensureBot(botId);
  if (pageOpen(b)) {
    b.usedAt = Date.now();
    return b;
  }
  // Opening a page makes this bot hot: enforce the hot cap first by
  // cooling the LRU other hot bots to warm.
  while (countWhere((x) => pageOpen(x)) >= CAPS.hot) {
    const victim = lruVictim(botId, { hotOnly: true });
    if (!victim) break;
    await coolToWarm(victim);
  }
  b.page = await b.context.newPage();
  // Downloads belong to the page: intercept every one for this bot
  // (policy check + save + record). The handler is fire-and-forget —
  // a download problem must never break the pool or the request that
  // happened to trigger it.
  const pageBotId = botId;
  b.page.on("download", (dl) => {
    void handleDownload(pageBotId, dl);
  });
  b.cdp = null;
  b.cdpPage = null;
  b.viewing = false;
  b.usedAt = Date.now();
  return b;
}

function botHasHistory(botId) {
  return bots.has(botId) || lastUrls.has(botId) || fs.existsSync(stateFile(botId));
}

// The page for snapshot/click/type. A bot with history but no live
// page is rehydrated: context restored from its saved state, page
// reopened at its last URL. A bot that never opened anything is an
// honest NO_PAGE (the wave-4 semantics).
async function botPageForRead(botId) {
  const live = liveBot(botId);
  if (live && pageOpen(live)) return live;
  if (!botHasHistory(botId)) {
    throw new RpcError(
      -32004,
      "NO_PAGE",
      `bot "${botId}" has no page open — call browser_open first`
    );
  }
  const b = await ensureBotPage(botId);
  const url = lastUrls.get(botId);
  if (url) {
    try {
      await b.page.goto(url, { waitUntil: "domcontentloaded", timeout: NAV_TIMEOUT_MS });
    } catch {
      // The last page may be gone; the snapshot will honestly show
      // wherever the fresh page actually is.
    }
    await settle(b.page);
  }
  b.usedAt = Date.now();
  return b;
}

function coldBotIds() {
  const out = [];
  const seen = new Set();
  const checkDir = (baseDir, d) => {
    const dir = path.join(baseDir, d, "browser");
    if (!fs.existsSync(path.join(dir, "storage-state.json"))) return;
    let id = d;
    try {
      const meta = JSON.parse(fs.readFileSync(path.join(dir, "profile.json"), "utf8"));
      if (meta && typeof meta.bot_id === "string") id = meta.bot_id;
    } catch {}
    if (!bots.has(id) && !seen.has(id)) {
      // Dedupe by real bot id: a pre-namespace-migration orphan dir
      // and its .sanitized successor describe the same bot.
      seen.add(id);
      out.push(id);
    }
  };
  let dirs = [];
  try {
    dirs = fs.readdirSync(path.join(boomHome(), "bots"));
  } catch {
    return out;
  }
  for (const d of dirs) {
    if (d === ".sanitized") continue;
    checkDir(path.join(boomHome(), "bots"), d);
  }
  // Sanitised ids live under bots/.sanitized/ (see botDir).
  try {
    const sub = fs.readdirSync(path.join(boomHome(), "bots", ".sanitized"));
    for (const d of sub) checkDir(path.join(boomHome(), "bots", ".sanitized"), d);
  } catch {}
  return out;
}

// ---------------------------------------------------------------------------
// Shard recycling (the watchdog's hands). A shard is PROTECTED while
// any of its bots is being driven by a human (control held) or
// watched (active view): recycling would yank the browser out from
// under them, so such shards are skipped entirely.
// ---------------------------------------------------------------------------
function shardProtection(shard) {
  for (const botId of shard.botIds) {
    if (controlHeld.get(botId)) return "control";
    const b = bots.get(botId);
    if (b && b.viewing) return "view";
  }
  return null;
}

async function recycleShard(shard, reason) {
  // Every bot on the shard is cooled to disk first (same state save
  // as cooling), so each reopens lazily on its next use with profile
  // + last URL intact: a recycle is invisible except a page reload.
  for (const botId of [...shard.botIds]) {
    const b = bots.get(botId);
    if (!b) {
      shard.botIds.delete(botId);
      continue;
    }
    try {
      await stopViewQuiet(b);
      if (pageOpen(b)) {
        const url = safeUrl(b.page);
        if (url && /^https?:\/\//i.test(url)) noteLastUrl(botId, url);
      }
      await saveBotState(botId);
      try {
        await withDeadline(b.context.close(), OP_TIMEOUT_MS, "context.close()", "OP_TIMEOUT");
      } catch {}
    } catch {}
    const timer = saveTimers.get(botId);
    if (timer) {
      clearTimeout(timer);
      saveTimers.delete(botId);
    }
    bots.delete(botId);
    shard.botIds.delete(botId);
  }
  await destroyShard(shard);
  recycleStats.total += 1;
  recycleStats.last_at_ms = Date.now();
  recycleStats.last_reason = reason;
  console.error(
    `browser: recycled shard (pid ${shard.pid}) — ${reason}; pool recycles=${recycleStats.total}`
  );
}

// One watchdog pass: measure every shard's tree RSS from ONE
// process-table read, then recycle at most one shard per the pure
// planRecycle decision. No table (unsupported platform / read
// failure) -> inert, and status keeps reporting rss_mb: null.
async function runWatchdog() {
  if (!shards.length) return;
  const table = await readProcessTable();
  if (!table) return;
  const now = Date.now();
  let poolRss = 0;
  let measured = false;
  const infos = shards.map((s) => {
    s.rssMb = s.pid ? subtreeRssMb(table, s.pid) : null;
    if (s.rssMb != null) {
      poolRss += s.rssMb;
      measured = true;
    }
    let hotCount = 0;
    for (const botId of s.botIds) {
      const b = bots.get(botId);
      if (b && pageOpen(b)) hotCount += 1;
    }
    return {
      shard: s,
      rssMb: s.rssMb,
      ageMs: now - s.startedAt,
      hotCount,
      botCount: s.botIds.size,
      protected: Boolean(shardProtection(s)),
    };
  });
  lastPoolRssMb = measured ? Math.round(poolRss * 10) / 10 : null;
  const plan = planRecycle(infos, {
    shardCapMb: SHARD_RSS_CAP_MB,
    poolBudgetMb: POOL_RSS_BUDGET_MB,
    maxAgeMs: SHARD_MAX_AGE_MS,
  });
  if (plan) await recycleShard(plan.info.shard, plan.reason);
}

async function teardownWedgedBot(botId) {
  const b = bots.get(botId);
  if (!b) return;
  const shard = b.shard;
  // Synchronously (before any await) detach the bot from live state.
  bots.delete(botId);
  if (shard) shard.botIds.delete(botId);
  const timer = saveTimers.get(botId);
  if (timer) {
    clearTimeout(timer);
    saveTimers.delete(botId);
  }
  // The abandoned handler may still settle later; its result is
  // dropped by the answered flag in handleLine. Once this teardown
  // has closed the context, the handler's page handles are dead. An
  // operation that outlives even these deadlines can still land —
  // that residual is inherent to uncancellable promises and is
  // bounded by Playwright's own per-action timeouts.
  try {
    try {
      await withDeadline(b.context.close(), 3_000, "wedged context.close()", "OP_TIMEOUT");
    } catch {
      try {
        await withDeadline(destroyShard(shard), 3_000, "destroyShard()", "OP_TIMEOUT");
      } catch {}
      if (shard && shard.pid && processAlive(shard.pid)) {
        await killProcessTree(shard.pid);
      }
      return;
    }
    try {
      await maybeCloseShard(shard);
    } catch {}
  } catch {}
}

async function closeAll() {
  for (const botId of [...bots.keys()]) {
    try {
      await coolToCold(botId);
    } catch {}
  }
  for (const s of [...shards]) {
    try {
      await destroyShard(s);
    } catch {}
  }
  shards.length = 0;
  if (sharedRelay) {
    try {
      sharedRelay.close();
    } catch {}
    sharedRelay = null;
  }
}

// Periodic sweep: idle bots step down a tier. Both thresholds are
// measured from last use, so a long-idle hot bot can go straight to
// cold in one pass.
async function runSweep() {
  const now = Date.now();
  for (const [botId, b] of [...bots]) {
    const idle = now - b.usedAt;
    if (idle >= WARM_IDLE_MS) {
      await coolToCold(botId);
    } else if (idle >= HOT_IDLE_MS && pageOpen(b)) {
      await coolToWarm(botId);
    }
  }
  // Measurement + recycling run after tier transitions, so the
  // watchdog sees (and its totals reflect) the post-cooling pool.
  await runWatchdog();
}

// ---------------------------------------------------------------------------
// Snapshot: collect visible interactive elements with stable refs and
// stash the live handles page-side on window.__boomRefs.
// Runs inside the page (serialized by Playwright, which passes ONE
// argument — hence the single options object).
// ---------------------------------------------------------------------------
function snapshotInPage({ maxText, maxElements, maxOptions }) {
  const result = {
    title: document.title || "",
    url: location.href,
    text: "",
    elements: [],
  };
  const bodyText = (document.body && document.body.innerText) || "";
  result.text = bodyText.slice(0, maxText);
  const selector =
    'a, button, input, textarea, select, [role="button"], ' +
    '[contenteditable="true"], [contenteditable=""]';
  const nodes = Array.from(document.querySelectorAll(selector));
  const refs = {};
  let n = 0;
  for (const el of nodes) {
    const rect = el.getBoundingClientRect();
    const cs = getComputedStyle(el);
    if (
      rect.width <= 0 ||
      rect.height <= 0 ||
      cs.visibility === "hidden" ||
      cs.display === "none"
    ) {
      continue;
    }
    n += 1;
    const ref = "e" + n;
    refs[ref] = el;
    const tag = el.tagName.toLowerCase();
    const item = { ref, tag };
    const type = el.getAttribute("type");
    if (type) item.type = type;
    const role = el.getAttribute("role");
    if (role) item.role = role;
    let label = "";
    if (tag === "input" || tag === "textarea" || tag === "select") {
      label =
        el.getAttribute("aria-label") ||
        el.getAttribute("placeholder") ||
        el.getAttribute("name") ||
        "";
      const v = el.value;
      // A password field's value is a credential (it may have been
      // filled from the vault by fill_login): it is NEVER surfaced in
      // a snapshot. Other fields keep their value — forms need it.
      if (typeof v === "string" && v && type !== "password") {
        item.value = v.slice(0, 200);
      }
      if (tag === "select") {
        // A select is useless to the caller without its options:
        // surface the labels (capped) and which one is selected, so
        // a `type` call can name the option it wants first try.
        const opts = Array.from(el.options || []);
        item.options = opts
          .slice(0, maxOptions)
          .map((o) => (o.textContent || "").trim());
        if (opts.length > maxOptions) item.options_truncated = true;
        const sel = el.selectedOptions && el.selectedOptions[0];
        if (sel) item.selected_label = (sel.textContent || "").trim();
      }
    } else {
      label = (el.innerText || el.textContent || "")
        .trim()
        .replace(/\s+/g, " ")
        .slice(0, 120);
      if (!label) label = el.getAttribute("aria-label") || "";
    }
    if (label) item.label = label;
    const href = el.getAttribute && el.getAttribute("href");
    if (href) item.href = href.slice(0, 300);
    if (el.disabled) item.disabled = true;
    result.elements.push(item);
    if (n >= maxElements) break;
  }
  window.__boomRefs = refs;
  return result;
}

async function takeSnapshot(botId, page) {
  const snap = await withDeadline(
    page.evaluate(snapshotInPage, {
      maxText: MAX_TEXT_CHARS,
      maxElements: MAX_ELEMENTS,
      maxOptions: MAX_SNAPSHOT_OPTIONS,
    }),
    OP_TIMEOUT_MS,
    "snapshot evaluate()",
    "OP_TIMEOUT"
  );
  snap.element_count = snap.elements.length;
  snap.bot_id = botId;
  if (snap.url && /^https?:\/\//i.test(snap.url)) noteLastUrl(botId, snap.url);
  return snap;
}

async function settle(p) {
  // Give navigations / client-side renders a moment to land after an
  // action before the snapshot is taken.
  try {
    await p.waitForLoadState("domcontentloaded", { timeout: 3000 });
  } catch {}
  await p.waitForTimeout(250);
}

async function resolveRef(p, ref) {
  if (typeof ref !== "string" || !/^e\d+$/.test(ref)) {
    throw invalidParams(`ref must be a snapshot ref like "e3", got ${JSON.stringify(ref)}`);
  }
  const handle = await p.evaluateHandle(
    (r) => (window.__boomRefs && window.__boomRefs[r]) || null,
    ref
  );
  const el = handle.asElement();
  if (!el) {
    throw new RpcError(
      -32002,
      "BAD_REF",
      `ref "${ref}" is not on the current page — take a fresh browser_snapshot first ` +
        "(refs change on every snapshot and navigation)"
    );
  }
  return el;
}

// Fill ONE resolved element with `text` — the shared core of single
// and batch `type`. A <select> cannot be set with fill() at all (it
// silently no-ops / errors), so selects go through selectOption with
// flexible resolution of the caller's text: exact option label, then
// case-insensitive label, then option value, then a numeric index.
// A total mismatch is a NO_SUCH_OPTION error that LISTS the real
// options, so the caller can retry correctly in one step. Other
// fields use fill(), which dispatches the input events React / Vue
// forms listen for (input, textarea, contenteditable).
async function fillFieldValue(el, ref, text) {
  const meta = await el.evaluate((node) => {
    const tag = node.tagName.toLowerCase();
    return {
      tag,
      editable:
        tag === "input" ||
        tag === "textarea" ||
        tag === "select" ||
        node.isContentEditable === true,
    };
  });
  if (!meta.editable) {
    throw new RpcError(
      -32005,
      "BAD_TARGET",
      `ref "${ref}" is a <${meta.tag}>, not an editable field — pick an input/textarea/select/contenteditable ref from the snapshot`
    );
  }
  await el.scrollIntoViewIfNeeded({ timeout: 5000 });
  if (meta.tag === "select") {
    const options = await el.evaluate((node) =>
      Array.from(node.options || []).map((o, i) => ({
        index: i,
        value: o.value,
        label: (o.textContent || "").trim(),
      }))
    );
    const want = text.trim();
    const hit =
      options.find((o) => o.label === want) ||
      options.find((o) => o.label.toLowerCase() === want.toLowerCase()) ||
      options.find((o) => o.value === text || o.value === want) ||
      (/^\d+$/.test(want) && Number(want) < options.length
        ? options[Number(want)]
        : undefined);
    if (!hit) {
      const list = options
        .map((o) => `${JSON.stringify(o.label)} (value ${JSON.stringify(o.value)})`)
        .join(", ");
      throw new RpcError(
        -32007,
        "NO_SUCH_OPTION",
        `select ref "${ref}" has no option matching ${JSON.stringify(text)} — available options: ${list}. Retry with one of these labels or values.`
      );
    }
    try {
      await el.selectOption({ index: hit.index }, { timeout: 10_000 });
    } catch (e) {
      throw internal(`type failed: ${String(e).slice(0, 300)}`);
    }
    return;
  }
  try {
    await el.fill(text, { timeout: 10_000 });
  } catch (e) {
    throw internal(`type failed: ${String(e).slice(0, 300)}`);
  }
}

// ---------------------------------------------------------------------------
// Method handlers
// ---------------------------------------------------------------------------
function botIdOf(params) {
  const id = params && params.bot_id;
  if (typeof id === "string" && id.trim() && id.length > MAX_BOT_ID_CHARS) {
    throw invalidParams(`bot_id is too long (${id.length} chars, max ${MAX_BOT_ID_CHARS})`);
  }
  return typeof id === "string" && id.trim() ? id : "default";
}

const handlers = {
  async open(params) {
    const botId = botIdOf(params);
    assertNotHeld(botId);
    const url = params && params.url;
    if (typeof url !== "string" || !/^https?:\/\//i.test(url)) {
      throw invalidParams(
        `open needs an http(s) url, got ${JSON.stringify(url)}`
      );
    }
    const b = await ensureBotPage(botId);
    let navNote = null;
    try {
      await b.page.goto(url, { waitUntil: "domcontentloaded", timeout: NAV_TIMEOUT_MS });
    } catch (e) {
      // Heavy pages (news sites with endless trackers and ads) often
      // never reach domcontentloaded inside the timeout even though
      // the article itself has rendered — measured live: vnexpress,
      // NDTV and Google Search all timed out through a slow proxy
      // while curl fetched them fine. If the page did navigate and
      // has a usable DOM, stop the load and snapshot what is there
      // (flagged as partial) instead of failing the whole open.
      let usable = false;
      try {
        const state = await b.page.evaluate(() => ({
          href: location.href,
          ready: document.readyState,
          hasBody: Boolean(document.body),
          textLen: document.body ? document.body.innerText.length : 0,
        }));
        usable =
          /^https?:\/\//i.test(state.href) &&
          state.hasBody &&
          (state.ready !== "loading" || state.textLen > 0);
      } catch {}
      if (!usable) {
        throw new RpcError(-32003, "NAV_FAILED", `navigation to ${url} failed: ${String(e).slice(0, 300)}`);
      }
      try {
        await b.page.evaluate(() => window.stop());
      } catch {}
      navNote =
        `page did not finish loading within ${Math.round(NAV_TIMEOUT_MS / 1000)}s; ` +
        "this snapshot shows the partially loaded page (loading was stopped)";
    }
    await settle(b.page);
    b.usedAt = Date.now();
    const snap = await takeSnapshot(botId, b.page);
    if (navNote) snap.navigation_note = navNote;
    scheduleSave(botId);
    return snap;
  },

  async snapshot(params) {
    const botId = botIdOf(params);
    // snapshot can navigate (rehydration), so it is a state-changing read and obeys the same one-driver barrier as open/click/type.
    assertNotHeld(botId);
    const b = await botPageForRead(botId);
    const snap = await takeSnapshot(botId, b.page);
    b.usedAt = Date.now();
    return snap;
  },

  async click(params) {
    const botId = botIdOf(params);
    assertNotHeld(botId);
    const b = await botPageForRead(botId);
    const el = await resolveRef(b.page, params && params.ref);
    try {
      await el.scrollIntoViewIfNeeded({ timeout: 5000 });
      await el.click({ timeout: 10_000 });
    } catch (e) {
      throw internal(`click failed: ${String(e).slice(0, 300)}`);
    }
    await settle(b.page);
    b.usedAt = Date.now();
    const snap = await takeSnapshot(botId, b.page);
    scheduleSave(botId);
    return snap;
  },

  async type(params) {
    const botId = botIdOf(params);
    assertNotHeld(botId);
    const submit = Boolean(params && params.submit);
    // Batch form: `fields: [{ref, text}, …]` fills several fields in
    // order within ONE call. A field that fails is reported in the
    // per-field results (on the returned snapshot's `fields`) and
    // does NOT abort the rest — this is the path multi-field forms
    // take, since each single fill otherwise costs a full agent
    // step. `submit` still means one Enter, after the last field.
    if (params && params.fields !== undefined) {
      const fields = params.fields;
      if (!Array.isArray(fields) || fields.length === 0) {
        throw invalidParams(
          "type `fields` must be a non-empty array of {ref, text}"
        );
      }
      if (fields.length > MAX_BATCH_FIELDS) {
        throw invalidParams(
          `type \`fields\` is capped at ${MAX_BATCH_FIELDS} entries, got ${fields.length}`
        );
      }
      const b = await botPageForRead(botId);
      const results = [];
      for (const f of fields) {
        const ref = f && typeof f.ref === "string" ? f.ref : null;
        const text = f && typeof f.text === "string" ? f.text : null;
        if (ref === null || text === null) {
          results.push({
            ref,
            ok: false,
            error: "each field needs a string `ref` and a string `text`",
          });
          continue;
        }
        try {
          const el = await resolveRef(b.page, ref);
          await fillFieldValue(el, ref, text);
          results.push({ ref, ok: true });
        } catch (e) {
          results.push({
            ref,
            ok: false,
            error: String((e && e.message) || e).slice(0, 300),
          });
        }
      }
      if (submit) {
        await b.page.keyboard.press("Enter");
        await settle(b.page);
      }
      b.usedAt = Date.now();
      const snap = await takeSnapshot(botId, b.page);
      snap.fields = results;
      scheduleSave(botId);
      return snap;
    }
    const text = params && params.text;
    if (typeof text !== "string") {
      throw invalidParams("type needs a string `text`");
    }
    const b = await botPageForRead(botId);
    const el = await resolveRef(b.page, params && params.ref);
    await fillFieldValue(el, params && params.ref, text);
    if (submit) {
      await b.page.keyboard.press("Enter");
      await settle(b.page);
    }
    b.usedAt = Date.now();
    const snap = await takeSnapshot(botId, b.page);
    scheduleSave(botId);
    return snap;
  },

  async close(params) {
    const botId = botIdOf(params);
    const wasOpen = bots.has(botId);
    if (wasOpen) await coolToCold(botId);
    return { closed: true, was_open: wasOpen };
  },

  // --- live view + takeover (v2) -------------------------------------

  async view_start(params) {
    const botId = botIdOf(params);
    let b;
    try {
      // Rehydrates a cold/warm bot and reopens its last URL, exactly
      // like snapshot does.
      b = await botPageForRead(botId);
    } catch (e) {
      if (!(e instanceof RpcError && e.dataCode === "NO_PAGE")) throw e;
      // Nothing to reopen: viewing a fresh blank page is still a view.
      b = await ensureBotPage(botId);
    }
    if (!b.viewing) {
      const session = await cdpSessionFor(botId, b);
      b.viewing = true;
      try {
        await session.send("Page.startScreencast", {
          format: "jpeg",
          quality: 55,
          maxWidth: 1280,
          maxHeight: 800,
          everyNthFrame: 1,
        });
      } catch (e) {
        b.viewing = false;
        throw internal(`could not start screencast: ${String(e).slice(0, 200)}`);
      }
    }
    b.usedAt = Date.now();
    return { viewing: true, bot_id: botId };
  },

  async view_stop(params) {
    const botId = botIdOf(params);
    const b = liveBot(botId);
    if (b && b.viewing) {
      b.viewing = false;
      if (b.cdp) {
        try {
          await b.cdp.send("Page.stopScreencast");
        } catch {}
      }
    }
    return { viewing: false, bot_id: botId };
  },

  async input(params) {
    const botId = botIdOf(params);
    const kind = params && params.kind;
    if (kind !== "mouse" && kind !== "key") {
      throw invalidParams(
        `input needs kind "mouse" or "key", got ${JSON.stringify(kind)}`
      );
    }
    const b = await botPageForRead(botId);
    const session = await cdpSessionFor(botId, b);
    if (kind === "mouse") {
      const types = {
        down: "mousePressed",
        up: "mouseReleased",
        move: "mouseMoved",
        wheel: "mouseWheel",
      };
      const type = types[params.action];
      if (!type) {
        throw invalidParams(
          `mouse input needs action down|up|move|wheel, got ${JSON.stringify(params.action)}`
        );
      }
      const x = Number(params.x);
      const y = Number(params.y);
      if (!Number.isFinite(x) || !Number.isFinite(y)) {
        throw invalidParams("mouse input needs finite numeric x and y");
      }
      const ev = { type, x, y, modifiers: 0 };
      if (params.action === "down" || params.action === "up") {
        ev.button =
          typeof params.button === "string" ? params.button : "left";
        if (params.action === "down") ev.clickCount = 1;
      } else if (params.action === "move") {
        ev.button = "none";
      } else if (params.action === "wheel") {
        ev.deltaX = Number(params.deltaX) || 0;
        ev.deltaY = Number(params.deltaY) || 0;
      }
      await session.send("Input.dispatchMouseEvent", ev);
    } else {
      const key = params.key;
      if (typeof key !== "string" || !key) {
        throw invalidParams("key input needs a non-empty string `key`");
      }
      const down = { type: "keyDown", key, modifiers: 0 };
      // `text` is what makes a key press actually type a character
      // (and lets Enter inside a form submit it, Tab move focus...).
      if (typeof params.text === "string" && params.text) {
        down.text = params.text;
      }
      await session.send("Input.dispatchKeyEvent", down);
      await session.send("Input.dispatchKeyEvent", {
        type: "keyUp",
        key,
        modifiers: 0,
      });
    }
    b.usedAt = Date.now();
    return { ok: true, bot_id: botId };
  },

  async control_set(params) {
    const botId = botIdOf(params);
    const held = Boolean(params && params.held);
    if (held) {
      controlHeld.set(botId, true);
    } else {
      controlHeld.delete(botId);
      // Releasing control implies the help request (if any) is
      // resolved: the human came, drove, and handed the wheel back.
      helpRequests.delete(botId);
    }
    return { bot_id: botId, held };
  },

  async help_set(params) {
    const botId = botIdOf(params);
    const reason = params ? params.reason : undefined;
    if (reason === null || reason === undefined) {
      helpRequests.delete(botId);
      return { bot_id: botId, help: null };
    }
    if (typeof reason !== "string" || !reason.trim()) {
      throw invalidParams(
        "help_set needs a non-empty string `reason`, or null to clear"
      );
    }
    const entry = { reason, since_ms: Date.now() };
    helpRequests.set(botId, entry);
    return { bot_id: botId, help: entry };
  },

  async fill_login(params) {
    const botId = botIdOf(params);
    assertNotHeld(botId);
    const username = params && params.username;
    const password = params && params.password;
    if (typeof username !== "string" || typeof password !== "string") {
      throw invalidParams("fill_login needs string `username` and `password`");
    }
    // SECRECY RULE: `username`/`password` are vault values in transit.
    // They are used only as fill() arguments below — never logged,
    // never written to disk, never included in any result, snapshot
    // or status field. (Error paths above and below interpolate only
    // bot ids and element tags, never these values; the snapshot
    // builder additionally omits password-field values by design.)
    const b = await botPageForRead(botId);
    const found = await b.page.evaluateHandle(findLoginFieldsInPage);
    const userProp = await found.getProperty("username");
    const passProp = await found.getProperty("password");
    const userEl = userProp.asElement();
    const passEl = passProp.asElement();
    if (!passEl) {
      throw new RpcError(
        -32006,
        "NO_LOGIN_FORM",
        `bot "${botId}"'s page has no visible password field to fill — open the login page first`
      );
    }
    if (!userEl) {
      throw new RpcError(
        -32006,
        "NO_LOGIN_FORM",
        `bot "${botId}"'s page has a password field but no visible text/email field before it`
      );
    }
    try {
      // fill() dispatches the same input events as `type`, so
      // framework-controlled forms (React/Vue) register the values.
      await userEl.fill(username, { timeout: 10_000 });
      await passEl.fill(password, { timeout: 10_000 });
    } catch (e) {
      throw internal(`fill_login failed: ${String(e).slice(0, 200)}`);
    }
    b.usedAt = Date.now();
    return { filled: true, bot_id: botId, fields: ["username", "password"] };
  },

  async status() {
    const live = [];
    let hot = 0;
    let warm = 0;
    for (const [bot_id, b] of bots) {
      const hasPage = pageOpen(b);
      if (hasPage) hot += 1;
      else warm += 1;
      const item = {
        bot_id,
        tier: tierOf(b),
        has_page: hasPage,
        used_at_ms: b.usedAt,
        control_held: controlHeld.get(bot_id) === true,
        help: helpRequests.get(bot_id) || null,
      };
      const url = (hasPage && safeUrl(b.page)) || lastUrls.get(bot_id);
      if (url) item.last_url = url;
      live.push(item);
    }
    const cold = coldBotIds();
    return {
      bots: live,
      cold_bots: cold,
      // Help/control state also exists for cold bots (it survives
      // cooling), so it is surfaced pool-wide, not only per live bot.
      help_requests: [...helpRequests].map(([bot_id, h]) => ({
        bot_id,
        reason: h.reason,
        since_ms: h.since_ms,
      })),
      control_held_bots: [...controlHeld.keys()],
      downloads: downloadRecords.slice(),
      shards: shards.length,
      // Per-shard memory/identity detail (the top-level `shards`
      // stays a plain count for existing consumers). rss_mb is the
      // shard's process-tree RSS at the last measured sweep, or
      // null where measurement is unavailable.
      shard_details: shards.map((s) => ({
        pid: s.pid,
        rss_mb: s.rssMb != null ? s.rssMb : null,
        age_ms: Date.now() - s.startedAt,
        bots: [...s.botIds],
      })),
      pool_rss_mb: lastPoolRssMb,
      pool_rss_budget_mb: POOL_RSS_BUDGET_MB,
      recycles: {
        total: recycleStats.total,
        last_at_ms: recycleStats.last_at_ms,
        last_reason: recycleStats.last_reason,
      },
      caps: { hot: CAPS.hot, warm: CAPS.warm },
      counts: { hot, warm, cold: cold.length, live: live.length },
    };
  },
};

// ---------------------------------------------------------------------------
// Main loop: line-delimited JSON-RPC on stdin/stdout. Everything —
// requests, the idle sweep, debounced state saves — is serialized on
// one promise queue: pool state is never mutated concurrently.
// ---------------------------------------------------------------------------
function send(obj) {
  process.stdout.write(JSON.stringify(obj) + "\n");
}

let queue = Promise.resolve();
function enqueue(fn) {
  queue = queue.then(async () => {
    try {
      await fn();
    } catch (e) {
      console.error(`browser: background step failed: ${String(e).slice(0, 300)}`);
    }
  });
  return queue;
}

function handleLine(line) {
  const trimmed = line.trim();
  if (!trimmed) return;
  let req;
  try {
    req = JSON.parse(trimmed);
  } catch {
    return; // not JSON — ignore, like the MCP client's reader does
  }
  const id = req.id;
  const method = req.method;
  enqueue(async () => {
    let answered = false;
    const sendOnce = (obj) => {
      if (answered) return;
      answered = true;
      if (id !== undefined) send(obj);
    };
    const handler = handlers[method];
    if (!handler) {
      sendOnce({
        jsonrpc: "2.0",
        id,
        error: { code: -32601, message: `unknown method "${method}"`, data: { code: "METHOD_NOT_FOUND" } },
      });
      return;
    }
    try {
      const result = await withDeadline(
        handler(req.params || {}),
        CALL_TIMEOUT_MS,
        `method "${method}"`,
        "CALL_TIMEOUT"
      );
      sendOnce({ jsonrpc: "2.0", id, result });
    } catch (e) {
      const isCallTimeout = e instanceof RpcError && e.dataCode === "CALL_TIMEOUT";
      if (id !== undefined) {
        const err =
          e instanceof RpcError
            ? { code: e.rpcCode, message: e.message, data: { code: e.dataCode } }
            : { code: -32000, message: String(e).slice(0, 400), data: { code: "INTERNAL" } };
        sendOnce({ jsonrpc: "2.0", id, error: err });
      } else {
        // No id to answer, but still mark answered semantics consistent.
        answered = true;
      }
      if (isCallTimeout) {
        // Recycle the wedged bot as the NEXT queue step, not
        // off-queue: teardown then cannot race the next call (pool
        // state is only ever mutated from inside the queue), and it
        // is keyed on the RESOLVED id, so a wedged "default" bot —
        // any call that carried no bot_id — is recycled too. A call
        // that wedged before its bot had a live entry has nothing to
        // recycle; if its handler later completes, it registers a
        // normal healthy entry.
        let resolved = null;
        try {
          resolved = botIdOf(req.params || {});
        } catch {}
        if (resolved && bots.has(resolved)) {
          enqueue(() => teardownWedgedBot(resolved));
        }
      }
    }
  });
}

function claimPoolScratchDir() {
  const base = path.join(boomHome(), "browser-pool");
  fs.mkdirSync(base, { recursive: true });
  const lockPath = path.join(base, ".owner.json");
  const readOwner = () => {
    try {
      return JSON.parse(fs.readFileSync(lockPath, "utf8"));
    } catch {
      return null;
    }
  };
  // Claim the owner lock atomically ('wx' = create-or-fail): two
  // sidecars starting in the same instant cannot both believe they
  // own the pool scratch, and the previous incarnation's contents
  // are only wiped AFTER the claim is won (audit A3-N51).
  for (let attempt = 0; attempt < 2; attempt++) {
    let claimed = false;
    try {
      fs.writeFileSync(
        lockPath,
        JSON.stringify({ pid: process.pid, started_ms: Date.now() }),
        { flag: "wx" }
      );
      claimed = true;
    } catch {}
    if (claimed) {
      // We own the base dir: clear the previous (dead) incarnation's
      // shard dirs, keeping the lock itself.
      let names = [];
      try {
        names = fs.readdirSync(base);
      } catch {}
      for (const name of names) {
        if (name === ".owner.json") continue;
        try {
          fs.rmSync(path.join(base, name), { recursive: true, force: true });
        } catch {}
      }
      return base;
    }
    const owner = readOwner();
    if (owner && owner.pid && owner.pid !== process.pid && processAlive(owner.pid)) {
      // Another LIVE sidecar owns the pool scratch — a second
      // instance must not delete its shards' user-data dirs from
      // under it. Use a per-instance dir instead.
      const mine = `${base}-${process.pid}`;
      try { fs.rmSync(mine, { recursive: true, force: true }); } catch {}
      fs.mkdirSync(mine, { recursive: true });
      console.error(`browser: pool scratch ${base} is owned by live sidecar pid ${owner.pid}; using ${mine}`);
      return mine;
    }
    // Stale or unreadable lock from a dead incarnation: remove it
    // and retry the claim once.
    try { fs.rmSync(lockPath, { force: true }); } catch {}
  }
  // Ownership could not be established either way: fall back to a
  // per-instance dir rather than wiping a possibly-live pool.
  const mine = `${base}-${process.pid}`;
  fs.mkdirSync(mine, { recursive: true });
  return mine;
}
const POOL_SCRATCH_DIR = claimPoolScratchDir();

// Abrupt-exit insurance: the graceful paths (stdin close, SIGTERM)
// cool every bot and destroy every shard properly. On a hard exit,
// at least SIGKILL the shard roots — a dying browser takes its
// process tree down with it — rather than orphaning Chromium.
process.on("exit", () => {
  // The root registry, not `shards`: shards still launching or with
  // a teardown in flight are not (or no longer) in `shards`, but
  // their Chromium roots must never be orphaned.
  for (const proc of shardRootProcs) {
    if (proc.pid) {
      try {
        process.kill(proc.pid, "SIGKILL");
      } catch {}
    }
  }
});

const sweepTimer = setInterval(() => enqueue(runSweep), SWEEP_MS);
if (sweepTimer.unref) sweepTimer.unref();

const rl = readline.createInterface({ input: process.stdin });
rl.on("line", handleLine);
let shuttingDown = false;
async function shutdown() {
  if (shuttingDown) return;
  shuttingDown = true;
  clearInterval(sweepTimer);
  // NOT via enqueue: a wedged queued call must not be able to block
  // exit. closeAll is best-effort inside a hard deadline…
  await Promise.race([(async () => { try { await closeAll(); } catch {} })(), sleepMs(SHUTDOWN_TIMEOUT_MS)]);
  // …then no Chromium root survives, wedged or not. The root
  // registry is authoritative here: a shard whose destroyShard is
  // still in flight has already left `shards`, and a still-
  // launching shard was never in it.
  for (const proc of shardRootProcs) {
    if (proc.pid) { try { process.kill(proc.pid, "SIGKILL"); } catch {} }
  }
  // Our scratch claim ends with us (the next owner wipes anyway).
  try { fs.rmSync(POOL_SCRATCH_DIR, { recursive: true, force: true }); } catch {}
  process.exit(0);
}
rl.on("close", () => { void shutdown(); });
process.on("SIGTERM", () => { void shutdown(); });
