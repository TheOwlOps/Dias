// Dias WhatsApp Node bridge — HTTP server (BBP v1, Baileys).
//
// Surface:
//   GET  /bbp/v1/hello          -> hello (unauthenticated, no PII)
//   GET  /bbp/v1/events         -> SSE envelopes (replay + live)
//   GET  /bbp/v1/events/drain   -> bare JSON array of envelopes
//   POST /bbp/v1/actions        -> BBP actions, response envelopes
//   GET  /status                -> desktop status (token-gated)
//   POST /login/start           -> start QR login (token + ack gate)
//   GET  /login/qr/<sessionId>  -> QR PNG (session-id gated, ≤120s)
//   POST /login/pairing         -> pairing code (token + ack gate)
//   POST /logout                -> disconnect + wipe auth
//
// Security (fail-closed, stricter than the legacy Zalo surface
// because this bridge is new — there is no pre-auth bootstrap
// contract to preserve):
//   * binds 127.0.0.1 only;
//   * every request's Host header must be this bridge's own
//     loopback address (anti DNS-rebinding) else 403;
//   * the per-boot X-Bridge-Token is checked BEFORE routing on
//     every route except hello and the QR asset — an unknown path
//     without a token gets 401, not 404, so route existence is not
//     leaked. The QR asset's unguessable session id is its own
//     credential and it expires with the QR (≤120s).
//   * the token is printed to stdout once, after listen, as
//     DIAS_BRIDGE_TOKEN=<64 hex> (§9.2 generalized name for new
//     bridges), and written (0600, atomic) to
//     $DIAS_HOME/whatsapp_personal/bbp-endpoint.json together with
//     the port + instance id; bridge-instance.json sits beside it.
//   * request bodies capped; message content never logged.
import http from "node:http";
import { isSea } from "node:sea";
import { timingSafeEqual } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { loadConfig, ensureDir, newInstanceId, newBridgeToken, saveJson0600, MAX_BODY_BYTES, } from "./src/util.js";
import { BridgeState } from "./src/state.js";
import { WhatsAppManager } from "./src/whatsapp.js";
import { BbpSurface, PACING } from "./src/bbp.js";
import { Pacer } from "./src/pacing.js";
import { HttpError, RiskNotAcknowledgedError } from "./src/errors.js";
import { RETCODE_RISK_NOT_ACKNOWLEDGED } from "./src/bbp-constants.js";
const log = (...args) => console.log(new Date().toISOString(), "[whatsapp-node]", ...args);
function errMsg(e) {
    return e instanceof Error ? e.message : String(e);
}
function json(res, obj, code = 200) {
    const body = JSON.stringify(obj);
    res.writeHead(code, {
        "Content-Type": "application/json",
        "Content-Length": Buffer.byteLength(body),
    });
    res.end(body);
}
function errJson(res, msg, code, extra) {
    json(res, { error: msg, ...(extra ?? {}) }, code);
}
/** CORS allowlist: the Tauri webview origins + local dev origins —
 *  deliberately NOT `*` (same policy as the Zalo bridge). */
