// Zalo client manager: owns the zca-js session for the bridge.
//
// Login paths (same UX as the Python bridge):
//   1. Saved credentials ($BOOM_HOME/zalo_personal/credentials.json,
//      mode 0600, zca-js format {imei, cookie, userAgent, language})
//      -> zalo.login().
//   2. Otherwise QR login -> zalo.loginQR(); the QR PNG is kept in
//      state for GET /qr, and the credentials from the GotLoginInfo
//      event are persisted so the next boot skips the QR.
//
// Inbound traffic: zca-js listener is push-based (WebSocket), unlike
// the Python bridge's 5s polling. Text messages are normalised into
// the exact queue shape the Python bridge produced; group events,
// friend events and reactions are mirrored to the SSE event stream.

import fs from "node:fs";
import * as zca from "zca-js";
import QRCode from "qrcode";
import {
  THREAD_GROUP,
  MAX_TEXT_LEN,
  readJson,
  saveJson0600,
  imageMetadataGetter,
  cloneJsonSafe,
} from "./util.js";

const log = (...args) => console.log(new Date().toISOString(), "[zalo-node]", ...args);
const nowSec = () => Math.floor(Date.now() / 1000);

function tsToSec(ts) {
  const n = Number(ts);
  if (!Number.isFinite(n) || n <= 0) return nowSec();
  return n > 1e12 ? Math.floor(n / 1000) : Math.floor(n);
}

export class ZaloManager {
  constructor(config, state) {
    this.config = config;
    this.state = state;
    this.api = null;
    this.stopped = true;
    this.reloginTimer = null;
    this.reloginGuard = false;
  }

  getApi() {
    return this.api;
  }

  async start() {
    this.stopped = false;
    const creds = readJson(this.config.credentialsPath);
    if (creds?.imei && creds?.cookie) {
      try {
        await this.#loginWithCredentials(creds);
        return;
      } catch (e) {
        log("saved-credentials login failed:", String(e?.message ?? e));
        this.state.setStatus(
          "error",
          `saved login failed: ${String(e?.message ?? e).slice(0, 200)}`,
        );
      }
    }
    await this.#loginWithQR();
  }

  async stop() {
    this.stopped = true;
    if (this.reloginTimer) {
      clearTimeout(this.reloginTimer);
      this.reloginTimer = null;
    }
    try {
      this.api?.listener?.stop();
    } catch {
      // already stopped
    }
    this.api = null;
    if (this.state.status === "connected") {
      this.state.setStatus("qr_pending");
    }
  }

  async logout() {
    await this.stop();
    try {
      fs.unlinkSync(this.config.credentialsPath);
    } catch {
      // no credentials file — already logged out
    }
    this.state.selfProfile = null;
    this.state.clearQr();
    this.state.setStatus("qr_pending");
  }

