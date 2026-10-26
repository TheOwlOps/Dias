// Build a standalone single-file executable of the Facebook
// Personal bridge using Node's Single Executable Applications
// (SEA), mirroring channels/zalo-node/scripts/build-sea.mjs:
//
//   1. tsc compiles src/ to dist/;
//   2. esbuild bundles dist/server.js + its dependencies into one
//      CJS file — ONLY the MCP server and its library seam. The
//      Playwright login CLI (login-browser) is deliberately NOT in
//      the bundle: it needs a real Chromium on the target machine
//      and stays a dev-side script;
//   3. `node --experimental-sea-config` turns it into a SEA blob;
//   4. postject injects the blob into a copy of the current Node
//      binary.
//
// The result needs no Node installation and no node_modules on the
// target machine.
//
// Usage:
//   ASSET_NAME=facebook-personal-bridge-linux-x86_64 node scripts/build-sea.mjs
// ASSET_NAME defaults to facebook-personal-bridge-<platform>-<arch>[.exe].

import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import * as esbuild from "esbuild";
import { inject } from "postject";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const dist = path.join(root, "dist");
fs.mkdirSync(dist, { recursive: true });

const assetName =
  process.env.ASSET_NAME ??
  `facebook-personal-bridge-${process.platform}-${process.arch}${process.platform === "win32" ? ".exe" : ""}`;
const outPath = path.join(dist, assetName);
const bundlePath = path.join(dist, "bridge.cjs");
const blobPath = path.join(dist, "sea-prep.blob");
const seaConfigPath = path.join(dist, "sea-config.json");

console.log("[sea] compiling TypeScript (tsc)");
execFileSync(
  process.execPath,
  [path.join(root, "node_modules", "typescript", "bin", "tsc"), "-p", "tsconfig.json"],
  { stdio: "inherit", cwd: root }
);

console.log(`[sea] bundling -> ${path.relative(root, bundlePath)}`);
await esbuild.build({
  entryPoints: [path.join(root, "dist", "server.js")],
  bundle: true,
  platform: "node",
  format: "cjs",
  target: "node22",
  outfile: bundlePath,
  // Optional native accelerators of `ws`; it falls back to pure JS
  // when they are absent, and they cannot be bundled. `deasync` is
  // the same story inside http-cookie-agent: an optional native
  // module loaded only on the async_UNSTABLE cookie path, never
  // installed in the normal dev tree either.
  external: ["bufferutil", "utf-8-validate", "deasync"],
  plugins: [
    {
      // ws3-fca's src/utils/clients.js requires "./request" inside
      // getAccessFromBusiness, but the published package ships no
      // request.js — that code path is dead in the library itself
      // (the require throws, the library's own try/catch turns it
      // into a null token). Stub it with a module whose export
      // throws when CALLED, preserving the library's behavior:
      // require succeeds, the call fails inside its try/catch.
      name: "stub-ws3-missing-request",
      setup(build) {
        build.onResolve({ filter: /^\.\/request$/ }, (args) =>
          args.importer.endsWith(path.join("ws3-fca", "src", "utils", "clients.js"))
            ? { path: "ws3-missing-request", namespace: "stub" }
            : undefined
        );
        build.onLoad({ filter: /.*/, namespace: "stub" }, () => ({
          contents:
            "module.exports = { get: async () => { throw new Error('ws3-fca ./request module is missing from the published package'); } };",
        }));
      },
    },
  ],
  logLevel: "info",
});

console.log("[sea] generating blob");
fs.writeFileSync(
  seaConfigPath,
  JSON.stringify(
    {
      main: bundlePath,
      output: blobPath,
      disableExperimentalSEAWarning: true,
      useCodeCache: true,
    },
    null,
    2
  )
);
execFileSync(process.execPath, ["--experimental-sea-config", seaConfigPath], {
  stdio: "inherit",
});

console.log(`[sea] copying node binary -> ${path.relative(root, outPath)}`);
fs.copyFileSync(process.execPath, outPath);
if (process.platform !== "win32") fs.chmodSync(outPath, 0o755);

if (process.platform === "darwin") {
  // The injected resource invalidates the signature; drop it first,
  // re-sign ad-hoc afterwards (same trust level as the old unsigned
  // PyInstaller builds).
  try {
    execFileSync("codesign", ["--remove-signature", outPath], { stdio: "inherit" });
  } catch {
    console.warn("[sea] codesign --remove-signature failed (continuing)");
  }
}
if (process.platform === "win32") {
  // Remove the Authenticode signature before injection when signtool
  // is available (Windows SDK); the result is unsigned either way.
  const kitsRoot = "C:\\Program Files (x86)\\Windows Kits\\10\\bin";
  try {
    const versions = fs.readdirSync(kitsRoot).sort().reverse();
    for (const v of versions) {
      const signtool = path.join(kitsRoot, v, "x64", "signtool.exe");
      if (fs.existsSync(signtool)) {
        execFileSync(signtool, ["remove", "/s", outPath], { stdio: "inherit" });
        break;
      }
    }
  } catch {
    console.warn("[sea] signtool remove failed (continuing)");
  }
}

console.log("[sea] injecting blob");
await inject(outPath, "NODE_SEA_BLOB", fs.readFileSync(blobPath), {
  sentinelFuse: "NODE_SEA_FUSE_fce680ab2cc467b6e072b8b5df1996b2",
  ...(process.platform === "darwin" ? { machoSegmentName: "NODE_SEA" } : {}),
});

if (process.platform === "darwin") {
  execFileSync("codesign", ["--force", "--sign", "-", outPath], { stdio: "inherit" });
}

const size = fs.statSync(outPath).size;
console.log(`[sea] done: ${outPath} (${size} bytes)`);
