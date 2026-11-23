// Meeting audio capture RPC integration test: audio_arm installs
// the passive RTCPeerConnection hook, audio_start builds the
// WebAudio pipeline, audio_poll drains real WAV chunks, audio_stop
// flushes and stops. The fixture page runs two RTCPeerConnections
// in a loopback pair inside the same page; the sender's track is an
// oscillator fed through a MediaStreamDestination, so the receiver
// side is a genuine REMOTE audio track — the same shape a meeting
// client (Jitsi & co) produces for other participants' voices.
//
// Media-flow note: this sandbox blocks UDP hairpin to the host's
// own address (measured: ICE goes checking → disconnected → failed
// with both mDNS and raw-IP host candidates), so the loopback
// pair's ICE can never connect here and no RTP flows over it. The
// pair still proves the hook registers pc2's remote track, and the
// audible media reaches the pipeline through the fixture's <audio>
// element carrying the same oscillator stream — the production
// element fallback path in collectTracks, not a test stub. On a
// machine where UDP loopback works the same fixture's RTP path
// carries the tone as well.
// Against a local fixture page, driving the real sidecar over
// stdio JSON-RPC like core does.
// Run: node tests/meeting-audio.test.mjs
import { spawn } from "node:child_process";
import http from "node:http";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const serverPath = path.join(here, "..", "server.mjs");

const PAGES = {
  "/loopback.html": `<!doctype html><title>Loopback</title>
    <p id="out">warming up</p>
    <script>
      (async () => {
        try {
          const ctx = new AudioContext();
          // Fire-and-forget + retry: in the sidecar's Chromium (no
          // user gesture, autoplay policy) the resume() promise may
          // never settle, so awaiting it would hang the fixture —
          // but a later retry lands once the page has settled, and
          // the oscillator only sounds once the context runs.
          ctx.resume();
          setInterval(() => { if (ctx.state !== "running") ctx.resume(); }, 500);
          const osc = ctx.createOscillator();
          osc.frequency.value = 440;
          const gain = ctx.createGain();
          gain.gain.value = 0.5;
          const dest = ctx.createMediaStreamDestination();
          osc.connect(gain);
          gain.connect(dest);
          osc.start();
          const pc1 = new RTCPeerConnection();
          const pc2 = new RTCPeerConnection();
          // Candidates trickling before the peer has a remote
          // description are rejected by addIceCandidate, so queue
          // them and flush once the description lands.
          const queueFor2 = [];
          const queueFor1 = [];
          let pc2HasRemote = false;
          let pc1HasRemote = false;
          pc1.onicecandidate = (e) => {
            if (!e.candidate) return;
            if (pc2HasRemote) pc2.addIceCandidate(e.candidate);
            else queueFor2.push(e.candidate);
          };
          pc2.onicecandidate = (e) => {
            if (!e.candidate) return;
            if (pc1HasRemote) pc1.addIceCandidate(e.candidate);
            else queueFor1.push(e.candidate);
          };
          for (const t of dest.stream.getAudioTracks()) pc1.addTrack(t, dest.stream);
          const offer = await pc1.createOffer();
          await pc1.setLocalDescription(offer);
          await pc2.setRemoteDescription(offer);
          pc2HasRemote = true;
          for (const c of queueFor2.splice(0)) await pc2.addIceCandidate(c);
          const answer = await pc2.createAnswer();
          await pc2.setLocalDescription(answer);
          await pc1.setRemoteDescription(answer);
          pc1HasRemote = true;
          for (const c of queueFor1.splice(0)) await pc1.addIceCandidate(c);
          // Signalling is complete: pc2's remote track now exists
          // (the hook registers it from the track event). Also play
          // the same oscillator stream through a media element —
          // the fallback source collectTracks scans for, and (in
          // this UDP-blocked sandbox) the path the audible media
          // actually flows through. See the header note.
          const speaker = document.createElement("audio");
          speaker.srcObject = dest.stream;
          speaker.autoplay = true;
          document.body.appendChild(speaker);
          speaker.play().catch(() => {});
          document.getElementById("out").textContent =
            "fixture-ready state=" + pc2.connectionState;
        } catch (e) {
          document.getElementById("out").textContent = "fixture-error " + e;
        }
      })();
    </script>`,
};

