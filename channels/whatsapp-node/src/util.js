// Shared helpers for the Boom WhatsApp Node bridge (mirrors the
// Zalo bridge's util.ts conventions). Dependency-free. Security
// contract: loopback only, per-boot token, session/state files mode
// 0600, directories 0700, file paths confined to $BOOM_HOME, capped
// inputs, and message content is never logged (ids/types only).
import fs from "node:fs";
import path from "node:path";
import os from "node:os";
import crypto from "node:crypto";
export const MAX_BODY_BYTES = 65536;
export const MAX_TEXT_LEN = 65536; // WhatsApp's platform cap is ~65k; no bridge cap below it
/** Pinned WhatsApp Web version (spike finding: fetching the latest
 *  version at runtime works but took ~78s through this VM's proxy —
 *  the bridge pins the spike-proven version instead; set
 *  BOOM_WHATSAPP_FETCH_LATEST_VERSION=1 to re-enable the fetch). */
export const PINNED_WA_VERSION = [2, 3000, 1043857760];
export function loadConfig() {
    const boomHome = process.env.BOOM_HOME || path.join(os.homedir(), ".boom");
    const stateDir = path.join(boomHome, "whatsapp_personal");
    return {
        boomHome,
        stateDir,
        authDir: path.join(stateDir, "auth"),
        riskAckPath: path.join(stateDir, "risk-ack.json"),
        instanceIdPath: path.join(boomHome, ".whatsapp_bridge_id"),
        port: Number(process.env.BOOM_WHATSAPP_BRIDGE_PORT || 17891),
        // Restored (already-paired) sessions reconnect on boot; a fresh
        // login is NEVER started implicitly (it is ack-gated, §gate).
        autologin: process.env.BOOM_WHATSAPP_AUTOLOGIN !== "0",
        fetchLatestVersion: process.env.BOOM_WHATSAPP_FETCH_LATEST_VERSION === "1",
        proxyUrl: process.env.HTTPS_PROXY || process.env.https_proxy || process.env.HTTP_PROXY || null,
    };
}
export function ensureDir(dir) {
    fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
    try {
        fs.chmodSync(dir, 0o700);
    }
    catch {
        // best effort on filesystems without POSIX modes
    }
}
export function saveJson0600(file, obj) {
    ensureDir(path.dirname(file));
    const tmp = `${file}.tmp-${process.pid}`;
    fs.writeFileSync(tmp, JSON.stringify(obj, null, 2), { mode: 0o600 });
    fs.renameSync(tmp, file);
    try {
        fs.chmodSync(file, 0o600);
    }
    catch {
        // best effort on filesystems without POSIX modes
    }
}
/** Parse a JSON file; null on any error. */
export function readJson(file) {
    try {
        return JSON.parse(fs.readFileSync(file, "utf8"));
    }
    catch {
        return null;
    }
}
export function newInstanceId() {
    return crypto.randomBytes(16).toString("hex");
}
export function newBridgeToken() {
    return crypto.randomBytes(32).toString("hex");
}
export function newSessionId() {
    return crypto.randomBytes(24).toString("hex");
}
/**
 * Resolve a caller-supplied file path and confine it to $BOOM_HOME
 * (same traversal guard as the Zalo bridge). Returns the absolute
 * path or null.
 */
export function safePath(config, p) {
    if (typeof p !== "string" || !p)
        return null;
    const abs = path.resolve(p);
    const home = path.resolve(config.boomHome);
    if (abs !== home && !abs.startsWith(home + path.sep))
        return null;
    try {
        if (!fs.statSync(abs).isFile())
            return null;
    }
    catch {
        return null;
    }
    return abs;
}
export const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
/** Bounded FIFO queue (drop-oldest). */
export class BoundedQueue {
    cap;
    items;
    constructor(cap) {
        this.cap = cap;
        this.items = [];
    }
    push(item) {
        this.items.push(item);
        if (this.items.length > this.cap) {
            this.items.splice(0, this.items.length - this.cap);
        }
    }
    drain() {
        const out = this.items;
        this.items = [];
        return out;
    }
    snapshot() {
        return [...this.items];
    }
    get size() {
        return this.items.length;
    }
}
