#!/usr/bin/env node
// Dias Facebook Personal — browser login (the PRIMARY login path).
//
// Why this exists: password login through the unofficial chat client
// is dead (Facebook rejects it with a misleading "Wrong
// username/password"), and exporting cookies from the owner's own
// browser is a manual chore. This script instead launches a REAL
// Chromium owned by the bridge (Playwright, persistent profile on
// disk), signs in on the web once — the owner approves the two-step
// device check on their own phone, exactly like a normal web login —
// then harvests ALL cookies (including the httpOnly c_user/xs that
// page scripts cannot read) from the browser context and converts
// them into a validated facebook-chat-api appState via
// import-cookies.js, the single source of truth for validation and
// saving. The persistent profile makes later runs near-instant:
// an already-signed-in profile harvests without a new login.
//
// Credentials (never logged, never written to disk by this script):
//   FB_EMAIL / FB_PASSWORD            env vars, or
//   FB_LOGIN_FILE=<path-to-json>      {"email":"...","password":"..."}
//                                     (the file is deleted after read)
// A two-step CODE, when Facebook asks for one instead of a device
// approval, is read from FB_2FA_CODE or from the file
//   $DIAS_HOME/facebook_personal/login-code.txt
// (write the code into that file; it is consumed and deleted).
//
// Progress is printed as JSON lines on stdout. A screenshot of the
// current state is kept at login-state.png next to the appState.
// The browser runs headed under Xvfb when available (xvfb-run -a).
//
// Session output: $FB_APPSTATE_PATH | $DIAS_HOME/facebook_personal/
// appstate.json (mode 0600, written by import-cookies.js).
//
// TypeScript port note: this is a straight language port of the
// original login-browser.js — the login state machine (including
// the checkpoint/captcha interaction) is unchanged in this wave.

import { spawnSync } from "child_process";
import * as dns from "dns";
import * as fs from "fs";
import * as http from "http";
import * as net from "net";
import * as path from "path";
import { chromium, type BrowserContext, type Page } from "playwright-core";
import { appStatePath } from "../config";

