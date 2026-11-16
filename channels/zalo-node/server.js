// Boom Zalo Node bridge — HTTP server.
//
// This bridge (Node + zca-js) replaced the old Python bridge; the Boom
// desktop (lib/zaloPersonal.ts + the Tauri launcher) talks to this
// exact contract, so the frontend needs no changes:
//
//   GET  /status            -> {status, error, qr_available, reactions,
//                              instance_id, bridge, account}
//   GET  /qr                -> PNG QR code (404 when unavailable/expired)
//   GET  /messages          -> drain inbound message queue
//                              (authenticated; draining by design —
//                              it mirrors the poll pattern)
//   GET  /events            -> SSE stream (messages + group events)
//   POST /send /react /recall /send-image /send-file /send-voice
//        /send-sticker /group/* /find-user /lookup-phone /lookup-qr
//        /qr-lookup-image   -> same bodies as the Python bridge
//
// New surface (zaloclaw parity):
//   GET  /actions           -> [{name, desc}] — the action catalogue
//   POST /action            -> {action, ...params} generic dispatcher
//   POST /logout            -> drop the saved Zalo session
//
// BBP v1 surface (additive dual-stack, see src/bbp.ts + bridge.json):
//   GET  /bbp/v1/hello          -> hello (unauthenticated, no PII)
//   GET  /bbp/v1/events         -> SSE envelopes (replay + live)
//   GET  /bbp/v1/events/drain   -> bare JSON array of envelopes
//   POST /bbp/v1/actions        -> BBP actions, response envelopes
//
// Error bodies are {error} plus, when the failure came from Zalo, a
// numeric `code` field carrying the original ZaloApiError code.
//
// Security:
//   * binds 127.0.0.1 only;
//   * every request's Host header must be this bridge's own loopback
//     address (anti DNS-rebinding);
//   * every POST needs the per-boot X-Bridge-Token (printed to stdout
//     as BOOM_ZALO_BRIDGE_TOKEN=<hex> for the launcher to capture)
//     and Content-Type: application/json; every GET except the
//     pre-auth bootstrap routes /status and /qr needs it too;
//   * per-boot instance_id written (0600) to $BOOM_HOME/.zalo_bridge_id
//     — the desktop only adopts a listener whose id matches;
//   * request bodies capped; message content never logged.
import http from "node:http";
import { isSea } from "node:sea";
import { timingSafeEqual } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { loadConfig, ensureDir, newInstanceId, newBridgeToken, validId, validText, parseThreadType, safePath, cloneJsonSafe, extractUidFromZaloLink, saveJson0600, REACTIONS, MAX_BODY_BYTES, } from "./src/util.js";
import { BridgeState } from "./src/state.js";
import { ZaloManager } from "./src/zalo.js";
import { createActions, HttpError } from "./src/actions.js";
import { BbpSurface } from "./src/bbp.js";
const log = (...args) => console.log(new Date().toISOString(), "[zalo-node]", ...args);
function errMsg(e) {
    return e instanceof Error ? e.message : String(e);
}
/** Numeric Zalo error code carried by an error, if any. */
function zaloCodeOf(e) {
    if (e instanceof HttpError && typeof e.code === "number")
        return e.code;
    if (e && typeof e === "object") {
        const code = e.code;
        if (typeof code === "number")
            return code;
    }
    return undefined;
}
function json(res, obj, code = 200) {
    const body = JSON.stringify(obj);
    res.writeHead(code, {
        "Content-Type": "application/json",
        "Content-Length": Buffer.byteLength(body),
    });
    res.end(body);
}
function errJson(res, msg, code, zaloCode) {
    const body = { error: msg };
    if (typeof zaloCode === "number")
        body.code = zaloCode;
    json(res, body, code);
}
/** CORS allowlist: the Tauri webview origins + local dev origins.
 *  Deliberately NOT `*` — the bridge holds a live Zalo session, so only
 *  origins Boom itself can produce are reflected. Host guard + POST
 *  token remain the primary auth; CORS only lets the browser read the
 *  response / pass preflight. */