  #newZalo() {
    return new zca.Zalo({ logging: false, imageMetadataGetter });
  }

  async #loginWithCredentials(creds) {
    const zalo = this.#newZalo();
    const api = await zalo.login({
      imei: creds.imei,
      cookie: creds.cookie,
      userAgent: creds.userAgent || this.config.userAgent,
      language: creds.language || this.config.language,
    });
    await this.#onLoggedIn(api);
  }

  async #loginWithQR() {
    const zalo = this.#newZalo();
    this.state.setStatus("qr_pending");
    const api = await zalo.loginQR(
      { userAgent: this.config.userAgent, language: this.config.language },
      (event) => {
        this.#onQrEvent(event).catch((e) =>
          log("QR event handler failed:", String(e?.message ?? e)),
        );
      },
    );
    await this.#onLoggedIn(api);
  }

  async #onQrEvent(event) {
    const type = String(event?.type ?? "");
    const data = event?.data ?? {};
    // GotLoginInfo carries the reusable credentials.
    if (data.cookie && data.imei) {
      saveJson0600(this.config.credentialsPath, {
        imei: data.imei,
        cookie: data.cookie,
        userAgent: data.userAgent || this.config.userAgent,
        language: this.config.language,
      });
      log("QR login confirmed; credentials saved.");
      return;
    }
    // QRCodeGenerated carries the image (base64) and/or content code.
    if (data.image || data.code) {
      let png = null;
      if (typeof data.image === "string" && data.image) {
        const b64 = data.image.replace(/^data:image\/[a-z]+;base64,/i, "");
        try {
          const buf = Buffer.from(b64, "base64");
          if (buf.length > 8 && buf[0] === 0x89 && buf[1] === 0x50) png = buf;
        } catch {
          png = null;
        }
      }
      if (!png) {
        const content = String(data.code || data.image || "");
        if (content) {
          png = await QRCode.toBuffer(content, { type: "png", width: 512 });
        }
      }
      if (png) this.state.setQr(png);
      return;
    }
    if (/expired/i.test(type)) {
      // zca-js generates a fresh QR; the next generated event replaces it.
      log("QR expired; waiting for a fresh one.");
      return;
    }
    if (/declined/i.test(type)) {
      this.state.setStatus("error", "QR scan was declined on the phone");
      return;
    }
    if (/scanned/i.test(type)) {
      log("QR scanned; waiting for phone confirmation.");
    }
  }

  async #onLoggedIn(api) {
    this.api = api;
    this.state.clearQr();
    try {
      const raw = await api.fetchAccountInfo();
      this.state.selfProfile = raw?.profile ?? raw ?? null;
    } catch (e) {
      log("fetchAccountInfo failed (non-critical):", String(e?.message ?? e));
    }
    this.state.setStatus("connected");
    log("Connected as", this.state.selfProfile?.userId ?? "(unknown uid)");
    this.#attachListener(api);
    api.listener.start({ retryOnClose: true });
  }

  #attachListener(api) {
    const listener = api.listener;
    listener.on("message", (m) => {
      try {
        this.#onMessage(m);
      } catch (e) {
        log("message handler failed:", String(e?.message ?? e));
      }
    });
    listener.on("group_event", (e) => {
      try {
        this.#onGroupEvent(e);
      } catch (err) {
        log("group_event handler failed:", String(err?.message ?? err));
      }
    });
    listener.on("friend_event", (e) => {
      this.state.pushEvent({
        type: "friend_event",
        event: String(e?.type ?? ""),
        data: cloneJsonSafe(e?.data ?? {}),
        ts: nowSec(),
      });
    });
    listener.on("reaction", (r) => {
      const data = r?.data ?? {};
      this.state.pushEvent({
        type: "reaction",
        thread_id: String(r?.threadId ?? data.threadId ?? ""),
        data: cloneJsonSafe(data),
        ts: nowSec(),
      });
    });
    const onGone = (what) => () => {
      if (this.stopped) return;
      log(`listener ${what}; scheduling re-login`);
      this.api = null;
      this.state.setStatus("error", `listener ${what}`);
      this.#scheduleRelogin();
    };
    listener.on("disconnected", onGone("disconnected"));
    listener.on("closed", onGone("closed"));
    listener.on("error", (e) => {
      log("listener error:", String(e?.message ?? e).slice(0, 200));
    });
  }

  #scheduleRelogin() {
    if (this.reloginGuard || this.stopped) return;
    this.reloginGuard = true;
    this.reloginTimer = setTimeout(() => {
      this.reloginGuard = false;
      if (this.stopped || this.api) return;
      this.start().catch((e) => {
        log("re-login failed:", String(e?.message ?? e));
        this.state.setStatus(
          "error",
          `re-login failed: ${String(e?.message ?? e).slice(0, 200)}`,
        );
      });
    }, 15_000);
  }

  #onMessage(m) {
    const data = m?.data ?? {};
    const content = data.content;
    const text = typeof content === "string" ? content : "";
    const authorId = String(data.uidFrom ?? "");
    const selfUid = this.state.selfProfile?.userId
      ? String(this.state.selfProfile.userId)
      : null;
    if (m?.isSelf || (selfUid && authorId === selfUid)) return;
    // Parity with the Python bridge: only text messages enter the
    // /messages queue (other content kinds are visible via /events
    // consumers in later iterations, not silently rendered as text).
    if (!text) return;
    const msg = {
      id: data.msgId != null ? String(data.msgId) : null,
      cli_msg_id: data.cliMsgId != null ? String(data.cliMsgId) : null,
      thread_id: String(m.threadId ?? data.idTo ?? ""),
      thread_type: m.type === THREAD_GROUP ? "group" : "user",
      author_id: authorId,
      author_name: typeof data.dName === "string" ? data.dName : "",
      text: text.slice(0, MAX_TEXT_LEN),
      ts: tsToSec(data.ts),
    };
    this.state.pushMessage(msg);
    this.state.passiveLog(msg);
  }

  #onGroupEvent(e) {
    const typeName = String(e?.type ?? "");
    const rawData = e?.data ?? {};
    this.state.pushEvent({
      type: "group_event",
      event: typeName,
      data: cloneJsonSafe(rawData),
      ts: nowSec(),
    });
    // Auto-welcome new members (parity with the Python bridge).
    if (
      /join/i.test(typeName) &&
      !/request/i.test(typeName) &&
      this.config.welcomeTemplate &&
      this.api
    ) {
      const groupId = String(rawData.groupId ?? e?.threadId ?? "");
      if (!groupId) return;
      const members =
        rawData.updateMembers ?? rawData.members ?? rawData.newMembers ?? [];
      for (const mem of Array.isArray(members) ? members : []) {
        const name =
          mem?.dName || mem?.displayName || mem?.zaloName || "bạn mới";
        const text = this.config.welcomeTemplate.replaceAll("{name}", String(name));
        this.api
          .sendMessage({ msg: text }, groupId, THREAD_GROUP)
          .catch((err) =>
            log("welcome send failed:", String(err?.message ?? err)),
          );
      }
    }
  }
}
