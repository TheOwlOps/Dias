#!/usr/bin/env node
// Dias Facebook Personal bridge — MCP stdio server.
//
// Lets Dias drive a PERSONAL Facebook account (the Zalo Personal
// pattern): a standalone process holds the account session and exposes
// Messenger actions as MCP tools. Dias's built-in MCP client spawns
// this server over stdio (see $DIAS_HOME/mcp.json) and the tools show
// up for bots as `mcp_<server>_<tool>`.
//
// Protocol: newline-delimited JSON-RPC, the subset Dias's MCP client
// uses — initialize / ping / tools/list / tools/call — mirroring the
// framing of Dias's own dias-mcp server. stdout carries ONLY protocol
// frames; everything else goes to stderr.
//
// Auth: NO password ever reaches this process. Log in once via the
// browser flow (login-browser) or by importing web cookies
// (import-cookies); the session (appState cookies) is saved to
//   $FB_APPSTATE_PATH | $DIAS_HOME/facebook_personal/appstate.json
// with mode 0600, and this server reuses it. If Facebook invalidates
// the session, tools report it and the login must be run again.
//
// Unofficial API (ws3-fca, a reverse-engineered web client — the
// maintained successor of the archived facebook-chat-api): it can be
// rate-limited or checkpointed by Meta and violates no law but does
// sit outside Meta's official API terms — use a secondary account,
// exactly like the Zalo Personal bridge advises.
//
// This file is the transport only; the session lives in session.ts,
// the tools in tools.ts, shared config in config.ts.

// The stdout guard must run before the library seam is imported.
import "./stdout-guard";
import * as readline from "readline";
import pkg from "../package.json";
import { appStatePath } from "./config";
import { stopListening } from "./session";
import { TOOLS } from "./tools";
import { startBbpServer } from "./bbp";
import type { BbpServerHandle } from "./bbp";

const PROTOCOL_VERSIONS = ["2024-11-05", "2025-03-26"];

interface JsonRpcMessage {
  id?: number | string | null;
  method?: string;
  params?: {
    protocolVersion?: string;
    name?: string;
    arguments?: Record<string, unknown>;
  };
}

function send(obj: unknown): void {
  process.stdout.write(JSON.stringify(obj) + "\n");
}

function result(id: number | string, value: unknown): void {
  send({ jsonrpc: "2.0", id, result: value });
}

function rpcError(id: number | string, code: number, message: string): void {
  send({ jsonrpc: "2.0", id, error: { code, message } });
}

async function handle(msg: JsonRpcMessage): Promise<void> {
  const method = msg.method || "";
  const isNotification =
    msg.id === undefined || msg.id === null || method.startsWith("notifications/");
  if (isNotification) return;
  const id = msg.id as number | string;
  const params = msg.params || {};
  try {
    if (method === "initialize") {
      const requested = params.protocolVersion || "";
      result(id, {
        protocolVersion: PROTOCOL_VERSIONS.includes(requested)
          ? requested
          : PROTOCOL_VERSIONS[0],
        capabilities: { tools: { listChanged: false } },
        serverInfo: { name: "dias-facebook-personal", version: pkg.version },
      });
    } else if (method === "ping") {
      result(id, {});
    } else if (method === "tools/list") {
      result(id, {
        tools: TOOLS.map((t) => ({
          name: t.name,
          description: t.description,
          inputSchema: t.inputSchema,
        })),
      });
    } else if (method === "tools/call") {
      const tool = TOOLS.find((t) => t.name === params.name);
      if (!tool) return rpcError(id, -32602, `unknown tool: ${params.name}`);
      try {
        const value = await tool.run(params.arguments || {});
        const text = typeof value === "string" ? value : JSON.stringify(value);
        result(id, { content: [{ type: "text", text }] });
      } catch (e) {
        result(id, {
          content: [{ type: "text", text: String(e instanceof Error ? e.message : e) }],
          isError: true,
        });
      }
    } else {
      rpcError(id, -32601, `method not found: ${method}`);
    }
  } catch (e) {
    rpcError(id, -32603, String(e instanceof Error ? e.message : e));
  }
}

const rl = readline.createInterface({ input: process.stdin });
rl.on("line", (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  let msg: JsonRpcMessage;
  try {
    msg = JSON.parse(trimmed) as JsonRpcMessage;
  } catch {
    console.error("fb-personal: ignoring unparseable line");
    return;
  }
  handle(msg).catch((e) => console.error("fb-personal: handler crash", e));
});
rl.on("close", () => {
  stopListening();
  if (bbpHandle) {
    // Best-effort: the process is exiting anyway (the endpoint file
    // intentionally stays behind, exactly like the Zalo/WhatsApp
    // reference bridges — a stale file fails the supervisor's hello
    // check and is never mistaken for a live bridge).
    bbpHandle.server.close();
    bbpHandle = null;
  }
  process.exit(0);
});

// BBP v1 surface (additive, P5): an HTTP listener on 127.0.0.1 in
// THIS process, sharing the session singleton above — one login,
// one MQTT listener. It never writes to stdout (the MCP transport)
// and a bind/start failure is logged to stderr only: the MCP server
// must keep working without it. Disable with FB_BBP_DISABLED=1.
let bbpHandle: BbpServerHandle | null = null;
if (process.env.FB_BBP_DISABLED !== "1") {
  startBbpServer()
    .then((h) => {
      bbpHandle = h;
    })
    .catch((e) => {
      console.error(
        "fb-personal: BBP surface failed to start (MCP continues):",
        String(e instanceof Error ? e.message : e).slice(0, 200)
      );
    });
}

console.error("fb-personal: MCP server ready (session: " + appStatePath() + ")");