function isAllowedCorsOrigin(origin) {
    if (origin === "tauri://localhost") {
        return true;
    }
    // Tauri v2 WebView2 on Windows serves the app from
    // `http://tauri.localhost` (plain http — same origin the Zalo
    // bridge and the core backend accept); https + optional port kept
    // for parity. The host part is anchored, so lookalikes
    // (`tauri.localhost.evil.com`) never match.
    if (/^https?:\/\/tauri\.localhost(?::\d+)?$/.test(origin)) {
        return true;
    }
    return /^http:\/\/(?:localhost|127\.0\.0\.1)(?::\d+)?$/.test(origin);
}
function applyCorsHeaders(req, res) {
    const origin = req.headers.origin;
    if (typeof origin !== "string" || !origin)
        return null;
    if (!isAllowedCorsOrigin(origin))
        return null;
    res.setHeader("Access-Control-Allow-Origin", origin);
    res.setHeader("Vary", "Origin");
    return origin;
}
async function readJsonBody(req, opts = {}) {
    const chunks = [];
    let total = 0;
    for await (const chunk of req) {
        const buf = chunk;
        total += buf.length;
        if (total > MAX_BODY_BYTES) {
            throw new HttpError(413, "request body too large");
        }
        chunks.push(buf);
    }
    if (total === 0) {
        if (opts.allowEmpty)
            return {};
        throw new HttpError(400, "invalid JSON body");
    }
    try {
        const parsed = JSON.parse(Buffer.concat(chunks).toString("utf8"));
        if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
            throw new HttpError(400, "invalid JSON body");
        }
        return parsed;
    }
    catch (e) {
        if (e instanceof HttpError)
            throw e;
        throw new HttpError(400, "invalid JSON body");
    }
}
export async function startBridge(overrides = {}) {
    const config = { ...loadConfig(), ...overrides };
    ensureDir(config.stateDir);
    ensureDir(config.authDir);
    const state = new BridgeState(config);
    const whatsapp = new WhatsAppManager(config, state);
    const pacer = new Pacer({
        minIntervalMs: PACING.min_interval_ms,
        jitterMs: PACING.jitter_ms,
        dailySoftCap: PACING.daily_soft_cap,
    });
    const instanceId = newInstanceId();
    const bridgeToken = newBridgeToken();
    try {
        fs.writeFileSync(config.instanceIdPath, instanceId, { mode: 0o600 });
        fs.chmodSync(config.instanceIdPath, 0o600);
    }
    catch (e) {
        log("could not write instance id file:", errMsg(e));
    }
    try {
        saveJson0600(path.join(config.stateDir, "bridge-instance.json"), {
            instance_id: instanceId,
            started_at: new Date().toISOString(),
        });
    }
    catch (e) {
        log("could not write bridge-instance.json:", errMsg(e));
    }
    const bbp = new BbpSurface({ state, whatsapp, pacer, config, instanceId });
    bbp.registerTaps();
    const tokenOk = (req) => {
        const token = req.headers["x-bridge-token"] || "";
        const expected = Buffer.from(bridgeToken);
        const got = Buffer.from(String(token));
        return got.length === expected.length && timingSafeEqual(got, expected);
    };
    const statusPayload = () => ({
        status: state.loginState,
        login_state: bbp.mapLoginState(state.loginState),
        connected: state.loginState === "connected",
        error: state.error,
        qr_available: state.qrAvailable(),
        login_session_id: state.loginSessionId,
        pairing_code: state.pairingCode,
        risk_acknowledged: state.riskAcknowledged(),
        instance_id: instanceId,
        bridge: "node-baileys",
        account: state.selfId ? { uid: state.selfId } : null,
        pacing: {
            sent_today: pacer.countToday,
            daily_soft_cap: PACING.daily_soft_cap,
        },
    });
    const server = http.createServer(async (req, res) => {
        try {
            const corsOrigin = applyCorsHeaders(req, res);
            const url = new URL(req.url ?? "/", "http://127.0.0.1");
            const pathname = url.pathname;
            const addr = server.address();
            const actualPort = addr && typeof addr === "object" ? addr.port : config.port;
            // Host check on every request (anti DNS-rebinding).
            const host = (req.headers.host || "").trim().toLowerCase();
            if (host !== `127.0.0.1:${actualPort}` && host !== `localhost:${actualPort}`) {
                errJson(res, "forbidden: unexpected Host header", 403);
                return;
            }
            if (req.method === "OPTIONS" &&
                corsOrigin &&
                req.headers["access-control-request-method"]) {
                const requestedHeaders = req.headers["access-control-request-headers"];
                res.setHeader("Access-Control-Allow-Methods", "GET, POST, OPTIONS");
                res.setHeader("Access-Control-Allow-Headers", typeof requestedHeaders === "string" && requestedHeaders
                    ? requestedHeaders
                    : "Content-Type, X-Bridge-Token");
                res.setHeader("Access-Control-Max-Age", "600");
                res.writeHead(204);
                res.end();
                return;
            }
            const qrMatch = /^\/login\/qr\/([0-9a-f]{32,})$/.exec(pathname);
            const isExempt = pathname === "/bbp/v1/hello" || (req.method === "GET" && qrMatch !== null);
            // Token BEFORE routing (fail-closed): unknown paths without a
            // token get 401, not 404. Only hello + the QR asset exempt.
            if (!isExempt && !tokenOk(req)) {
                errJson(res, "unauthorized: missing or invalid X-Bridge-Token", 401);
                return;
            }
            if (req.method === "GET") {
                if (pathname === "/bbp/v1/hello") {
                    json(res, bbp.hello());
                    return;
                }
                if (qrMatch) {
                    const sessionId = qrMatch[1];
                    if (!state.qrSessionValid(sessionId) || !state.qrPng) {
                        errJson(res, "QR code not available or expired", 404);
                        return;
                    }
                    res.writeHead(200, {
                        "Content-Type": "image/png",
                        "Content-Length": state.qrPng.length,
                        "Cache-Control": "no-store",
                    });
                    res.end(state.qrPng);
                    return;
                }
                if (pathname === "/status") {
                    json(res, statusPayload());
                    return;
                }
                if (pathname === "/bbp/v1/events") {
                    res.writeHead(200, {
                        "Content-Type": "text/event-stream",
                        "Cache-Control": "no-cache",
                        Connection: "keep-alive",
                    });
                    for (const env of bbp.drain()) {
                        res.write(`data: ${JSON.stringify(env)}\n\n`);
                    }
                    bbp.sseClients.add(res);
                    const hb = setInterval(() => {
                        try {
                            res.write(`data: ${JSON.stringify(bbp.heartbeatEnvelope())}\n\n`);
                        }
                        catch {
                            clearInterval(hb);
                        }
                    }, 15_000);
                    req.on("close", () => {
                        clearInterval(hb);
                        bbp.sseClients.delete(res);
                    });
                    return;
                }
                if (pathname === "/bbp/v1/events/drain") {
                    json(res, bbp.drain(url.searchParams.get("after")));
                    return;
                }
                errJson(res, "not found", 404);
                return;
            }
            if (req.method === "POST") {
                const ctype = (req.headers["content-type"] || "")
                    .split(";")[0]
                    .trim()
                    .toLowerCase();
                if (ctype !== "application/json") {
                    errJson(res, "unsupported media type: Content-Type must be application/json", 415);
                    return;
                }
                if (pathname === "/bbp/v1/actions") {
                    const body = await readJsonBody(req);
                    // handleAction always resolves to a response envelope;
                    // every well-formed actions call answers HTTP 200.
                    json(res, await bbp.handleAction(body), 200);
                    return;
                }
                if (pathname === "/login/start") {
                    await readJsonBody(req, { allowEmpty: true });
                    try {
                        const r = await whatsapp.startLogin();
                        json(res, {
                            ok: true,
                            session_id: r.session_id,
                            login_state: bbp.mapLoginState(state.loginState),
                        });
                    }
                    catch (e) {
                        if (e instanceof RiskNotAcknowledgedError) {
                            errJson(res, "risk_not_acknowledged", 403, {
                                code: "RISK_NOT_ACKNOWLEDGED",
                                retcode: RETCODE_RISK_NOT_ACKNOWLEDGED,
                            });
                            return;
                        }
                        throw e;
                    }
                    return;
                }
                if (pathname === "/login/pairing") {
                    const body = await readJsonBody(req);
                    try {
                        const r = await whatsapp.requestPairing(String(body.phone ?? ""));
                        json(res, { ok: true, session_id: r.session_id, code: r.code });
                    }
                    catch (e) {
                        if (e instanceof RiskNotAcknowledgedError) {
                            errJson(res, "risk_not_acknowledged", 403, {
                                code: "RISK_NOT_ACKNOWLEDGED",
                                retcode: RETCODE_RISK_NOT_ACKNOWLEDGED,
                            });
                            return;
                        }
                        throw e;
                    }
                    return;
                }
                if (pathname === "/logout") {
                    await readJsonBody(req, { allowEmpty: true });
                    await whatsapp.logout();
                    json(res, { ok: true });
                    return;
                }
                errJson(res, "not found", 404);
                return;
            }
            errJson(res, "method not allowed", 405);
        }
        catch (e) {
            if (e instanceof HttpError)
                errJson(res, e.message, e.status);
            else {
                log("request failed:", errMsg(e));
                if (!res.headersSent)
                    errJson(res, "internal error", 500);
            }
        }
    });
    await new Promise((resolve, reject) => {
        server.once("error", reject);
        server.listen(config.port, "127.0.0.1", resolve);
    });
    const addr = server.address();
    const actualPort = addr && typeof addr === "object" ? addr.port : config.port;
    // The supervisor captures exactly this line from stdout (§9.2
    // generalized token name for new bridges).
    console.log(`DIAS_BRIDGE_TOKEN=${bridgeToken}`);
    log(`WhatsApp Node bridge listening on http://127.0.0.1:${actualPort}`);
    // BBP endpoint file (§9.2 mechanism 2): a supervisor that did not
    // spawn this process learns port/instance/token from the state
    // dir. 0600 + atomic, like the Zalo bridge's file.
    try {
        saveJson0600(path.join(config.stateDir, "bbp-endpoint.json"), {
            port: actualPort,
            instance_id: instanceId,
            token: bridgeToken,
        });
    }
    catch (e) {
        log("could not write bbp endpoint file:", errMsg(e));
    }
    if (config.autologin) {
        // Restored sessions only — startRestored() is a no-op without a
        // registered auth state, and it is NOT ack-gated.
        whatsapp.startRestored().catch((e) => {
            log("restored-session start failed:", errMsg(e));
        });
    }
    return { server, state, whatsapp, config, instanceId, bridgeToken, port: actualPort, bbp, pacer };
}
// Auto-start only when run as the main entry (direct node run or
// Node SEA single executable). Importing (tests) never auto-starts.
const isMain = isSea() ||
    (process.argv[1] &&
        import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href);
if (isMain) {
    startBridge().catch((e) => {
        console.error("[whatsapp-node] fatal:", errMsg(e));
        process.exit(1);
    });
}
