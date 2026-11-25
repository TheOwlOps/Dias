"use strict";
/*
 * Boom Setup UI.
 * Real mode: window.__TAURI__ exists -> listen for `installer-progress`
 * events from the Rust engine and invoke `start_install` on load.
 * Mock mode (plain browser / web build): simulate the same event shape;
 * ?state=start|mid|details|error|done freezes one state for screenshots.
 */

const $ = (id) => document.getElementById(id);
const els = {
  close: $("btn-close"),
  status: $("status-line"),
  fill: $("fill"),
  percent: $("percent"),
  progressRow: $("progress-row"),
  errorBlock: $("error-block"),
  errorText: $("error-text"),
  errorLogPath: $("error-logpath"),
  logWrap: $("log-wrap"),
  log: $("log"),
  details: $("btn-details"),
};

const inTauri = typeof window.__TAURI__ !== "undefined";
const invoke = inTauri
  ? (cmd) => window.__TAURI__.core.invoke(cmd)
  : () => Promise.resolve();

let lastStatus = null;
let detailsOpen = false;

function setStatus(html, isDone) {
  if (html === lastStatus) return;
  lastStatus = html;
  els.status.classList.add("fading");
  setTimeout(() => {
    els.status.innerHTML = html;
    els.status.classList.toggle("done", !!isDone);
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
  els.percent.textContent = percent + "%";

  els.close.classList.toggle("locked", p.canClose === false);

  if (Array.isArray(p.logLines)) {
    els.log.textContent = p.logLines.join("\n");
    els.log.scrollTop = els.log.scrollHeight;
  }

  if (p.stage === "error") {
    els.progressRow.style.visibility = "hidden";
    els.status.style.visibility = "hidden";
    els.errorBlock.hidden = false;
    els.errorText.textContent = p.status || "Cài đặt chưa hoàn tất.";
    els.errorLogPath.textContent = p.logPath ? "Nhật ký: " + p.logPath : "";
    return;
  }
  els.errorBlock.hidden = true;
  els.progressRow.style.visibility = "";
  els.status.style.visibility = "";

  if (p.stage === "done") {
    setStatus('<span class="check">&#10003;</span>Đang mở Boom…', true);
  } else {
    setStatus(p.status || "", false);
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
  start: { stage: "extract", percent: 2, status: "Đang chuẩn bị…", logLines: SAMPLE_LOG.slice(0, 1), canClose: true },
  mid: { stage: "install", percent: 57, status: "Đang cài đặt…", logLines: SAMPLE_LOG, canClose: false },
  details: { stage: "install", percent: 57, status: "Đang cài đặt…", logLines: SAMPLE_LOG, canClose: false },
  error: {
    stage: "error", percent: 57,
    status: "Cài đặt chưa hoàn tất — hãy bấm Thử lại để cài lại từ đầu.",
    logLines: SAMPLE_LOG.concat(["10:25:02 error — tiến trình cài đặt thoát, mã 1"]),
    logPath: SAMPLE_LOG_PATH, canClose: true,
  },
  done: { stage: "done", percent: 100, status: "Hoàn tất", logLines: SAMPLE_LOG.concat(["10:25:40 finalize — hoàn tất, đang mở Boom"]), canClose: true },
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
      p = { stage: "extract", percent: (t / 3) * 8, status: "Đang chuẩn bị…", logLines: lines.slice(), canClose: true };
    } else if (t < 17) {
      pushLine("install", SAMPLE_LOG[1]);
      if (t > 10) pushLine("mid", SAMPLE_LOG[2]);
      p = { stage: "install", percent: 15 + ((t - 3) / 14) * 73, status: "Đang cài đặt…", logLines: lines.slice(), canClose: false };
    } else if (t < 19.5) {
      p = { stage: "finalize", percent: 88 + ((t - 17) / 2.5) * 12, status: "Sắp xong…", logLines: lines.slice(), canClose: false };
    } else {
      clearInterval(mockTimer);
      mockTimer = null;
      p = { stage: "done", percent: 100, status: "Hoàn tất", logLines: lines.concat(["10:25:40 finalize — hoàn tất, đang mở Boom"]), canClose: true };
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