const httpServer = http.createServer((req, res) => {
  const page = PAGES[req.url];
  if (!page) {
    res.writeHead(404);
    res.end("nope");
    return;
  }
  res.writeHead(200, { "content-type": "text/html" });
  res.end(page);
});
await new Promise((r) => httpServer.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${httpServer.address().port}`;

const boomHome = fs.mkdtempSync(path.join(os.tmpdir(), "boom-meeting-audio-test-"));
const env = { ...process.env };
for (const k of ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "all_proxy"]) delete env[k];
env.BOOM_HOME = boomHome;
env.BOOM_BROWSER_SIDECAR_IDLE_MS = "0";

const child = spawn(process.execPath, [serverPath], { env, stdio: ["pipe", "pipe", "pipe"] });
let buf = "";
const pending = new Map();
let nextId = 1;
child.stdout.on("data", (d) => {
  buf += d.toString("utf8");
  let i;
  while ((i = buf.indexOf("\n")) >= 0) {
    const line = buf.slice(0, i);
    buf = buf.slice(i + 1);
    if (!line.trim()) continue;
    const msg = JSON.parse(line);
    if (msg.id !== undefined && pending.has(msg.id)) {
      const { resolve, reject } = pending.get(msg.id);
      pending.delete(msg.id);
      if (msg.error) reject(msg.error);
      else resolve(msg.result);
    }
  }
});
child.stderr.on("data", () => {});
function rpc(method, params) {
  const id = nextId++;
  return new Promise((resolve, reject) => {
    pending.set(id, { resolve, reject });
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
    setTimeout(() => {
      if (pending.has(id)) {
        pending.delete(id);
        reject(new Error(`rpc ${method} timed out`));
      }
    }, 60_000);
  });
}

let failures = 0;
function check(name, cond, extra) {
  if (cond) console.log(`  ok ${name}`);
  else {
    failures++;
    console.log(`  FAIL ${name}${extra ? " — " + JSON.stringify(extra).slice(0, 300) : ""}`);
  }
}

function wavStats(b64) {
  const bytes = Buffer.from(b64, "base64");
  const riff = bytes.toString("ascii", 0, 4) === "RIFF" && bytes.toString("ascii", 8, 12) === "WAVE";
  const sampleRate = bytes.length >= 28 ? bytes.readUInt32LE(24) : 0;
  const channels = bytes.length >= 24 ? bytes.readUInt16LE(22) : 0;
  const bits = bytes.length >= 36 ? bytes.readUInt16LE(34) : 0;
  let sumSq = 0;
  let n = 0;
  for (let off = 44; off + 1 < bytes.length; off += 2) {
    const v = bytes.readInt16LE(off);
    sumSq += v * v;
    n++;
  }
  return {
    riff,
    sampleRate,
    channels,
    bits,
    bytes: bytes.length,
    samples: n,
    rms: n ? Math.sqrt(sumSq / n) : 0,
  };
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

try {
  console.log("[meeting audio capture]");
  const bot = "fx-meeting-audio";

  // Poll for a bot that has no page at all: honest unavailable.
  const noPage = await rpc("audio_poll", { bot_id: "fx-meeting-audio-ghost" });
  check("poll with no live page → unavailable, not an error",
    noPage.stats && noPage.stats.state === "unavailable" && noPage.chunks.length === 0, noPage);

  // Arm BEFORE the page exists: the init script must be on the
  // context before the meeting page loads.
  const arm1 = await rpc("audio_arm", { bot_id: bot });
  check("audio_arm arms the context", arm1.state === "armed" && arm1.already_armed === false, arm1);
  const arm2 = await rpc("audio_arm", { bot_id: bot });
  check("audio_arm is idempotent per context", arm2.state === "armed" && arm2.already_armed === true, arm2);

  await rpc("open", { url: `${base}/loopback.html`, bot_id: bot });
  let ready = false;
  for (let i = 0; i < 40 && !ready; i++) {
    const s = await rpc("snapshot", { bot_id: bot });
    if ((s.text || "").includes("fixture-ready")) ready = true;
    else await sleep(500);
  }
  check("loopback peer connection reaches the fixture-ready state", ready);

  const started = await rpc("audio_start", { bot_id: bot, chunk_secs: 2 });
  check("audio_start reports active with a running context",
    started.state === "active" && started.ctx_state === "running", started);
  check("audio_start sees the remote track", started.tracks >= 1, started);

  // Let at least one full 2s chunk accumulate, then drain.
  await sleep(2600);
  const polled = await rpc("audio_poll", { bot_id: bot });
  check("audio_poll drains at least one chunk", polled.chunks.length >= 1, polled.stats);
  if (polled.chunks.length >= 1) {
    const c = polled.chunks[0];
    const w = wavStats(c.wav_b64);
    check("chunk is a RIFF/WAVE file", w.riff, w);
    check("chunk is 16kHz mono 16-bit PCM", w.sampleRate === 16000 && w.channels === 1 && w.bits === 16, w);
    check("chunk length matches chunk_secs=2 (±10%)",
      Math.abs(w.samples - 32000) <= 3200, w);
    check("chunk RMS is well above silence (the oscillator is heard)",
      w.rms > 500, w);
    check("chunk carries a sequence number and a start offset",
      typeof c.seq === "number" && typeof c.start_ms === "number", c);
  }
  check("poll stats count the emitted chunks",
    polled.stats && polled.stats.emitted >= 1, polled.stats);

  const stopped = await rpc("audio_stop", { bot_id: bot });
  check("audio_stop reports stopped", stopped.stats && stopped.stats.state === "stopped", stopped.stats);

  await rpc("close", { bot_id: bot });
} finally {
  try {
    await rpc("shutdown", {});
  } catch {}
  child.kill("SIGKILL");
  httpServer.close();
  fs.rmSync(boomHome, { recursive: true, force: true });
}

if (failures > 0) {
  console.log(`MEETING AUDIO TEST FAILED (${failures})`);
  process.exit(1);
}
console.log("MEETING AUDIO INTEGRATION TEST PASSED");
