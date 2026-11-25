"use strict";
/*
 * Boom Setup UI — Claude-style splash.
 * Real mode: window.__TAURI__ exists -> listen for `installer-progress`
 * events from the Rust engine and invoke `start_install` on load.
 * Mock mode (plain browser / web build): simulate the same event shape;
 * ?state=start|mid|details|error|done freezes one state for screenshots.
 *
 * Status line: one line only, "Đang cài đặt… 57% (183 of 318 MB)".
 * MB: bytesDone floored, bytesTotal rounded to nearest (1 MB = 1.000.000
 * byte) — so the real expectedBytes 317.576.861 shows as 318 MB and the
 * payload 122.107.388 as 122 MB, matching the brief. Error shows exactly
 * one sentence, no %/MB. Done shows "Hoàn tất — Đang mở Boom…".
 *
 * Deviation from the original brief, per the Claude reference Son sent:
 * no "Chi tiết" toggle and no log while installing — the log is only
 * reachable from the error state. Live effects (mascot breathe +
 * progress shimmer) run only while installing.
 */

const $ = (id) => document.getElementById(id);
const els = {
  close: $("btn-close"),
  status: $("status-line"),
  fill: $("fill"),
  progress: $("progress"),
  errorBlock: $("error-block"),
  errorText: $("error-text"),
  errorLogPath: $("error-logpath"),
  logWrap: $("log-wrap"),
  log: $("log"),
  details: $("btn-details"),
};

const PAYLOAD_BYTES = 122107388; // Boom_0.4.3_x64-setup.exe
const EXPECTED_BYTES = 317576861; // installed bytes, from 7z listing

const inTauri = typeof window.__TAURI__ !== "undefined";
const invoke = inTauri
  ? (cmd) => window.__TAURI__.core.invoke(cmd)
  : () => Promise.resolve();

let lastStatus = null;
let detailsOpen = false;

const MB = 1000000;
const floorMB = (bytes) => Math.floor((bytes || 0) / MB);
const roundMB = (bytes) => Math.round((bytes || 0) / MB);

function setStatus(html) {
  if (html === lastStatus) return;
  lastStatus = html;
  els.status.classList.add("fading");
  setTimeout(() => {
    els.status.innerHTML = html;
    els.status.classList.remove("fading");
  }, 160);
}

function setDetails(open) {
  detailsOpen = open;
  els.logWrap.hidden = !open;
  els.details.setAttribute("aria-expanded", String(open));
}

function applyProgress(p) {
  const percent = Math.max(0, Math.min(100, Math.round(p.percent || 0)));
  els.fill.style.width = percent + "%";

  const installing = p.stage === "extract" || p.stage === "install" || p.stage === "finalize";
  document.body.classList.toggle("installing", installing);
  document.body.classList.toggle("state-error", p.stage === "error");

  els.close.classList.toggle("locked", p.canClose === false);

  if (Array.isArray(p.logLines)) {
    els.log.textContent = p.logLines.join("\n");
    els.log.scrollTop = els.log.scrollHeight;
  }

  if (p.stage === "error") {
    els.progress.hidden = true;
    els.status.hidden = true;
    els.errorBlock.hidden = false;
    els.errorText.textContent = p.status || "Cài đặt chưa hoàn tất.";
    els.errorLogPath.textContent = p.logPath ? "Nhật ký: " + p.logPath : "";
    return;
  }
  els.errorBlock.hidden = true;
  els.progress.hidden = false;
  els.status.hidden = false;

  if (p.stage === "done") {
    setStatus('<span class="check">&#10003;</span>Hoàn tất — Đang mở Boom…');
  } else {
    const doneMB = floorMB(p.bytesDone);
    const totalMB = roundMB(p.bytesTotal);
    setStatus(`${p.status || ""} ${percent}% (${doneMB} of ${totalMB} MB)`);
  }
}

/* ---------------- wiring ---------------- */

els.close.addEventListener("click", () => invoke("close_app"));
$("btn-close2").addEventListener("click", () => invoke("close_app"));
$("btn-openlog").addEventListener("click", () => {
  if (inTauri) invoke("open_log");
  else setDetails(true);
});
$("btn-retry").addEventListener("click", () => {
  if (inTauri) invoke("retry_install");
  else runMockTimeline();
});
els.details.addEventListener("click", () => setDetails(!detailsOpen));

/* ---------------- mock mode ---------------- */

const SAMPLE_LOG = [
  "10:24:31 extract — đã giải nén gói cài đặt",
  "10:24:33 install — bắt đầu cài đặt",
  "10:24:47 install — đã ghi 181 / 317 MB",
];
const SAMPLE_LOG_PATH = "%LOCALAPPDATA%\\Boom\\logs\\installer-shell.log";

