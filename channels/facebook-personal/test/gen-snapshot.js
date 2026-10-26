// One-off generator for test/tools-snapshot.json: boots a bridge
// entry (default the built dist/server.js), asks tools/list,
// sorts by tool name and writes the snapshot. Run manually:
//   node test/gen-snapshot.js [entry.js]
"use strict";
const { spawn } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const entry = process.argv[2] || path.join(__dirname, "..", "dist", "server.js");
const home = fs.mkdtempSync(path.join(os.tmpdir(), "fb-snapgen-"));
const child = spawn(process.execPath, [entry], {
  env: { ...process.env, BOOM_HOME: home, FB_APPSTATE_PATH: path.join(home, "no-session.json") },
  stdio: ["pipe", "pipe", "pipe"],
});
let buf = "";
child.stdout.setEncoding("utf8");
child.stdout.on("data", (d) => {
  buf += d;
  let idx;
  while ((idx = buf.indexOf("\n")) >= 0) {
    const line = buf.slice(0, idx).trim();
    buf = buf.slice(idx + 1);
    if (!line) continue;
    const msg = JSON.parse(line);
    if (msg.id === 2) {
      const tools = [...msg.result.tools].sort((a, b) => a.name.localeCompare(b.name));
      fs.writeFileSync(path.join(__dirname, "tools-snapshot.json"), JSON.stringify(tools, null, 2) + "\n");
      console.log(`wrote ${tools.length} tool schemas`);
      child.stdin.end();
      child.kill();
      process.exit(0);
    }
  }
});
child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2024-11-05" } }) + "\n");
child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id: 2, method: "tools/list", params: {} }) + "\n");
setTimeout(() => { console.error("timeout"); process.exit(1); }, 15000);