// The VM egress proxy demands PREEMPTIVE Basic auth on CONNECT (the
// curl style). Chromium only answers 407 challenges, so its tunnels
// die with ERR_TUNNEL_CONNECTION_FAILED. This relay accepts plain
// CONNECTs from the local Chromium and re-issues them upstream with
// the Authorization header attached from the start.
async function startAuthRelay(
  proxyUrl: string
): Promise<{ port: number; close: () => void }> {
  const u = new URL(proxyUrl);
  const upstreamHost = await dns.promises.lookup(u.hostname, { family: 4 }).then(
    (r) => r.address,
    () => u.hostname
  );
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
  server.on("connect", (req, clientSocket: net.Socket, head: Buffer) => {
    const target = req.url as string;
    const upstream = net.connect(upstreamPort, upstreamHost, () => {
      upstream.write(
        `CONNECT ${target} HTTP/1.1\r\nHost: ${target}\r\n` +
          `Proxy-Authorization: ${auth}\r\nProxy-Connection: keep-alive\r\n\r\n`
      );
      if (head && head.length) upstream.write(head);
    });
    let buf = Buffer.alloc(0);
    const onData = (chunk: Buffer) => {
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
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const addr = server.address() as net.AddressInfo;
  return { port: addr.port, close: () => server.close() };
}

const CHROME_CANDIDATES = [
  process.env.FB_CHROME_PATH,
  path.join(
    process.env.HOME || "/home/hatch",
    ".cache/ms-playwright/chromium-1243/chrome-linux64/chrome"
  ),
].filter(Boolean) as string[];

function say(obj: unknown): void {
  process.stdout.write(JSON.stringify(obj) + "\n");
}

function readCredentials(): { email: string; password: string } {
  if (process.env.FB_LOGIN_FILE) {
    const p = process.env.FB_LOGIN_FILE;
    try {
      const data = JSON.parse(fs.readFileSync(p, "utf8")) as {
        email?: string;
        password?: string;
      };
      return { email: data.email || "", password: data.password || "" };
    } finally {
      try {
        fs.unlinkSync(p);
      } catch {}
    }
  }
  return {
    email: process.env.FB_EMAIL || "",
    password: process.env.FB_PASSWORD || "",
  };
}

function readCodeFile(codeFile: string): string {
  try {
    const code = fs.readFileSync(codeFile, "utf8").trim();
    if (code) {
      fs.unlinkSync(codeFile);
      return code;
    }
  } catch {}
  return "";
}

const APPROVAL_PATTERNS = [
  /check your other device/i,
  /waiting for approval/i,
  /approve (this|the) login/i,
  /tap the number/i,
  /kiểm tra thiết bị khác/i,
  /chờ phê duyệt/i,
  /phê duyệt lần đăng nhập/i,
];
const CODE_PATTERNS = [
  /enter (your )?(confirmation|security|login) code/i,
  /enter the code/i,
  /nhập mã/i,
  /mã xác nhận/i,
  /mã bảo mật/i,
];
const BAD_PASSWORD_PATTERNS = [
  /the password (you|you've) entered is incorrect/i,
  /incorrect password/i,
  /mật khẩu bạn (đã )?nhập không chính xác/i,
  /sai mật khẩu/i,
];

async function pageText(page: Page): Promise<string> {
  // Checkpoint screens render inside iframes; gather text from all
  // frames so the state patterns can match what the user would see.
  const parts: string[] = [];
  for (const f of page.frames()) {
    try {
      const t = await f.evaluate(() => document.body.innerText.slice(0, 3000));
      if (t) parts.push(t);
    } catch {}
  }
  return parts.join("\n").slice(0, 5000);
}

async function main(): Promise<void> {
  const sessionPath = appStatePath();
  const sessionDir = path.dirname(sessionPath);
  fs.mkdirSync(sessionDir, { recursive: true });
  const profileDir = path.join(sessionDir, "browser-profile");
  const shotPath = path.join(sessionDir, "login-state.png");
  const codeFile = path.join(sessionDir, "login-code.txt");
  const timeoutMs = Number(process.env.FB_LOGIN_TIMEOUT_MS || 12 * 60 * 1000);

  const executablePath = CHROME_CANDIDATES.find((p) => fs.existsSync(p));
  if (!executablePath) {
    say({ status: "error", error: "no Chromium binary found (set FB_CHROME_PATH)" });
    process.exit(2);
  }

  const launchOpts: Parameters<typeof chromium.launchPersistentContext>[1] = {
    executablePath,
    headless: false,
    // The sandbox egress proxy TLS-intercepts with a private CA that
    // the OS trust store knows (curl works) but Chromium's bundled
    // root store rejects (ERR_CERT_AUTHORITY_INVALID). Accepting
    // certs here is safe in context: the only path out of this VM is
    // that proxy anyway.
    ignoreHTTPSErrors: true,
    viewport: { width: 1280, height: 900 },
    locale: "en-US",
    timezoneId: "Asia/Saigon",
    args: [
      "--no-sandbox",
      "--disable-setuid-sandbox",
      "--disable-dev-shm-usage",
      "--disable-blink-features=AutomationControlled",
    ],
  };
  const proxyRaw = process.env.HTTPS_PROXY || process.env.https_proxy || "";
  if (proxyRaw) {
    try {
      const relay = await startAuthRelay(proxyRaw);
      launchOpts.proxy = { server: `http://127.0.0.1:${relay.port}` };
      say({ status: "proxy_relay_up", port: relay.port });
    } catch (e) {
      say({ status: "error", error: `proxy relay failed: ${String(e).slice(0, 150)}` });
      process.exit(2);
    }
  }

  say({ status: "starting", profile: profileDir });
  const context: BrowserContext = await chromium.launchPersistentContext(profileDir, launchOpts);
  const page = context.pages()[0] || (await context.newPage());

  let announced = "";
  async function announce(state: string, extra?: Record<string, unknown>): Promise<void> {
    if (state === announced) return;
    announced = state;
    try {
      await page.screenshot({ path: shotPath });
    } catch {}
    say(Object.assign({ status: state }, extra || {}));
  }

  async function harvest(): Promise<void> {
    await announce("harvesting");
    const cookies = await context.cookies();
    const fb = cookies
      .filter((c) => (c.domain || "").endsWith("facebook.com"))
      .map((c) => ({
        name: c.name,
        value: c.value,
        domain: c.domain,
        path: c.path,
        expires: c.expires,
      }));
    const names = new Set(fb.map((c) => c.name));
    if (!names.has("c_user") || !names.has("xs")) {
      say({
        status: "error",
        error: "browser session incomplete: c_user/xs cookies missing",
      });
      await context.close();
      process.exit(3);
    }
    const tmp = path.join(sessionDir, ".cookies-harvest.json");
    fs.writeFileSync(tmp, JSON.stringify(fb), { mode: 0o600 });
    const res = spawnSync("node", [path.join(__dirname, "import-cookies.js"), tmp], {
      env: process.env,
      encoding: "utf8",
      timeout: 90_000,
    });
    try {
      fs.unlinkSync(tmp);
    } catch {}
    const out = (res.stdout || "").trim().split("\n").pop() || "";
    process.stdout.write(out + "\n");
    await context.close();
    process.exit(res.status === 0 ? 0 : 1);
  }

  async function loggedIn(): Promise<boolean> {
    const cookies = await context.cookies();
    if (!cookies.some((c) => c.name === "c_user")) return false;
    const url = page.url();
    if (/\/login|\/checkpoint|\/two_step|\/confirm/i.test(url)) return false;
    const text = await pageText(page);
    if (/log in|đăng nhập/i.test(text) && /email or phone|email hoặc số điện thoại/i.test(text)) {
      return false;
    }
    return true;
  }

  await page.goto("https://www.facebook.com/", {
    waitUntil: "domcontentloaded",
    timeout: 60_000,
  });
  await page.waitForTimeout(2500);

  if (await loggedIn()) {
    say({ status: "profile_already_signed_in" });
    await harvest();
    return;
  }

  const { email, password } = readCredentials();
  if (!email || !password) {
    say({
      status: "error",
      error: "no credentials: set FB_EMAIL/FB_PASSWORD or FB_LOGIN_FILE",
    });
    await context.close();
    process.exit(2);
  }

  // Fill the login form (several layouts exist; try the common ones).
  const emailSel = [
    "input#email",
    "input[name='email']",
    "input[type='text'][name*='email' i]",
  ];
  const passSel = ["input#pass", "input[name='pass']", "input[type='password']"];
  let filled = false;
  for (const es of emailSel) {
    const el = await page.$(es);
    if (el) {
      await el.fill(email);
      for (const ps of passSel) {
        const pel = await page.$(ps);
        if (pel) {
          await pel.fill(password);
          filled = true;
          break;
        }
      }
      break;
    }
  }
  if (!filled) {
    await announce("error", { error: "login form not found" });
    await context.close();
    process.exit(4);
  }
  await announce("form_filled");
  // The new login UI is a React app whose submit control has no
  // name/type hooks; the accessibility role is the stable locator.
  // After clicking, verify the submission actually started (spinner,
  // navigation or a checkpoint) and retry the click if it did not.
  async function trySubmit(round: number): Promise<boolean> {
    const byRole = page.getByRole("button", { name: /log in|đăng nhập/i });
    if ((await byRole.count().catch(() => 0)) > 0) {
      await byRole
        .first()
        .click({ timeout: 5000 })
        .catch(() => {});
    } else {
      const btnSelectors = [
        "button[name='login']",
        "button[type='submit']",
        "input[type='submit']",
        "button:has-text('Log in')",
        "div[role='button']:has-text('Log in')",
      ];
      let clicked = false;
      for (const sel of btnSelectors) {
        const els = await page.$$(sel);
        for (const el of els) {
          if (await el.isVisible().catch(() => false)) {
            await el.click({ timeout: 5000 }).catch(() => {});
            clicked = true;
            break;
          }
        }
        if (clicked) break;
      }
      if (!clicked) {
        await page.keyboard.press("Enter");
      }
    }
    say({ status: "credentials_submitted", round });
    for (let i = 0; i < 4; i++) {
      await page.waitForTimeout(2000);
      if (page.url() !== "https://www.facebook.com/") return true;
      const cookies = await context.cookies();
      if (cookies.some((c) => c.name === "c_user")) return true;
      const t = await pageText(page);
      if (
        APPROVAL_PATTERNS.some((re) => re.test(t)) ||
        CODE_PATTERNS.some((re) => re.test(t)) ||
        /recaptcha/.test(page.frames().map((f) => f.url()).join(" "))
      ) {
        return true;
      }
    }
    return false;
  }
  let submitted = await trySubmit(1);
  if (!submitted) {
    submitted = await trySubmit(2);
  }
  if (!submitted) {
    say({ status: "submit_not_confirmed" });
  }

  const failedReqs: string[] = [];
  page.on("requestfailed", (r) => {
    if (failedReqs.length < 20) {
      failedReqs.push(
        r.url().slice(0, 120) + " :: " + ((r.failure() || {}).errorText || "")
      );
    }
  });
  const deadline = Date.now() + timeoutMs;
  let codeSubmitted = false;
  let captchaAttempts = 0;
  let lastCaptchaAttempt = 0;
  let stallRounds = 0;
  while (Date.now() < deadline) {
    await page.waitForTimeout(3000);
    try {
      await page.screenshot({ path: shotPath });
    } catch {}
    if (announced === "waiting_login_progress") {
      stallRounds += 1;
      if (stallRounds % 4 === 0) {
        say({
          status: "stall_report",
          url: page.url(),
          text: (await pageText(page)).slice(0, 300),
          failed_requests: failedReqs.slice(-5),
        });
      }
    } else {
      stallRounds = 0;
    }
    if (await loggedIn()) {
      await harvest();
      return;
    }
    const text = await pageText(page);
    if (BAD_PASSWORD_PATTERNS.some((re) => re.test(text))) {
      await announce("error", { error: "facebook rejected the password" });
      await context.close();
      process.exit(4);
    }
    // The checkpoint UI (including the reCAPTCHA) renders inside
    // nested iframes, so scan every frame, not just the main one.
    let captchaFrame = null;
    for (const f of page.frames()) {
      if (/recaptcha/.test(f.url())) {
        captchaFrame = f;
        break;
      }
    }
    if (captchaFrame) {
      await announce("waiting_captcha");
      const nowMs = Date.now();
      if (captchaAttempts < 4 && nowMs - lastCaptchaAttempt > 15_000) {
        lastCaptchaAttempt = nowMs;
        captchaAttempts += 1;
        // Strategy 1+2: click the checkbox element in whichever
        // (nested) frame hosts it.
        let via = "";
        for (const f of page.frames()) {
          const el = await f
            .$("#recaptcha-anchor, .recaptcha-checkbox-border, [role='checkbox']")
            .catch(() => null);
          if (el && (await el.isVisible().catch(() => false))) {
            await el.click({ timeout: 4000 }).catch(() => {});
            via = "element";
            break;
          }
        }
        // Strategy 3: click by coordinates inside the VISIBLE
        // widget iframe (recaptcha also loads invisible tracking
        // iframes — only a box >200x50 can be the real widget).
        if (!via) {
          for (const f of page.frames()) {
            const holders = await f
              .$$("iframe[src*='recaptcha'], iframe[title*='reCAPTCHA' i]")
              .catch(() => []);
            for (const holder of holders) {
              const box = await holder.boundingBox().catch(() => null);
              if (box && box.width > 200 && box.height > 50) {
                await page.mouse.click(box.x + 27, box.y + box.height / 2);
                via = "coordinates";
                break;
              }
            }
            if (via) break;
          }
        }
        say({
          status: "captcha_click_attempt",
          attempt: captchaAttempts,
          via: via || "none",
        });
      }
      continue;
    }
    if (APPROVAL_PATTERNS.some((re) => re.test(text))) {
      await announce("waiting_owner_approval");
      continue;
    }
    let codeInput = null;
    let codeFrame = null;
    for (const f of page.frames()) {
      codeInput = await f
        .$("input[name='approvals_code'], input[name='code'], input#code")
        .catch(() => null);
      if (codeInput) {
        codeFrame = f;
        break;
      }
    }
    if (codeInput || CODE_PATTERNS.some((re) => re.test(text))) {
      await announce("waiting_code");
      const code = process.env.FB_2FA_CODE || readCodeFile(codeFile);
      if (code && !codeSubmitted) {
        codeSubmitted = true;
        if (codeInput) {
          await codeInput.fill(code);
          const scope = codeFrame || page;
          const submit =
            (await scope.$("button[type='submit']")) ||
            (await scope.$("input[type='submit']"));
          if (submit) await submit.click();
          else await page.keyboard.press("Enter");
          say({ status: "code_submitted" });
        }
      }
      continue;
    }
    await announce("waiting_login_progress", { url: page.url() });
  }
  await announce("error", { error: `login did not complete within ${timeoutMs}ms` });
  await context.close();
  process.exit(5);
}

main().catch(async (e) => {
  say({ status: "error", error: String(e).slice(0, 300) });
  process.exit(1);
});
