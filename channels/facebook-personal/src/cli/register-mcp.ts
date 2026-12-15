#!/usr/bin/env node
// Dias Facebook Personal — register this bridge with Dias.
//
// Merges one entry ("facebook-personal") into $DIAS_HOME/mcp.json so
// Dias's MCP client spawns the bridge server over stdio and the fb_*
// tools become available to bots as mcp_facebook-personal_fb_*.
// Idempotent: re-running refreshes the entry in place; other servers
// and settings in mcp.json are preserved, and the file keeps mode
// 0600. The entry points at the compiled dist/server.js.

import * as fs from "fs";
import * as path from "path";
import { diasHome } from "../config";

function main(): void {
  const home = diasHome();
  const file = path.join(home, "mcp.json");
  let data: { mcpServers: Record<string, unknown> } = { mcpServers: {} };
  if (fs.existsSync(file)) {
    try {
      data = JSON.parse(fs.readFileSync(file, "utf8")) as typeof data;
    } catch (e) {
      console.log(
        JSON.stringify({
          status: "error",
          error: `existing mcp.json is not valid JSON: ${e instanceof Error ? e.message : String(e)}`,
        })
      );
      process.exit(2);
    }
  }
  if (!data.mcpServers || typeof data.mcpServers !== "object") data.mcpServers = {};
  data.mcpServers["facebook-personal"] = {
    command: "node",
    args: [path.join(__dirname, "..", "server.js")],
    env: { DIAS_HOME: home },
    disabled: false,
  };
  fs.mkdirSync(home, { recursive: true });
  fs.writeFileSync(file, JSON.stringify(data, null, 2) + "\n", { mode: 0o600 });
  fs.chmodSync(file, 0o600);
  console.log(JSON.stringify({ status: "registered", server: "facebook-personal", mcp_json: file }));
}

main();
