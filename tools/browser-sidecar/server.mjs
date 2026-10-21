#!/usr/bin/env node
// Boom browser-automation sidecar.
//
// A persistent JSON-RPC 2.0 process over stdio (one JSON object per
// line, the hand-rolled style of channels/facebook-personal/server.js)
// driving ONE headless Chromium with ONE page kept across calls. It is
// spawned lazily by boom-core's browser tools
// (crates/boom-core/src/tools/browser.rs), which own its lifecycle:
// the sidecar exits when stdin closes.
//
// Methods:
//   open     {url}                  navigate (http/https only), then snapshot
//   snapshot {}                     {title, url, text, elements[]}
//   click    {ref}                  click a snapshot ref, then snapshot
//   type     {ref, text, submit}   fill a field, optionally Enter, then snapshot
//   close    {}                     close the browser (process stays alive)
//
// Snapshot refs (e1, e2, ...) are assigned per snapshot and the live
// element handles are stored page-side on window.__boomRefs, so a ref
// stays valid until the next snapshot or navigation.
//
// Errors are JSON-RPC error objects: {code, message, data:{code}}
// where data.code is a stable machine string the Rust side maps to
// honest tool errors: CHROMIUM_NOT_FOUND, NO_PAGE, BAD_REF,
// BAD_TARGET, NAV_FAILED, INVALID_PARAMS, INTERNAL.

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import net from "node:net";
import dns from "node:dns";
import http from "node:http";
import readline from "node:readline";
import { chromium } from "playwright-core";

const MAX_TEXT_CHARS = 8000;
const MAX_ELEMENTS = 200;
const NAV_TIMEOUT_MS = 60_000;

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
// Proxy-Authorization header attached from the start.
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
// Chromium executable resolution:
//   1. $BOOM_CHROMIUM_PATH
//   2. Playwright browser cache (~/.cache/ms-playwright on Linux,
//      ~/Library/Caches/ms-playwright on macOS,
//      %LOCALAPPDATA%\ms-playwright on Windows) — full chromium-*
//      builds first, then chromium_headless_shell-*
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

function cacheRelativeBinaries() {
  // Candidate paths inside one cache build dir, per platform.
  if (process.platform === "win32") {
    return [
      path.join("chrome-win64", "chrome.exe"),
      path.join("chrome-win", "chrome.exe"),
    ];
  }
  if (process.platform === "darwin") {
    return [
      path.join("chrome-mac", "Chromium.app", "Contents", "MacOS", "Chromium"),
      path.join("chrome-mac", "headless_shell"),
    ];
  }
  return [
    path.join("chrome-linux64", "chrome"),
    path.join("chrome-linux", "chrome"),
    path.join("chrome-linux64", "headless_shell"),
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
  try {
    const builds = fs
      .readdirSync(cache)
      .filter((d) => /^chromium-\d+$/.test(d) || /^chromium_headless_shell-\d+$/.test(d))
      // Full builds before headless shells; newest revision first.
      .sort((a, b) => {
        const full = (s) => (s.startsWith("chromium-") ? 0 : 1);
        const rev = (s) => Number(s.split("-").pop()) || 0;
        return full(a) - full(b) || rev(b) - rev(a);
      });
    for (const build of builds) {
      for (const rel of cacheRelativeBinaries()) {
        const candidate = path.join(cache, build, rel);
        if (fs.existsSync(candidate)) return candidate;
      }
    }
  } catch {
    // No cache dir — fall through to system installs.
  }
  for (const candidate of systemChromeCandidates()) {
    if (fs.existsSync(candidate)) return candidate;
  }
  return null;
}

// ---------------------------------------------------------------------------
// Env proxy: when http_proxy/https_proxy is set, Chromium must go
// through it. With credentials in the URL the auth relay above is
// required; without credentials Chromium talks to the proxy directly.
// ---------------------------------------------------------------------------
async function buildProxyOption() {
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
    return { server: `http://127.0.0.1:${relay.port}`, relay };
  }
  return { server: `${u.protocol}//${u.host}` };
}

// ---------------------------------------------------------------------------
// Browser state: one browser, one context, one page, kept across calls.
// ---------------------------------------------------------------------------
let browser = null;
let context = null;
let page = null;
let relay = null;

async function ensurePage() {
  if (page && !page.isClosed()) return page;
  if (!browser || !browser.isConnected()) {
    const executablePath = findChromium();
    const launchOpts = {
      headless: true,
      args: ["--no-sandbox", "--disable-setuid-sandbox", "--disable-dev-shm-usage"],
    };
    if (executablePath) launchOpts.executablePath = executablePath;
    const proxyOpt = await buildProxyOption();
    if (proxyOpt) {
      launchOpts.proxy = { server: proxyOpt.server };
      relay = proxyOpt.relay || null;
    }
    try {
      browser = await chromium.launch(launchOpts);
    } catch (e) {
      throw new RpcError(
        -32001,
        "CHROMIUM_NOT_FOUND",
        "could not launch a Chromium/Chrome executable " +
          `(looked at BOOM_CHROMIUM_PATH, the Playwright cache at ${playwrightCacheDir()}, ` +
          `and system Chrome/Chromium installs): ${String(e).slice(0, 300)}`
      );
    }
    context = null;
  }
  if (!context) {
    // The sandbox egress proxy TLS-intercepts with a private CA that
    // Chromium's bundled root store rejects; accepting certs is the
    // documented pattern for this environment (login-browser.js).
    context = await browser.newContext({
      ignoreHTTPSErrors: true,
      viewport: { width: 1280, height: 900 },
      locale: "en-US",
    });
  }
  page = context.pages()[0] || (await context.newPage());
  return page;
}

