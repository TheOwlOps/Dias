#!/usr/bin/env node
// Boom Facebook Personal — register this bridge with Boom.
//
// Merges one entry ("facebook-personal") into $BOOM_HOME/mcp.json so
// Boom's MCP client spawns server.js over stdio and the fb_* tools
// become available to bots as mcp_facebook-personal_fb_*. Idempotent:
// re-running refreshes the entry in place; other servers and settings
// in mcp.json are preserved, and the file keeps mode 0600.

"use strict";

const fs = require("fs");
const os = require("os");
const path = require("path");

function boomHome() {
  return process.env.BOOM_HOME || path.join(os.homedir(), ".boom");
}

function main() {
  const home = boomHome();
  const file = path.join(home, "mcp.json");
  let data = { mcpServers: {} };
  if (fs.existsSync(file)) {
    try {
      data = JSON.parse(fs.readFileSync(file, "utf8"));
    } catch (e) {
      console.log(JSON.stringify({ status: "error", error: `existing mcp.json is not valid JSON: ${e.message}` }));
      process.exit(2);
    }
  }
  if (!data.mcpServers || typeof data.mcpServers !== "object") data.mcpServers = {};
  data.mcpServers["facebook-personal"] = {
    command: "node",
    args: [path.join(__dirname, "server.js")],
    env: { BOOM_HOME: home },
    disabled: false,
  };
  fs.mkdirSync(home, { recursive: true });
  fs.writeFileSync(file, JSON.stringify(data, null, 2) + "\n", { mode: 0o600 });
  fs.chmodSync(file, 0o600);
  console.log(JSON.stringify({ status: "registered", server: "facebook-personal", mcp_json: file }));
}

main();