function isAllowedCorsOrigin(origin) {
    if (origin === "tauri://localhost") {
        return true;
    }
    // Tauri v2 WebView2 on Windows serves the app from
    // `http://tauri.localhost` (plain http — the core backend's origin
    // check in braining/boom-core/src/server/auth.rs accepts the same
    // host); https + optional port kept for parity. The host part is
    // anchored, so lookalikes (`tauri.localhost.evil.com`) never match.
    if (/^https?:\/\/tauri\.localhost(?::\d+)?$/.test(origin)) {
        return true;
    }
    return /^http:\/\/(?:localhost|127\.0\.0\.1)(?::\d+)?$/.test(origin);
}
function corsOriginFor(req) {
    const origin = req.headers.origin;
    if (typeof origin !== "string" || !origin)
        return null;
    return isAllowedCorsOrigin(origin) ? origin : null;
}
/** Set CORS headers on `res` when the request Origin is allowlisted.
 *  Uses setHeader (not writeHead) so every later response — JSON, PNG,
 *  SSE, and error bodies alike — carries the headers. Returns the
 *  reflected origin, or null when the origin is absent / not allowed. */
function applyCorsHeaders(req, res) {
    const origin = corsOriginFor(req);
    if (origin) {
        res.setHeader("Access-Control-Allow-Origin", origin);
        res.setHeader("Vary", "Origin");
    }
    return origin;
}
/** Send an error from an unknown throw, preserving any Zalo code. */
function errFrom(res, e, fallbackStatus, fallbackMsg) {
    if (e instanceof HttpError) {
        errJson(res, e.message, e.status, e.code);
        return;
    }
    const code = zaloCodeOf(e);
    if (code !== undefined) {
        errJson(res, errMsg(e).slice(0, 300), fallbackStatus, code);
        return;
    }
    errJson(res, fallbackMsg ?? errMsg(e).slice(0, 300), fallbackStatus);
}
async function readJsonBody(req) {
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
    if (total === 0)
        throw new HttpError(400, "invalid JSON body");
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
    const state = new BridgeState(config);
    const zalo = new ZaloManager(config, state);
    const actions = createActions({
        config,
        state,
        zalo,
        getApi: () => zalo.getApi(),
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
    const runAction = async (name, params) => {
        const action = actions.get(name);
        if (!action)
            throw new HttpError(404, `unknown action '${name}'`);
        return action.run(params ?? {});
    };
    // BBP v1 dual-stack surface (additive): mirrors state traffic into
    // its own ring buffer via the BridgeState taps and serves
    // /bbp/v1/* beside the legacy routes below.
    const bbp = new BbpSurface({ state, zalo, runAction, config, instanceId });
    bbp.registerTaps();
    // -- compat helpers -------------------------------------------------
    const needConnected = () => {
        if (!zalo.getApi())
            throw new HttpError(503, "not connected to Zalo");
    };
    const checkThread = (body) => {
        const tt = parseThreadType(body.thread_type);
        if (!tt)
            throw new HttpError(400, "thread_type must be 'user' or 'group'");
    };
    const compatPost = {
        "/send": async (b) => {
            if (!validId(String(b.to ?? "")))
                throw new HttpError(400, "field 'to' invalid");
            if (!validText(b.text))
                throw new HttpError(400, "field 'text' invalid");
            checkThread(b);
            const r = (await runAction("send", {
                threadId: b.to,
                message: b.text,
                thread_type: b.thread_type,
                mentions: b.mentions,
            }));
            return {
                ok: true,
                msg_id: r?.message?.msgId != null ? String(r.message.msgId) : null,
            };
        },
        "/react": async (b) => {
            if (!validId(String(b.msg_id ?? "")))
                throw new HttpError(400, "msg_id invalid");
            if (!validId(String(b.to ?? "")))
                throw new HttpError(400, "field 'to' invalid");
            checkThread(b);
            if (!REACTIONS.includes(b.emoji)) {
                throw new HttpError(400, "emoji must be one of the 14 supported");
            }
            await runAction("add-reaction", {
                msgId: b.msg_id,
                cliMsgId: b.cli_msg_id ?? "",
                threadId: b.to,
                thread_type: b.thread_type,
                icon: b.emoji,
            });
            return { ok: true };
        },
        "/recall": async (b) => {
            if (!validId(String(b.msg_id ?? "")))
                throw new HttpError(400, "msg_id invalid");
            if (!validId(String(b.to ?? "")))
                throw new HttpError(400, "field 'to' invalid");
            checkThread(b);
            await runAction("undo-message", {
                msgId: b.msg_id,
                cliMsgId: b.cli_msg_id ?? "",
                threadId: b.to,
                thread_type: b.thread_type,
            });
            return { ok: true };
        },
        "/send-image": async (b) => {
            await runAction("send-image", {
                threadId: b.to, thread_type: b.thread_type,
                filePath: b.file_path, caption: b.caption,
            });
            return { ok: true };
        },
        "/send-file": async (b) => {
            await runAction("send-file", {
                threadId: b.to, thread_type: b.thread_type,
                filePath: b.file_path, caption: b.caption,
            });
            return { ok: true };
        },
        "/send-voice": async (b) => {
            await runAction("send-voice", {
                threadId: b.to, thread_type: b.thread_type,
                voiceUrl: b.file_path,
            });
            return { ok: true };
        },
        "/send-sticker": async (b) => {
            await runAction("send-sticker", {
                threadId: b.to, thread_type: b.thread_type, keyword: b.keyword,
            });
            return { ok: true };
        },
        "/group/rename": async (b) => {
            await runAction("rename-group", { groupId: b.group_id, groupName: b.name });
            return { ok: true };
        },
        "/group/avatar": async (b) => {
            await runAction("change-group-avatar", { groupId: b.group_id, filePath: b.file_path });
            return { ok: true };
        },
        "/group/add-deputy": async (b) => {
            await runAction("add-group-admin", { groupId: b.group_id, userId: b.uid });
            return { ok: true };
        },
        "/group/kick": async (b) => {
            await runAction("remove-from-group", { groupId: b.group_id, memberIds: [b.uid] });
            return { ok: true };
        },
        "/group/block": async (b) => {
            await runAction("block-group-member", { groupId: b.group_id, userId: b.uid });
            return { ok: true };
        },
        "/find-user": async (b) => {
            const r = await runAction("find-user", { phoneNumber: b.phone });
            return cloneJsonSafe(r);
        },
        "/lookup-phone": async (b) => {
            const r = await runAction("lookup-phone", { phone: b.phone });
            return cloneJsonSafe(r);
        },
        "/lookup-qr": async (b) => {
            const r = await runAction("lookup-qr", { qr_data: b.qr_data });
            return cloneJsonSafe(r);
        },
        "/qr-lookup-image": async (b) => {
            const file = safePath(config, b.file_path, [".png"]);
            if (!file) {
                throw new HttpError(400, "file_path invalid or outside $BOOM_HOME (PNG only)");
            }
            needConnected();
            let payload = null;
            try {
                const { PNG } = await import("pngjs");
                const jsQR = (await import("jsqr")).default;
                const png = PNG.sync.read(fs.readFileSync(file));
                const code = jsQR(new Uint8ClampedArray(png.data), png.width, png.height);
                payload = code?.data ?? null;
            }
            catch (e) {
                throw new HttpError(502, `QR decode failed: ${errMsg(e).slice(0, 120)}`);
            }
            if (!payload)
                throw new HttpError(404, "no QR code found in image");
            const uid = extractUidFromZaloLink(payload);
            if (!uid)
                throw new HttpError(400, "QR payload is not a Zalo profile link");
            const info = await runAction("get-user-info", { userId: uid });
            return { uid, profile: cloneJsonSafe(info) };
        },
    };
    compatPost["/qr-lookup"] = compatPost["/lookup-qr"];
    /** Constant-time check of the per-boot X-Bridge-Token header. */
    const tokenOk = (req) => {
        const token = req.headers["x-bridge-token"] || "";
        const expected = Buffer.from(bridgeToken);
        const got = Buffer.from(String(token));
        return got.length === expected.length && timingSafeEqual(got, expected);
    };
    const server = http.createServer(async (req, res) => {
        try {
            // CORS first: reflected for allowlisted origins on EVERY response
            // (including 403/404/405/500 below) via setHeader.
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
            // CORS preflight: only for allowlisted origins carrying a
            // Access-Control-Request-Method. Anything else falls through to
            // the historical 405 handling below.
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
            if (req.method === "GET") {
                // Auth before routing/state access — except /status and /qr,
                // which stay unauthenticated ON PURPOSE: they are the pre-auth
                // bootstrap surface. The Tauri launcher's bridge-adoption probe
                // (boom-desktop/src-tauri/src/lib.rs `fetch_loopback_json(port,
                // "/status")`) and the desktop client's status/QR helpers
                // (boom-desktop/src/lib/zaloPersonal.ts `fetchJson`/
                // `getZaloPersonalQR`) send no token, and an adopted bridge's
                // per-boot token is unknowable to the launcher. Every
                // data-bearing/side-effecting GET (/messages, /events,
                // /actions, /group/members, /user-info) requires the token;
                // unknown paths get 401 too, so route existence is not leaked.
                if (pathname !== "/status" && pathname !== "/qr" && pathname !== "/bbp/v1/hello" && !tokenOk(req)) {
                    errJson(res, "unauthorized: missing or invalid X-Bridge-Token", 401);
                    return;
                }
                if (pathname === "/status") {
                    json(res, state.statusPayload(instanceId));
                    return;
                }
                if (pathname === "/qr") {
                    if (!state.qrAvailable() || !state.qrPng) {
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
                if (pathname === "/messages") {
                    json(res, state.drainMessages());
                    return;
                }
                if (pathname === "/events") {
                    res.writeHead(200, {
                        "Content-Type": "text/event-stream",
                        "Cache-Control": "no-cache",
                        Connection: "keep-alive",
                    });
                    for (const ev of state.drainEvents()) {
                        res.write(`data: ${JSON.stringify(ev)}\n\n`);
                    }
                    state.sseClients.add(res);
                    const hb = setInterval(() => {
                        try {
                            res.write(":hb\n\n");
                        }
                        catch {
                            clearInterval(hb);
                        }
                    }, 15_000);
                    req.on("close", () => {
                        clearInterval(hb);
                        state.sseClients.delete(res);
                    });
                    return;
                }
                if (pathname === "/actions") {
                    json(res, [...actions.values()].map((a) => ({ name: a.name, desc: a.desc })));
                    return;
                }
                if (pathname === "/group/members") {
                    needConnected();
                    const groupId = url.searchParams.get("group_id") || "";
                    if (!validId(groupId))
                        throw new HttpError(400, "group_id invalid");
                    const api = zalo.getApi();
                    const info = await api.getGroupInfo(groupId);
                    const g = info?.gridInfoMap?.[groupId] ?? {};
                    let ids = [];
                    if (Array.isArray(g.memVerList)) {
                        ids = g.memVerList.map((s) => String(s).split("_")[0]);
                    }
                    else if (Array.isArray(g.memberIds)) {
                        ids = g.memberIds.map(String);
                    }
                    else if (Array.isArray(g.currentMembers)) {
                        ids = g.currentMembers.map((m) => String(m.id ?? m.uid ?? ""));
                    }
                    ids = ids.filter(Boolean);
                    let profiles = {};
                    if (ids.length) {
                        const mp = await api.getGroupMembersInfo(ids, groupId);
                        profiles = mp?.changed_profiles ?? mp?.profiles ?? {};
                    }
                    const members = ids.map((uid) => {
                        const p = profiles[uid] ?? {};
                        return {
                            uid,
                            name: p.displayName || p.zaloName || p.username || "",
                            avatar: p.avatar || "",
                        };
                    });
                    json(res, members);
                    return;
                }
                if (pathname === "/user-info") {
                    needConnected();
                    const uid = url.searchParams.get("uid") || "";
                    if (!validId(uid))
                        throw new HttpError(400, "uid invalid");
                    const info = await runAction("get-user-info", { userId: uid });
                    json(res, cloneJsonSafe(info));
                    return;
                }
                // -- BBP v1 (additive dual-stack; token gate already applied
                // above, with /bbp/v1/hello exempted alongside /status + /qr)
                if (pathname === "/bbp/v1/hello") {
                    json(res, bbp.hello());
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
                    // BBP-only client set — the legacy state.sseClients fan-out
                    // is deliberately untouched.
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
                    // Bare JSON array of envelopes (Vec<EventEnvelope>).
                    json(res, bbp.drain(url.searchParams.get("after")));
                    return;
                }
                if (pathname.startsWith("/bbp/v1/")) {
                    errJson(res, "not found", 404);
                    return;
                }
                errJson(res, "not found", 404);
                return;
            }
            if (req.method === "POST") {
                // Layered ingress auth: token -> content-type (Host already done).
                if (!tokenOk(req)) {
                    errJson(res, "unauthorized: missing or invalid X-Bridge-Token", 401);
                    return;
                }
                const ctype = (req.headers["content-type"] || "")
                    .split(";")[0]
                    .trim()
                    .toLowerCase();
                if (ctype !== "application/json") {
                    errJson(res, "unsupported media type: Content-Type must be application/json", 415);
                    return;
                }
                const body = await readJsonBody(req);
                if (pathname === "/action") {
                    const name = String(body.action ?? "");
                    const params = { ...body };
                    delete params.action;
                    try {
                        const result = await runAction(name, params);
                        json(res, { ok: true, result: cloneJsonSafe(result ?? null) });
                    }
                    catch (e) {
                        errFrom(res, e, 502);
                    }
                    return;
                }
                if (pathname === "/logout") {
                    await zalo.logout();
                    json(res, { ok: true });
                    return;
                }
                if (pathname === "/bbp/v1/actions") {
                    // handleAction always resolves to a response envelope;
                    // every well-formed actions call answers HTTP 200.
                    json(res, await bbp.handleAction(body), 200);
                    return;
                }
                const handler = compatPost[pathname];
                if (!handler) {
                    errJson(res, "not found", 404);
                    return;
                }
                try {
                    const out = await handler(body);
                    json(res, out);
                }
                catch (e) {
                    if (e instanceof HttpError) {
                        errJson(res, e.message, e.status, e.code);
                    }
                    else {
                        log(`handler ${pathname} failed:`, errMsg(e));
                        errFrom(res, e, 502, "operation failed");
                    }
                }
                return;
            }
            errJson(res, "method not allowed", 405);
        }
        catch (e) {
            if (e instanceof HttpError)
                errJson(res, e.message, e.status, e.code);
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
    // The launcher captures exactly this line from stdout.
    console.log(`BOOM_ZALO_BRIDGE_TOKEN=${bridgeToken}`);
    log(`Zalo Node bridge listening on http://127.0.0.1:${actualPort}`);
    // BBP endpoint file (design §9.2 mechanism 2): lets a supervisor
    // that did not spawn this process — including an ADOPTED bridge —
    // learn the port, instance and per-boot token from the state dir.
    // Additive new file; a failure here is logged, never fatal.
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
        zalo.start().catch((e) => {
            log("login flow failed:", errMsg(e));
            state.setStatus("error", `login failed: ${errMsg(e).slice(0, 200)}`);
        });
    }
    return { server, state, zalo, actions, config, instanceId, bridgeToken, port: actualPort, bbp };
}
// Auto-start only when run as the main entry: either directly
// (`node server.js`) or as a Node SEA single executable (the shipped
// form — there argv[1] is the executable itself, so the import.meta
// check cannot match; `isSea()` covers that case). Importing this
// module (tests) never auto-starts.
const isMain = isSea() ||
    (process.argv[1] &&
        import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href);
if (isMain) {
    startBridge().catch((e) => {
        console.error("[zalo-node] fatal:", errMsg(e));
        process.exit(1);
    });
}