async function closeBrowser() {
  const wasOpen = Boolean(browser);
  try {
    if (browser) await browser.close();
  } catch {}
  browser = null;
  context = null;
  page = null;
  if (relay) {
    try {
      relay.close();
    } catch {}
    relay = null;
  }
  return wasOpen;
}

// ---------------------------------------------------------------------------
// Snapshot: collect visible interactive elements with stable refs and
// stash the live handles page-side on window.__boomRefs.
// Runs inside the page (serialized by Playwright, which passes ONE
// argument — hence the single options object).
// ---------------------------------------------------------------------------
function snapshotInPage({ maxText, maxElements }) {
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
      if (typeof v === "string" && v) item.value = v.slice(0, 200);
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

async function takeSnapshot(p) {
  const target = p || (await ensurePage());
  const snap = await target.evaluate(snapshotInPage, {
    maxText: MAX_TEXT_CHARS,
    maxElements: MAX_ELEMENTS,
  });
  snap.element_count = snap.elements.length;
  return snap;
}

// The page the user is interacting with. Unlike ensurePage() this
// never launches anything: snapshot/click/type on a fresh sidecar are
// honest NO_PAGE errors.
function currentPage() {
  if (!page || page.isClosed()) {
    throw new RpcError(-32004, "NO_PAGE", "no page is open — call browser_open first");
  }
  return page;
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

// ---------------------------------------------------------------------------
// Method handlers
// ---------------------------------------------------------------------------
const handlers = {
  async open(params) {
    const url = params && params.url;
    if (typeof url !== "string" || !/^https?:\/\//i.test(url)) {
      throw invalidParams(
        `open needs an http(s) url, got ${JSON.stringify(url)}`
      );
    }
    const p = await ensurePage();
    try {
      await p.goto(url, { waitUntil: "domcontentloaded", timeout: NAV_TIMEOUT_MS });
    } catch (e) {
      throw new RpcError(-32003, "NAV_FAILED", `navigation to ${url} failed: ${String(e).slice(0, 300)}`);
    }
    await settle(p);
    return takeSnapshot(p);
  },

  async snapshot() {
    return takeSnapshot(currentPage());
  },

  async click(params) {
    const p = currentPage();
    const el = await resolveRef(p, params && params.ref);
    try {
      await el.scrollIntoViewIfNeeded({ timeout: 5000 });
      await el.click({ timeout: 10_000 });
    } catch (e) {
      throw internal(`click failed: ${String(e).slice(0, 300)}`);
    }
    await settle(p);
    return takeSnapshot(p);
  },

  async type(params) {
    const p = currentPage();
    const text = params && params.text;
    if (typeof text !== "string") {
      throw invalidParams("type needs a string `text`");
    }
    const submit = Boolean(params && params.submit);
    const el = await resolveRef(p, params && params.ref);
    const editable = await el.evaluate((node) => {
      const tag = node.tagName.toLowerCase();
      return (
        tag === "input" ||
        tag === "textarea" ||
        tag === "select" ||
        node.isContentEditable === true
      );
    });
    if (!editable) {
      const tag = await el.evaluate((node) => node.tagName.toLowerCase());
      throw new RpcError(
        -32005,
        "BAD_TARGET",
        `ref "${params.ref}" is a <${tag}>, not an editable field — pick an input/textarea/contenteditable ref from the snapshot`
      );
    }
    try {
      await el.scrollIntoViewIfNeeded({ timeout: 5000 });
      // fill() sets the value AND dispatches the input events React /
      // Vue forms listen for; it works for input, textarea and
      // contenteditable elements.
      await el.fill(text, { timeout: 10_000 });
    } catch (e) {
      throw internal(`type failed: ${String(e).slice(0, 300)}`);
    }
    if (submit) {
      await p.keyboard.press("Enter");
      await settle(p);
    }
    return takeSnapshot(p);
  },

  async close() {
    const wasOpen = await closeBrowser();
    return { closed: true, was_open: wasOpen };
  },
};

// ---------------------------------------------------------------------------
// Main loop: line-delimited JSON-RPC on stdin/stdout. Requests are
// handled strictly sequentially (one page — interleaving would be
// meaningless), chained on a promise queue.
// ---------------------------------------------------------------------------
function send(obj) {
  process.stdout.write(JSON.stringify(obj) + "\n");
}

let queue = Promise.resolve();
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
  queue = queue.then(async () => {
    const handler = handlers[method];
    if (!handler) {
      if (id !== undefined) {
        send({
          jsonrpc: "2.0",
          id,
          error: { code: -32601, message: `unknown method "${method}"`, data: { code: "METHOD_NOT_FOUND" } },
        });
      }
      return;
    }
    try {
      const result = await handler(req.params || {});
      if (id !== undefined) send({ jsonrpc: "2.0", id, result });
    } catch (e) {
      if (id !== undefined) {
        const err =
          e instanceof RpcError
            ? { code: e.rpcCode, message: e.message, data: { code: e.dataCode } }
            : { code: -32000, message: String(e).slice(0, 400), data: { code: "INTERNAL" } };
        send({ jsonrpc: "2.0", id, error: err });
      }
    }
  });
}

const rl = readline.createInterface({ input: process.stdin });
rl.on("line", handleLine);
rl.on("close", async () => {
  await closeBrowser();
  process.exit(0);
});
process.on("SIGTERM", async () => {
  await closeBrowser();
  process.exit(0);
});