const FROZEN = {
  start: {
    stage: "extract", percent: 2, status: "Đang chuẩn bị…",
    bytesDone: 2442147, bytesTotal: PAYLOAD_BYTES,
    logLines: SAMPLE_LOG.slice(0, 1), canClose: true,
  },
  mid: {
    stage: "install", percent: 57, status: "Đang cài đặt…",
    bytesDone: 183000000, bytesTotal: EXPECTED_BYTES,
    logLines: SAMPLE_LOG, canClose: false,
  },
  // "details" is now the error state with the log open.
  details: {
    stage: "error", percent: 57,
    status: "Cài đặt chưa hoàn tất — hãy bấm Thử lại để cài lại từ đầu.",
    bytesDone: 183000000, bytesTotal: EXPECTED_BYTES,
    logLines: SAMPLE_LOG.concat(["10:25:02 error — tiến trình cài đặt thoát, mã 1"]),
    logPath: SAMPLE_LOG_PATH, canClose: true,
  },
  error: {
    stage: "error", percent: 57,
    status: "Cài đặt chưa hoàn tất — hãy bấm Thử lại để cài lại từ đầu.",
    bytesDone: 183000000, bytesTotal: EXPECTED_BYTES,
    logLines: SAMPLE_LOG.concat(["10:25:02 error — tiến trình cài đặt thoát, mã 1"]),
    logPath: SAMPLE_LOG_PATH, canClose: true,
  },
  done: {
    stage: "done", percent: 100, status: "Hoàn tất",
    bytesDone: EXPECTED_BYTES, bytesTotal: EXPECTED_BYTES,
    logLines: SAMPLE_LOG.concat(["10:25:40 finalize — hoàn tất, đang mở Boom"]),
    canClose: true,
  },
};

let mockTimer = null;
function runMockTimeline() {
  if (mockTimer) clearInterval(mockTimer);
  const t0 = Date.now();
  const lines = [];
  const pushed = new Set();
  const pushLine = (key, line) => {
    if (!pushed.has(key)) { pushed.add(key); lines.push(line); }
  };
  mockTimer = setInterval(() => {
    const t = (Date.now() - t0) / 1000; // seconds, total ~20
    let p;
    if (t < 3) {
      pushLine("extract", SAMPLE_LOG[0]);
      const pct = (t / 3) * 8;
      p = {
        stage: "extract", percent: pct, status: "Đang chuẩn bị…",
        bytesDone: (pct / 8) * PAYLOAD_BYTES, bytesTotal: PAYLOAD_BYTES,
        logLines: lines.slice(), canClose: true,
      };
    } else if (t < 17) {
      pushLine("install", SAMPLE_LOG[1]);
      if (t > 10) pushLine("mid", SAMPLE_LOG[2]);
      const pct = 15 + ((t - 3) / 14) * 73;
      p = {
        stage: "install", percent: pct, status: "Đang cài đặt…",
        bytesDone: ((pct - 15) / 73) * EXPECTED_BYTES, bytesTotal: EXPECTED_BYTES,
        logLines: lines.slice(), canClose: false,
      };
    } else if (t < 19.5) {
      const pct = 88 + ((t - 17) / 2.5) * 12;
      p = {
        stage: "finalize", percent: pct, status: "Sắp xong…",
        bytesDone: ((pct - 15) / 73) * EXPECTED_BYTES, bytesTotal: EXPECTED_BYTES,
        logLines: lines.slice(), canClose: false,
      };
    } else {
      clearInterval(mockTimer);
      mockTimer = null;
      p = {
        stage: "done", percent: 100, status: "Hoàn tất",
        bytesDone: EXPECTED_BYTES, bytesTotal: EXPECTED_BYTES,
        logLines: lines.concat(["10:25:40 finalize — hoàn tất, đang mở Boom"]),
        canClose: true,
      };
    }
    applyProgress(p);
  }, 120);
}

/* ---------------- boot ---------------- */

if (inTauri) {
  window.__TAURI__.event.listen("installer-progress", (e) => applyProgress(e.payload));
  invoke("start_install");
} else {
  const state = new URLSearchParams(location.search).get("state");
  if (state && FROZEN[state]) {
    // Freeze: paint the final width instantly, no 300ms slide-in.
    els.fill.style.transition = "none";
    applyProgress(FROZEN[state]);
    if (state === "details") setDetails(true);
    requestAnimationFrame(() => { els.fill.style.transition = ""; });
  } else {
    runMockTimeline();
  }
}
