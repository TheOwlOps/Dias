#!/usr/bin/env node
// Dias browser-automation sidecar — Bot Browser v2 (pool).
//
// A persistent JSON-RPC 2.0 process over stdio (one JSON object per
// line, the hand-rolled style of channels/facebook-personal/server.js)
// spawned lazily by dias-core's browser tools
// (braining/dias-core/src/tools/browser.rs), which own its lifecycle:
// the sidecar exits when stdin closes.
//
// v1 of this sidecar drove ONE browser with ONE page shared by every
// caller. v2 is a per-bot pool built on one rule from the Bot Browser
// v2 design (~/workspace/analysis/dias/bot-browser-v2-design.md):
// OWNERSHIP IS PERMANENT, LIVENESS IS RENTED. Every bot owns a profile
// on disk at $DIAS_HOME/bots/<bot_id>/browser/; live Chromium
// resources are pooled and released when the bot goes idle — closing
// or evicting a bot never loses its logins, because the profile on
// disk IS the bot's browser state.
//
// Pool shape (v3, persistent profiles):
//   * one Chromium process per live bot, launched by Playwright as a
//     PERSISTENT context (chromium.launchPersistentContext) whose
//     user-data-dir is the bot's own on-disk profile:
//     $DIAS_HOME/bots/<bot_id>/browser/profile/. Status reports each
//     bot's process as its "shard" (shards / shard_details), so the
//     wire shape is unchanged from the shared-process pool era.
//   * tiers: hot = has an open page, warm = context alive, page
//     closed, cold = nothing live, profile on disk only. A periodic
//     sweep cools idle bots (hot -> warm after DIAS_BROWSER_HOT_IDLE_MS,
//     warm -> cold after DIAS_BROWSER_WARM_IDLE_MS), and `open`
//     enforces the caps by cooling/evicting the LRU *other* bot — the
//     requester is most-recently-used by definition, never its own
//     victim. Caps default from total RAM (<=9GB: hot 2 / warm 6;
//     <=17GB: hot 4 / warm 12; else hot 8 / warm 24). Cooling/evicting
//     now closes the bot's context (its Chromium exits); the profile
//     directory stays on disk and the next ensure relaunches from it.
//
// Persistence coverage: a real Chromium user-data-dir persists
// everything a desktop profile persists — cookies, localStorage,
// IndexedDB, service-worker state. Two derived artifacts ride along:
//   * storage-state.json — a storageState() SNAPSHOT of the live
//     context, still written at the same triggers (debounced saves,
//     tier-downs, shutdown). It is no longer the source of truth;
//     it exists so (a) dias-core's awareness reader can report the
//     bot's saved-session sites from disk, and (b) SESSION cookies
//     (no expiry) survive a browser close: Chromium drops them when
//     the process exits even with a persistent profile, so every
//     launch re-adds the snapshot's session cookies via addCookies
//     (idempotent overwrite by name/domain/path). Persistent
//     cookies are NOT re-added — the profile's own cookie store is
//     authoritative for them, so a site's logout/expiry is never
//     resurrected from a stale snapshot.
//   * Legacy migration: a bot whose profile predates persistent
//     contexts (storage-state.json exists, no profile/ dir yet) is
//     seeded on its first ensure — every snapshot cookie is added
//     and each origin's localStorage pairs are written by visiting
//     the origin (best-effort per origin: a dead origin loses only
//     its localStorage, never the cookies), then profile.json is
//     stamped persistent_migrated_ms so it never re-seeds.
//
// Methods (every method takes an optional bot_id, default "default"):
//   open     {bot_id?, url}               navigate, then snapshot
//   snapshot {bot_id?}                    {title, url, text, elements[]}
//   click    {bot_id?, ref}               click a snapshot ref, then snapshot
//   type     {bot_id?, ref, text, submit} fill a field, then snapshot
//            {bot_id?, fields: [{ref, text}…], submit} batch-fill up
//            to 12 fields in one call (per-field results ride on the
//            returned snapshot's `fields`); selects resolve by label,
//            then value, then numeric index (selectOption)
//   scroll   {bot_id?, direction?, amount?} scroll the page viewport
//            (direction down|up|top|bottom, default down; amount px
//            for down/up, default one viewport, clamped 100..5000),
//            then snapshot; the result carries `scroll` metrics and
//            the usual `change` summary (Q4 follow-up, A-GAP-11)
//   close    {bot_id?}                    cool the bot fully (profile kept)
//   purge    {bot_id?}                    PERMANENTLY delete the bot's
//                                         computer: live context closed
//                                         WITHOUT saving, in-memory
//                                         records dropped, on-disk
//                                         browser profile dir deleted
//                                         (idempotent; downloads and
//                                         other bots/<id>/ files kept)
//   status   {}                           pool observability payload
//   warmup   {bot_id?}                    launch the bot's persistent
//                                         context only (warm tier, no
//                                         page/navigation): turn-start
//                                         pre-warm so a later open/view
//                                         skips the Chromium launch;
//                                         idle-reaped like any warm bot
//
// Fast lane (WS-A): `status` (read-only) and `view_start` for an
// already-hot bot (screencast attach only) are answered OUTSIDE the
// request queue when the running queue step cannot tear a page
// down — see tryFastLane. Takeover D2 adds `control_set` and
// `help_set`: they only mutate their own per-bot maps, so a take
// lands immediately instead of waiting behind an in-flight bot
// call. Everything else, and every fast-lane decline, takes the
// serialized queue exactly as before.
//
// v2 (live view + takeover) methods:
//   view_start  {bot_id?}                 start a CDP screencast of the
//                                         bot's page; frames arrive as
//                                         stdio notifications:
//                                         {"jsonrpc":"2.0","method":"frame",
//                                          "params":{bot_id, jpeg_base64,
//                                          width, height}}
//   view_stop   {bot_id?}                 stop the screencast
//   input       {bot_id?, kind, ...}      human input on the viewed page:
//                                         kind "mouse" {action: down|up|
//                                         move|wheel, x, y, button?,
//                                         deltaX?, deltaY?} or kind "key"
//                                         {key, text?}, via CDP Input.*
//                                         REFUSED with INPUT_NOT_HELD
//                                         unless the user currently
//                                         holds control of this bot
//                                         (control_set held:true) —
//                                         the gate is server-side,
//                                         not just the desktop UI.
//   control_set {bot_id?, held,           action barrier: while held, the
//                help_outcome?}           BOT methods open/click/type are
//                                         REFUSED with CONTROL_HELD (never
//                                         queued) — one driver at a time.
//                                         Releasing control also clears
//                                         any help request (release
//                                         implies resolved). A release
//                                         may carry help_outcome
//                                         "done"|"skipped" (Wave 6): with
//                                         a help request pending it is
//                                         recorded as the bot's
//                                         last_help_resolution in
//                                         status; without one, or
//                                         without an outcome, nothing
//                                         is recorded.
//   help_set    {bot_id?, reason|null}    set/clear a help request (the
//                                         bot is stuck: 2FA, login wall);
//                                         surfaced in `status`.
//   fill_login  {bot_id?, username, password}
//                                         fill the page's login form.
//                                         SECRECY RULE: the credential
//                                         values are never logged, never
//                                         echoed into results, snapshots
//                                         or status (snapshots omit
//                                         password-field values entirely).
//   geolocation {bot_id?}                Internal plumbing for core's
//                                         get_current_location cascade —
//                                         NOT a bot tool: grant the
//                                         geolocation permission on the
//                                         bot's live page (CDP
//                                         Browser.setPermission, context
//                                         grantPermissions fallback) and
//                                         read ONE navigator.geolocation
//                                         fix. NEVER hydrates a cold
//                                         bot: no live page →
//                                         {ok:false, code:"NO_PAGE"}.
//   classify_refs {bot_id?, refs}         Phase 5 typed-password consent
//                                         probe (internal plumbing for
//                                         core's approval gate — NOT a
//                                         bot tool): classify each ref's
//                                         LIVE field class (password /
//                                         other / unknown) without ever
//                                         hydrating a cold bot. Password
//                                         verdicts are recorded per bot
//                                         so the `type` handler's
//                                         dispatch re-check can tell a
//                                         consented fill from an ungated
//                                         one (see passwordProbeRecords).
//
// Downloads are intercepted per context: each event re-reads
// $DIAS_HOME/browser-permissions.json. Policy mirrors dias-core's
// contract in tools/browser.rs: a missing file or missing "download"
// key allows the download, "download":"deny" cancels it, and a file
// that exists but is not valid JSON denies gated actions rather
// than silently allowing. Allowed downloads save into
// $DIAS_HOME/bots/<bot_id>/downloads/ subject to quotas
// (DIAS_BROWSER_DOWNLOAD_MAX_FILE_MB / _MAX_TOTAL_MB / _MAX_FILES).
// Outcomes — saved, denied, failed, quota_exceeded — are recorded
// and surfaced as `downloads` in `status`.
//
// Requests still serialize on one queue, but every call has a
// deadline (DIAS_BROWSER_CALL_TIMEOUT_MS): a wedged call fails with
// CALL_TIMEOUT, its bot is recycled, and the queue moves on. Inside
// that outer deadline, each action phase has its own watchdog
// (DIAS_BROWSER_ACTION_TIMEOUT_MS for click/type dispatch, ..._SNAPSHOT_
// _MS for the whole snapshot, ..._KEY_PRESS_MS for Enter, ..._RESOLVE_
// _MS for element lookup, ..._LAUNCH_MS for Chromium launch — see the
// Q4 block at the constants): a hung phase fails fast with
// ACTION_TIMEOUT instead of burning the whole 75s.
// Shutdown is deadline-bounded (DIAS_BROWSER_SHUTDOWN_TIMEOUT_MS)
// and force-kills shard roots, so a wedged call cannot hang exit.
//
// Shard launch note: Chromium sandbox flags (--no-sandbox /
// --disable-setuid-sandbox) are only added when running as root or
// when DIAS_BROWSER_NO_SANDBOX=1 — on a normal desktop account the
// Chromium sandbox stays ON.
//
// Memory watchdog: Playwright's launch does not expose the browser
// PID, and without a PID there is no honest memory accounting, so
// each bot-process root PID is discovered from the process table by
// matching the --user-data-dir=<profile> argument of the bot's own
// persistent context. The sweep measures each bot-process tree's
// RSS (one process-table read per sweep: /proc on Linux, `ps` on
// macOS, a CIM query on Windows; where measurement is unavailable
// the watchdog stays inert and status reports rss_mb: null — it
// never guesses). Caps bound the NUMBER of live bots and idleness
// reclaims idle memory, but a pathological page or slow Chromium
// growth inside a long-lived process is only bounded by actually
// measuring it: a bot process over its RSS cap
// (DIAS_BROWSER_SHARD_RSS_CAP_MB, default 600 PER HOSTED BOT — a
// "shard" serving N bots may use N times that; with one bot per
// process N is 1), a pool over its budget
// (DIAS_BROWSER_POOL_RSS_BUDGET_MB, default 25% of RAM,
// floor 800MB), or a process older than DIAS_BROWSER_SHARD_MAX_AGE_MS
// (default 2h) with no hot bots gets RECYCLED — bot state saved
// first, process tree killed, entry dropped; bots reopen lazily
// from profile + last URL, so a recycle is invisible except a page
// reload. A shard hosting a bot a human is driving (control held)
// or watching (active view) is never recycled. At most one shard is
// recycled per sweep. Status carries per-shard details (pid, rss_mb,
// age, bots), the pool RSS + budget, and the recycle counters.
//
// Snapshot refs (e1, e2, ...) are assigned per snapshot and the live
// element handles are stored page-side on window.__diasRefs, so a ref
// stays valid until the next snapshot or navigation — per bot, since
// each bot has its own page. Takeover D3 additionally binds refs to
// the bot's perception epoch server-side (see perceptionGen): a
// hold set or release invalidates all previously issued refs with
// STALE_PERCEPTION until a fresh snapshot is taken.
//
// SSRF guard (A3-N28): dias-core validates the URL handed to
// `open` (and the final URL the sidecar reports) with
// ssrf_check_url, but Chromium follows redirects internally, so a
// chain that hops through a private address and exits back to a
// public final URL was invisible to that layer. Every page of
// every context therefore carries a TWO-LAYER navigation guard:
//
// Layer 1 — the first-request gate (popups included). A
// Playwright context.route("**/*") handler is registered on every
// bot context BEFORE any page is created in it. Playwright enables
// Fetch interception on a page's own session during that page's
// internal initialization, BEFORE it resumes the new target
// (Playwright attaches every target with Target.setAutoAttach +
// waitForDebuggerOnStart and sends Runtime.runIfWaitingForDebugger
// only as part of that init), so the FIRST navigation request of
// EVERY page — the tracked page, a window.open popup, a
// target=_blank page — is paused by Playwright's session and
// decided by the route handler BEFORE Chromium connects to its
// target. This layer exists because a popup's first navigation
// otherwise races any per-page install: an independent CDP client
// CANNOT gate it — measured live, a second CDP connection's own
// Target.setAutoAttach(waitForDebuggerOnStart) hold on a popup
// target is released by Playwright's runIfWaitingForDebugger
// (the target resumes on the first release, ~450ms in, long
// before the second client can enable Fetch), so pause-on-start
// from outside Playwright does not work in this architecture.
// The route handler applies the SAME guard decision as layer 2
// (below) to navigation requests and continues everything else
// unchecked. For navigations of an existing frame it also awaits
// that page's layer-2 install before continuing, so the hops
// that follow are covered too. A popup's initial navigation is
// the special case: its Page object only surfaces in Playwright
// after that navigation commits and request.frame() throws for
// it (measured live), so no layer-2 session can exist for its
// first chain — the handler therefore walks that chain itself
// with a route.fetch probe (GET/HEAD only), deciding every hop
// URL before the hop is fetched; the popup's later navigations
// are layer-2 guarded once the page has surfaced. Routes alone would NOT be enough:
// Playwright's own docs note a route handler "will only be called
// for the first url if the response is a redirect", so routing
// can never see the redirect hops this guard exists to check.
//
// Layer 2 — the per-page CDP Fetch guard. A dedicated CDP session
// per page with the Fetch domain enabled (Fetch.requestPaused,
// requestStage "Request") pauses every navigation request the
// route layer did not decide — in practice every redirect hop
// after the first, and any navigation on a page whose guard was
// installed before the request was issued — BEFORE Chromium
// connects to its target. The two layers share ONE decision per
// first request through a per-(entry, URL) decision registry: the
// first decider to start (route handler or Fetch handler) becomes
// primary, runs the full decision, and publishes the verdict; the
// other mirrors it (bounded wait, then it decides for itself if
// the primary never publishes — the layers can never disagree
// silently, and a request is never released by both sides on
// divergent verdicts in the normal path). What is checked and
// when: only document navigations (route isNavigationRequest /
// Fetch resourceType "Document": main frame + iframes) receive
// the guard decision; every other resource type is continued
// unchecked. SCOPE DECISION: subresource loads are NOT checked —
// that remains a documented lesser residual, because the N28
// residual is about navigation redirect chains. For a guarded
// navigation, the reference origin
// is the redirect chain's root origin (all hops of one navigation
// share its CDP networkId and each hop names its predecessor via
// redirectedRequestId, so the first paused request registers the
// chain root and hops are correlated by either key — the
// Fetch-domain equivalent of walking redirectedFrom() to its
// root) or, for a chain's first request,
// the origin of the frame's current committed URL (a fresh
// subframe uses its parent frame's committed origin; a fresh
// popup uses its opener's committed origin); about:blank
// passes, a destination on the reference origin passes, and a
// non-http(s) scheme is aborted.
// Any other cross-origin destination mirrors core's blocked_nets()
// exactly (see SSRF_BLOCK_LIST below): a literal IP is checked
// directly against the BlockList; a hostname is resolved with
// dns.promises.lookup and blocked if ANY resolved address is
// blocked, and a lookup error or an empty result also blocks
// (fail closed, mirroring core). Proxy behaviour: when the context
// was created WITH a proxy, the hostname DNS check is skipped (the
// proxy resolves names — a Node-side lookup would measure the wrong
// resolver), but the literal-IP check still applies. Entry-URL
// exemption (one-shot, LOOPBACK ONLY): dias-core's browser_open
// policy allows a loopback initial target and refuses every other
// private target, so the goto sites record a LOOPBACK entry URL
// (RPC `open`, and the rehydration URL in botPageForRead when it
// is loopback) as a one-shot exemption on the bot entry
// immediately before their own goto — the first navigation
// request whose URL exactly equals it consumes the exemption and
// passes unchecked; it is exact-match, single-use, only ever set
// for a loopback URL by those goto sites, and cleared when the
// goto settles if unconsumed. A non-loopback entry URL receives
// NO exemption: its first hop is decided normally, so this layer
// independently refuses a direct RPC open to a LAN/metadata
// address even when core is bypassed. The exemption is scoped to
// the bot ENTRY, not to the tracked page: a page-initiated
// navigation to the exact exempted URL racing the same set→goto
// window could in principle consume it — the impact is negligible
// (the URL is a loopback entry URL core itself allowed, and only
// its first hop passes; every hop after it is guarded normally),
// but the scoping is stated plainly rather than claiming a page
// can never consume it. All
// hops of that navigation after the first, and every later
// navigation, are guarded normally (with the exempted URL's origin
// as their chain's reference origin). Without the exemption, the
// sidecar's own loopback test fixtures — which RPC-open 127.0.0.1
// pages directly, bypassing core by design — would be unusable. A
// blocked navigation is recorded on the bot entry and failed at
// the pause (Fetch.failRequest / route abort, BlockedByClient —
// Chromium
// never connects to the blocked target); the guarded-goto helper
// surfaces a MAIN-FRAME
// block recorded during its attempt as SSRF_BLOCKED, checked
// BEFORE open's usable-DOM fallback (a blocked hop can leave the
// previous page's DOM in place, which must never be returned as if
// the navigation succeeded). The surfacing decision reads a
// dedicated per-attempt main-frame block slot in addition to the
// capped block list, so a hostile page spamming blocked iframe
// navigations during the attempt cannot evict the main-frame
// record the decision depends on. Subframe (iframe) blocks are aborted
// and recorded but do not fail the enclosing navigation.
// Guard-session sends (Fetch.continueRequest / failRequest) run
// under a short deadline; a send that times out or fails leaves
// the request unanswered by this layer — the route layer's pause
// on the same first request, or Chromium's own error surface for
// hops, keeps the outcome fail-closed, never a silent pass.
// Installing a page's guard FAILS CLOSED when Page.enable fails:
// frame attribution (main vs subframe, reference origins, the
// error-commit settle tracker) is fed exclusively by
// Page.frameNavigated, so a guard without it would misclassify
// main-frame blocks as subframe ones — the install rejects, and
// the page is closed / the navigation aborted instead of being
// used silently half-guarded. KNOWN TIMING RESIDUALS (fail-closed
// only): (a) a blocked open's worst case — the 60s navigation
// timeout plus the ~10.1s error-commit settle tail in the guarded
// goto, plus the caller's own settle + snapshot — can cross the
// 75s CALL_TIMEOUT; the call then fails as CALL_TIMEOUT and the
// bot is recycled, never a false success. (b) The settle wait's
// quiescence exit (a main-frame commit newer than the attempt's
// start, then 500ms quiet) can in principle be satisfied by a
// PRIOR block's late error commit when this attempt's own error
// commit lags more than 500ms behind it; the next open may then
// collide with the still-in-flight error navigation and fail
// NAV_FAILED. That is a spurious failure, never a false success,
// and it self-clears on the following call.
// REMAINING RESIDUAL: Node resolves a hostname separately from
// Chromium (different cache, possibly different resolver/DoH), so
// a name that resolves public for Node's check but private for
// Chromium's actual connect (DNS rebinding TOCTOU) is NOT fully
// excluded; what IS guaranteed is that every literal-IP navigation
// target is checked exactly, hop by hop, and names are checked
// against the same system-resolver answers Node receives.
// LOOPBACK POLICY (core `ssrf_check_browser_open_url`): the
// INITIAL, bot-instructed navigation of a `browser_open` may target
// loopback (127.0.0.0/8, ::1, localhost) — the owner's own dev pages
// are a first-class use of the bot's computer. That allowance is
// implemented here as the loopback-only entry exemption (see
// ssrfIsLoopbackUrl): ONLY a loopback entry URL is exempted, for
// its first hop only; every later hop of that navigation, and
// every page-initiated navigation (redirect, popup, target=_blank,
// JS), is decided normally against its chain root / reference
// origin — so a loopback page hopping to a LAN, metadata or other
// cross-origin loopback address is refused, exactly like a public
// page hopping to loopback. Non-loopback private entry URLs get
// NO exemption at this layer either: a direct RPC open to one is
// refused here, not only in core.
// SECOND RESIDUAL (round-3 review): the popup first-chain walk
// (handleSsrfRoute) releases a chain based on responses to its
// route.fetch probes, but Chromium's real navigation afterwards
// is a separate request that nothing binds to the probed
// responses. A redirector that varies its answers between the
// probe and the browser (e.g. by hit count) can show the walk a
// fully vetted benign chain — including a loop or a terminal
// response through decided URLs — and then hand Chromium an
// unvetted hop to a blocked address. Same structural class as
// the DNS-rebinding residual above (check-then-fetch), confirmed
// live with stateful fixtures at the visited-loop and terminal
// exits. Layer-2 (CDP) chains are NOT affected: there Chromium's
// own hops are paused and decided pre-connect. Closing this
// would require deciding the popup's actual first navigation
// pre-connect, which no layer can do (the page/frame do not
// exist yet — see the gatekeeper header); accepted and recorded
// here rather than silently unlisted.
//
// Errors are JSON-RPC error objects: {code, message, data:{code}}
// where data.code is a stable machine string the Rust side maps to
// honest tool errors: CHROMIUM_NOT_FOUND, NO_PAGE, BAD_REF,
// BAD_TARGET, NAV_FAILED, INVALID_PARAMS, INTERNAL, CONTROL_HELD
// (rpc code -32001, while a human holds the bot's wheel),
// INPUT_NOT_HELD (rpc code -32001, the mirror image: human `input`
// refused while NO human holds the wheel), STALE_PERCEPTION
// (rpc code -32007: the bot's snapshot refs predate a hold cycle —
// take a fresh snapshot first),
// NO_SUCH_OPTION (type on a <select> matched no option; the message
// lists the real options), NO_LOGIN_FORM (fill_login found no
// login form on the page), and SSRF_BLOCKED (rpc code -32005 —
// that rpc code is already used for BAD_TARGET in fillFieldValue;
// the two are distinguished by data.code, the same way rpc -32001
// is shared by CHROMIUM_NOT_FOUND and CONTROL_HELD).

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import net from "node:net";
import dns from "node:dns";
import http from "node:http";
import readline from "node:readline";
import { createHash } from "node:crypto";
import { execFile } from "node:child_process";
import { chromium } from "playwright-core";
import { HeavySemaphore, isHeavyMethod, shardAllowanceMb } from "./heavy-ops.mjs";

const MAX_TEXT_CHARS = 8000;
const MAX_ELEMENTS = 200;
const MAX_BATCH_FIELDS = 12;
const MAX_SNAPSHOT_OPTIONS = 20;
const NAV_TIMEOUT_MS = envInt("DIAS_BROWSER_NAV_TIMEOUT_MS", 60_000);
const SAVE_DEBOUNCE_MS = 2_000;
const MAX_BOT_ID_CHARS = 128;
const MAX_TRACKED_URLS = 512;
// Per-call deadline: dias-core's RPC timeout is 90s; the longest
// legitimate call is open() (NAV_TIMEOUT_MS 60s + settle + snapshot);
// 75s clears that with headroom and fails a wedged call before core
// gives up.
const CALL_TIMEOUT_MS = envInt("DIAS_BROWSER_CALL_TIMEOUT_MS", 75_000);
const OP_TIMEOUT_MS = envInt("DIAS_BROWSER_OP_TIMEOUT_MS", 15_000);
// Q4 action watchdogs: per-action deadlines INSIDE the 75s outer
// CALL_TIMEOUT. The outer deadline is a blunt instrument — a hung
// click used to burn the whole 75s before the model heard anything.
// Each watchdog below bounds one phase, so a stuck action fails fast
// with ACTION_TIMEOUT (carrying the standard next-step guidance)
// while the outer deadline still bounds the whole RPC (settle +
// snapshot included).
//
// Numbers are derived from the timeouts already in this file, not
// copied from any other product's changelog:
//   * ACTION_TIMEOUT_MS 30s — click/type dispatch: Playwright click
//     or fill is 10s + resolveRef 10s + dialog wait; 30s clears a
//     healthy dispatch with headroom. It deliberately covers the
//     DISPATCH phase only, not settle+snapshot: a click whose
//     snapshot walks many slow frames must not be cut for the
//     snapshot's sake (see SNAPSHOT_TIMEOUT_MS).
//   * SNAPSHOT_TIMEOUT_MS 30s — the whole takeSnapshot (all frames),
//     replacing the old per-frame-only 15s bound (15s x 20 frames
//     could still reach the 75s outer deadline).
//   * SCREENSHOT_TIMEOUT_MS 30s — a pure-perception capture has no
//     reason to wait out the 75s outer deadline.
//   * KEY_PRESS_TIMEOUT_MS 5s — keyboard.press had NO timeout at all;
//     a keystroke either lands at once or the renderer is wedged.
//   * DIALOG_OP_TIMEOUT_MS / TAB_CLOSE_TIMEOUT_MS 10s — CDP sends and
//     a page close are control operations, normally sub-second.
//   * RESOLVE_TIMEOUT_MS 10s — the element-lookup evaluates
//     (resolveRef) had no deadline of their own.
//   * LAUNCH_TIMEOUT_MS 60s — chromium.launchPersistentContext cannot
//     be cancelled, but the RPC must still answer before the 75s
//     outer deadline; 60s leaves room for the error to travel. A
//     healthy launch is seconds.
//   * BATCH_TYPE_DEADLINE_MS 60s — total budget for a batch `type`
//     (<=12 fields); on expiry the fields already filled are
//     returned as a partial result instead of being lost to the 75s
//     outer deadline.
//   * SCROLL_TIMEOUT_MS 10s — one scroll step (metrics read or the
//     scroll itself): scrolling is a viewport move, normally
//     sub-second; like resolveRef it is a cheap phase that must not
//     wait out the outer deadline on a wedged renderer.
const ACTION_TIMEOUT_MS = envInt("DIAS_BROWSER_ACTION_TIMEOUT_MS", 30_000);
const SNAPSHOT_TIMEOUT_MS = envInt("DIAS_BROWSER_SNAPSHOT_TIMEOUT_MS", 30_000);
const SCREENSHOT_TIMEOUT_MS = envInt("DIAS_BROWSER_SCREENSHOT_TIMEOUT_MS", 30_000);
const KEY_PRESS_TIMEOUT_MS = envInt("DIAS_BROWSER_KEY_PRESS_TIMEOUT_MS", 5_000);
const DIALOG_OP_TIMEOUT_MS = envInt("DIAS_BROWSER_DIALOG_TIMEOUT_MS", 10_000);
const TAB_CLOSE_TIMEOUT_MS = envInt("DIAS_BROWSER_TAB_CLOSE_TIMEOUT_MS", 10_000);
const RESOLVE_TIMEOUT_MS = envInt("DIAS_BROWSER_RESOLVE_TIMEOUT_MS", 10_000);
// Phase-2 (§4.5): sub-deadlines for the small in-page reads and CDP
// sends that previously had NO bound of their own and could hold a
// call until the 75s outer deadline on a wedged renderer. Each is
// far below the deadline of the phase that contains it (settle cap
// 4s, action 30s, call 75s), so healthy behaviour is unchanged.
const EVAL_TIMEOUT_MS = envInt("DIAS_BROWSER_EVAL_TIMEOUT_MS", 5_000);
const SETTLE_EVAL_TIMEOUT_MS = envInt("DIAS_BROWSER_SETTLE_EVAL_TIMEOUT_MS", 2_000);
const CDP_SEND_TIMEOUT_MS = envInt("DIAS_BROWSER_CDP_SEND_TIMEOUT_MS", 5_000);
// Total budget for ONE classify_refs call: the per-ref reads share
// this envelope instead of each getting a fresh unbounded wait.
const CLASSIFY_REFS_TIMEOUT_MS = envInt("DIAS_BROWSER_CLASSIFY_REFS_TIMEOUT_MS", 30_000);
const LAUNCH_TIMEOUT_MS = envInt("DIAS_BROWSER_LAUNCH_TIMEOUT_MS", 60_000);
const BATCH_TYPE_DEADLINE_MS = envInt("DIAS_BROWSER_BATCH_TYPE_TIMEOUT_MS", 60_000);
const SCROLL_TIMEOUT_MS = envInt("DIAS_BROWSER_SCROLL_TIMEOUT_MS", 10_000);
// Q4 (A-GAP-2): how long a queued RPC may WAIT before it starts.
// Core's RPC timeout is 90s from send; a call that has already
// waited 60s has at most ~30s of run budget left — one action
// watchdog at most — so starting it would usually end in a Rust
// timeout anyway, with the side effect landing AFTER the model was
// told it timed out. Such a call is dropped at dequeue time with
// QUEUE_TIMEOUT (distinct from CALL_TIMEOUT: "never ran" vs "ran
// but wedged") and never executes its handler.
const QUEUE_WAIT_TIMEOUT_MS = envInt("DIAS_BROWSER_QUEUE_WAIT_TIMEOUT_MS", 60_000);
// Q4 (B-G8): the action-layer repeat ladder. The loop guard
// (harness/loop_guard.rs) watches the model's whole turn in shadow
// and is NOT touched here; this is the watchdog at the ACTION
// layer — the sidecar itself refuses the 3rd consecutive identical
// action that changed nothing or failed the same way. The number is
// a named watchdog constant, not model-settable.
const REPEAT_REFUSE_AFTER = 2;
// Deadline for the Page.startScreencast CDP send inside
// attachScreencast (N2): same 3s scale as the SSRF guard's bounded
// sends (SSRF_SEND_DEADLINE_MS). A send Chromium never answers
// must fail the attach — and release the shared attach promise —
// instead of holding it until some unrelated stop path clears it.
const SCREENCAST_START_DEADLINE_MS = envInt("DIAS_BROWSER_SCREENCAST_DEADLINE_MS", 3_000);
const SHUTDOWN_TIMEOUT_MS = envInt("DIAS_BROWSER_SHUTDOWN_TIMEOUT_MS", 5_000);
// Download quotas: 25MB aligns with the project's other attachment caps.
const DOWNLOAD_MAX_FILE_BYTES = envInt("DIAS_BROWSER_DOWNLOAD_MAX_FILE_MB", 25) * 2 ** 20;
const DOWNLOAD_MAX_TOTAL_BYTES = envInt("DIAS_BROWSER_DOWNLOAD_MAX_TOTAL_MB", 250) * 2 ** 20;
const DOWNLOAD_MAX_FILES = envInt("DIAS_BROWSER_DOWNLOAD_MAX_FILES", 50);
const DOWNLOAD_SAVE_TIMEOUT_MS = envInt("DIAS_BROWSER_DOWNLOAD_SAVE_TIMEOUT_MS", 120_000);

function envInt(name, fallback) {
  const n = Number.parseInt(process.env[name] ?? "", 10);
  return Number.isFinite(n) && n > 0 ? n : fallback;
}

// ---------------------------------------------------------------------------
// Opt-in stage timing (DIAS_BROWSER_TIMING=1): one stderr line per
// measured stage of the open/view chain (`[timing] <stage> <ms>ms
// <detail>`), plus one line per RPC with its queue wait and run
// time. Default OFF and stderr-only — stdout is the RPC channel and
// timings must never land on it. Used to attribute cold-start
// latency to a stage before optimizing it (WS-A, 2026-10-30).
// ---------------------------------------------------------------------------
const TIMING = process.env.DIAS_BROWSER_TIMING === "1";
function tlog(stage, startedAt, detail = "") {
  if (!TIMING) return;
  const ms = performance.now() - startedAt;
  console.error(`[timing] ${stage} ${ms.toFixed(1)}ms${detail ? ` ${detail}` : ""}`);
}

// Pool caps: how many bots may be hot (page open) / warm (context
// alive) at once. Derived from total RAM unless the operator (or the
// Rust manager passing its env through) overrides them.
function deriveCaps() {
  const gb = os.totalmem() / 2 ** 30;
  let hot = 8;
  let warm = 24;
  if (gb <= 9) {
    hot = 2;
    warm = 6;
  } else if (gb <= 17) {
    hot = 4;
    warm = 12;
  }
  hot = envInt("DIAS_BROWSER_HOT_CAP", hot);
  warm = envInt("DIAS_BROWSER_WARM_CAP", warm);
  if (warm < hot) warm = hot;
  return { hot, warm };
}
const CAPS = deriveCaps();
const HOT_IDLE_MS = envInt("DIAS_BROWSER_HOT_IDLE_MS", 2 * 60_000);
const WARM_IDLE_MS = envInt("DIAS_BROWSER_WARM_IDLE_MS", 5 * 60_000);
const SWEEP_MS = envInt("DIAS_BROWSER_SWEEP_MS", 20_000);

// Watchdog knobs. The recycle decisions themselves are pure
// functions (planRecycle below) over per-sweep measurements.
const SHARD_RSS_CAP_MB = envInt("DIAS_BROWSER_SHARD_RSS_CAP_MB", 600);
// Part B: global cap on concurrent heavy operations (snapshot /
// screenshot — whole-page reads and image captures) across ALL
// bots. TEMPORARY value (4): to be chốt (finalised) by the
// multi-bot meeting drill, not by argument.
const HEAVY_OPS_CAP = envInt("DIAS_BROWSER_HEAVY_OPS", 4);
const heavySemaphore = new HeavySemaphore(HEAVY_OPS_CAP);
// Per-bot RSS cap overrides for meeting shards, set via the
// internal `shard_cap` RPC (bot_id -> cap MB). Absent = default.
const shardCapOverrides = new Map();
const POOL_RSS_BUDGET_MB = envInt(
  "DIAS_BROWSER_POOL_RSS_BUDGET_MB",
  Math.max(800, Math.floor((os.totalmem() / 2 ** 20) * 0.25))
);
const SHARD_MAX_AGE_MS = envInt("DIAS_BROWSER_SHARD_MAX_AGE_MS", 2 * 60 * 60_000);
// Per-bot cap on simultaneously open pages (working page + adopted
// popups on the return stack). Until now the stack was uncapped: a
// site spawning popups (or a bot led through a popup chain) could
// accumulate live renderers that nothing reclaimed until the whole
// context went cold or hit the RSS watchdog. 8 is generous headroom
// over the deepest legitimate flow seen (working page + OAuth/SSO
// popup + one nested hop); the operator can retune it per host.
const MAX_PAGES_PER_BOT = envInt("DIAS_BROWSER_MAX_PAGES", 8);

const sleepMs = (ms) => new Promise((r) => setTimeout(r, ms));

function withDeadline(promise, ms, label, dataCode) {
  // Ensure the losing promise's later rejection can't crash the process.
  Promise.resolve(promise).catch(() => {});
  let timer = null;
  const timeout = new Promise((_, reject) => {
    timer = setTimeout(() => {
      // Q4: the message LEADS with its code word — core drops the
      // JSON-RPC dataCode on the way to the model, so the code must
      // be readable from the text itself (the file's own convention
      // for actionError). An ACTION_TIMEOUT also carries the standard
      // next-step guidance, so the model can "try something else"
      // instead of retrying blind.
      const guidance =
        dataCode === "ACTION_TIMEOUT"
          ? " — the page may still be loading; use browser_wait or take a fresh snapshot, then retry"
          : "";
      const rpcCode = dataCode === "ACTION_TIMEOUT" ? -32021 : -32000;
      reject(new RpcError(rpcCode, dataCode, `${dataCode}: ${label} did not complete within ${ms}ms${guidance}`));
    }, ms);
    if (timer.unref) timer.unref();
  });
  return Promise.race([promise, timeout]).finally(() => clearTimeout(timer));
}

class RpcError extends Error {
  constructor(rpcCode, dataCode, message) {
    super(message);
    this.rpcCode = rpcCode;
    this.dataCode = dataCode;
  }
}
const invalidParams = (m) => new RpcError(-32602, "INVALID_PARAMS", m);
const internal = (m) => new RpcError(-32000, "INTERNAL", m);

// ---------------------------------------------------------------------------
// W4 failure taxonomy. Raw Playwright errors ("elementHandle.click:
// … 30-line call log") teach the model nothing and invite blind
// retries. Classify the common action failures into coded,
// one-line, next-step-carrying errors. RpcErrors (already coded:
// ELEMENT_GONE, NO_SUCH_OPTION, the Phase-5 refusals…) pass
// through untouched. Core drops the JSON-RPC dataCode on the way
// to the model, so every message LEADS with its code word.
// ---------------------------------------------------------------------------
function actionError(action, e) {
  if (e instanceof RpcError) return e;
  const raw = String((e && e.message) || e);
  const msg = raw.split("\n")[0].slice(0, 200);
  if (/not attached to the DOM/i.test(raw)) {
    return new RpcError(-32010, "ELEMENT_GONE",
      `ELEMENT_GONE: the element was removed from the page while the ${action} was being dispatched — take a fresh browser_snapshot and pick the element again`);
  }
  const cover = /<?([a-z][a-z0-9-]*)[^>\n]*>? intercepts pointer events/i.exec(raw);
  if (cover) {
    return new RpcError(-32018, "CLICK_COVERED",
      `CLICK_COVERED: a <${cover[1]}> element covers the target and intercepts the click — deal with what covers it first (a modal, cookie banner or overlay: accept/close it, or click the covering element instead)`);
  }
  if (/element is not visible/i.test(raw)) {
    return new RpcError(-32019, "NOT_VISIBLE",
      `NOT_VISIBLE: the element exists but is not visible (hidden, collapsed or zero-size) — open the section, tab or menu that reveals it, or pick its visible counterpart from a fresh snapshot`);
  }
  if (/element is not enabled/i.test(raw)) {
    return new RpcError(-32020, "NOT_ENABLED",
      `NOT_ENABLED: the element is disabled — the form is probably incomplete (required fields empty or invalid); fill those first`);
  }
  if ((e && e.name === "TimeoutError") || /Timeout .* exceeded/i.test(raw)) {
    return new RpcError(-32021, "ACTION_TIMEOUT",
      `ACTION_TIMEOUT: the ${action} timed out waiting for the page (${msg}) — the page may still be loading; use browser_wait or take a fresh snapshot, then retry`);
  }
  return internal(`${action} failed: ${msg}`);
}

// ---------------------------------------------------------------------------
// Egress proxy relay (pattern from channels/facebook-personal/login-browser.js)
//
// Some egress proxies demand PREEMPTIVE Basic auth on CONNECT (the curl
// style). Chromium only answers 407 challenges, so its tunnels die with
// ERR_TUNNEL_CONNECTION_FAILED. This relay accepts plain CONNECTs from
// the local Chromium and re-issues them upstream with the
// Proxy-Authorization header attached from the start. One relay serves
// every shard (the egress proxy env applies process-wide).
// ---------------------------------------------------------------------------
async function startAuthRelay(proxyUrl) {
  const u = new URL(proxyUrl);
  const upstreamHost = await dns.promises
    .lookup(u.hostname, { family: 4 })
    .then((r) => r.address, () => u.hostname);
  const upstreamPort = Number(u.port || 3128);
  const auth =
    "Basic " +
    Buffer.from(
      `${decodeURIComponent(u.username || "")}:${decodeURIComponent(u.password || "")}`
    ).toString("base64");
  const server = http.createServer((req, res) => {
    res.writeHead(501);
    res.end();
  });
  server.on("connect", (req, clientSocket, head) => {
    const target = req.url;
    const upstream = net.connect(upstreamPort, upstreamHost, () => {
      upstream.write(
        `CONNECT ${target} HTTP/1.1\r\nHost: ${target}\r\n` +
          `Proxy-Authorization: ${auth}\r\nProxy-Connection: keep-alive\r\n\r\n`
      );
      if (head && head.length) upstream.write(head);
    });
    let buf = Buffer.alloc(0);
    const onData = (chunk) => {
      buf = Buffer.concat([buf, chunk]);
      const idx = buf.indexOf("\r\n\r\n");
      if (idx === -1) return;
      upstream.off("data", onData);
      const statusLine = buf.slice(0, buf.indexOf("\r\n")).toString("latin1");
      const rest = buf.slice(idx + 4);
      if (/ 200 /.test(statusLine)) {
        clientSocket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
        if (rest.length) clientSocket.write(rest);
        upstream.pipe(clientSocket);
        clientSocket.pipe(upstream);
      } else {
        clientSocket.write("HTTP/1.1 502 Bad Gateway\r\n\r\n");
        clientSocket.destroy();
        upstream.destroy();
      }
    };
    upstream.on("data", onData);
    upstream.on("error", () => clientSocket.destroy());
    clientSocket.on("error", () => upstream.destroy());
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return { port: server.address().port, close: () => server.close() };
}

// ---------------------------------------------------------------------------
// Env proxy: when http_proxy/https_proxy is set, Chromium must go
// through it. With credentials in the URL the auth relay above is
// required; without credentials Chromium talks to the proxy directly.
// Resolved once and shared by every shard.
// ---------------------------------------------------------------------------
let proxyOptPromise = null;
let sharedRelay = null;
// Loopback destinations must NEVER go through the egress proxy: the
// proxy cannot reach the user's own loopback services and answers
// with an empty response (net::ERR_EMPTY_RESPONSE), which silently
// breaks the bot-instructed loopback navigation dias-core allows.
// Bypassing the proxy for loopback literals does not widen the SSRF
// surface — the CDP guard still classifies every request; LAN,
// link-local and metadata addresses are NOT bypassed. NEVER add
// "<-loopback>" here: in Chromium's bypass grammar that token REMOVES
// the loopback bypass and forces loopback through the proxy (the
// exact failure this list exists to prevent).
function loopbackProxyBypass() {
  const parts = ["127.0.0.1", "localhost", "::1"];
  const noProxy = process.env.NO_PROXY || process.env.no_proxy || "";
  for (const p of noProxy.split(",")) {
    const t = p.trim();
    if (t && !parts.includes(t)) parts.push(t);
  }
  return parts.join(",");
}
function getProxyOption() {
  if (!proxyOptPromise) {
    proxyOptPromise = (async () => {
      // Dias core hands the sidecar a ready-to-use proxy in
      // DIAS_EGRESS_PROXY: either the upstream URL (no credentials)
      // or the core's own credential-free local CONNECT relay
      // (when the upstream needs preemptive auth). It always wins
      // over the raw env vars — it is the same egress, resolved by
      // the core from env AND from Dias's own settings file, which
      // a GUI-launched app has no shell env to inherit from.
      const diasEgress = (process.env.DIAS_EGRESS_PROXY || "").trim();
      if (diasEgress) {
        try {
          const u = new URL(diasEgress);
          return { server: `${u.protocol}//${u.host}`, bypass: loopbackProxyBypass() };
        } catch {
          // fall through to the env path below
        }
      }
      const raw =
        process.env.https_proxy ||
        process.env.HTTPS_PROXY ||
        process.env.http_proxy ||
        process.env.HTTP_PROXY ||
        "";
      if (!raw) return null;
      let u;
      try {
        u = new URL(raw);
      } catch {
        return null;
      }
      if (u.username || u.password) {
        const relay = await startAuthRelay(raw);
        sharedRelay = relay;
        return { server: `http://127.0.0.1:${relay.port}`, bypass: loopbackProxyBypass() };
      }
      return { server: `${u.protocol}//${u.host}`, bypass: loopbackProxyBypass() };
    })();
  }
  return proxyOptPromise;
}

// ---------------------------------------------------------------------------
// Chromium executable resolution:
//   1. $DIAS_CHROMIUM_PATH
//   2. Playwright browser cache (~/.cache/ms-playwright on Linux,
//      ~/Library/Caches/ms-playwright on macOS,
//      %LOCALAPPDATA%\ms-playwright on Windows) — headless-shell builds
//      FIRST (no live view exists yet, and the shell is ~30-40%
//      lighter than full Chromium), then full chromium-* builds
//   3. Common system Chrome/Chromium installs
// Returns null when nothing exists (the caller then lets playwright
// try its own default resolution before reporting CHROMIUM_NOT_FOUND).
// ---------------------------------------------------------------------------
function playwrightCacheDir() {
  if (process.platform === "win32") {
    const local = process.env.LOCALAPPDATA || path.join(os.homedir(), "AppData", "Local");
    return path.join(local, "ms-playwright");
  }
  if (process.platform === "darwin") {
    return path.join(os.homedir(), "Library", "Caches", "ms-playwright");
  }
  return path.join(os.homedir(), ".cache", "ms-playwright");
}

function shellRelativeBinaries() {
  // Inside a chromium_headless_shell-<rev> build dir.
  if (process.platform === "win32") {
    return [
      path.join("chrome-headless-shell-win64", "chrome-headless-shell.exe"),
      path.join("chrome-win", "headless_shell.exe"),
    ];
  }
  if (process.platform === "darwin") {
    return [
      path.join("chrome-headless-shell-mac", "chrome-headless-shell"),
      path.join("chrome-mac", "headless_shell"),
    ];
  }
  return [
    path.join("chrome-headless-shell-linux64", "chrome-headless-shell"),
    path.join("chrome-linux", "headless_shell"),
    path.join("chrome-linux64", "headless_shell"),
  ];
}

function fullRelativeBinaries() {
  // Inside a chromium-<rev> build dir.
  if (process.platform === "win32") {
    return [
      path.join("chrome-win64", "chrome.exe"),
      path.join("chrome-win", "chrome.exe"),
    ];
  }
  if (process.platform === "darwin") {
    return [
      path.join("chrome-mac", "Chromium.app", "Contents", "MacOS", "Chromium"),
    ];
  }
  return [
    path.join("chrome-linux64", "chrome"),
    path.join("chrome-linux", "chrome"),
  ];
}

function systemChromeCandidates() {
  if (process.platform === "win32") {
    const pf = process.env.ProgramFiles || "C:\\Program Files";
    const pf86 = process.env["ProgramFiles(x86)"] || "C:\\Program Files (x86)";
    const local = process.env.LOCALAPPDATA || "";
    return [
      path.join(pf, "Google", "Chrome", "Application", "chrome.exe"),
      path.join(pf86, "Google", "Chrome", "Application", "chrome.exe"),
      path.join(local, "Google", "Chrome", "Application", "chrome.exe"),
      path.join(pf, "Microsoft", "Edge", "Application", "msedge.exe"),
      path.join(pf86, "Microsoft", "Edge", "Application", "msedge.exe"),
      path.join(pf, "Chromium", "Application", "chrome.exe"),
    ];
  }
  if (process.platform === "darwin") {
    return [
      "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
      "/Applications/Chromium.app/Contents/MacOS/Chromium",
      path.join(os.homedir(), "Applications", "Google Chrome.app", "Contents", "MacOS", "Google Chrome"),
    ];
  }
  return [
    "/usr/bin/google-chrome",
    "/usr/bin/google-chrome-stable",
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
    "/snap/bin/chromium",
  ];
}

function findChromium() {
  const envPath = process.env.DIAS_CHROMIUM_PATH;
  if (envPath && fs.existsSync(envPath)) return envPath;
  const cache = playwrightCacheDir();
  let entries = [];
  try {
    entries = fs.readdirSync(cache);
  } catch {
    // No cache dir — fall through to system installs.
  }
  const rev = (s) => Number(s.split("-").pop()) || 0;
  const shells = entries
    .filter((d) => /^chromium_headless_shell-\d+$/.test(d))
    .sort((a, b) => rev(b) - rev(a));
  for (const build of shells) {
    for (const rel of shellRelativeBinaries()) {
      const candidate = path.join(cache, build, rel);
      if (fs.existsSync(candidate)) return candidate;
    }
  }
  const fulls = entries
    .filter((d) => /^chromium-\d+$/.test(d))
    .sort((a, b) => rev(b) - rev(a));
  for (const build of fulls) {
    for (const rel of fullRelativeBinaries()) {
      const candidate = path.join(cache, build, rel);
      if (fs.existsSync(candidate)) return candidate;
    }
  }
  for (const candidate of systemChromeCandidates()) {
    if (fs.existsSync(candidate)) return candidate;
  }
  return null;
}

// ---------------------------------------------------------------------------
// Per-bot profiles on disk. DIAS_HOME resolution matches the Rust
// side's dias_home_dir(): $DIAS_HOME, else ~/.dias.
// ---------------------------------------------------------------------------
function diasHome() {
  const h = (process.env.DIAS_HOME || "").trim();
  return h || path.join(os.homedir(), ".dias");
}

// Bot ids are model-supplied free text; they must never become a path
// traversal. Ids that are already filename-safe keep their name (so a
// human can find a bot's profile); anything else is sanitized and
// suffixed with a short hash so two different ids never share a dir.
function sanitizeBotIdParts(botId) {
  const cleaned = botId.replace(/[^A-Za-z0-9._-]+/g, "_").replace(/^\.+/, "");
  if (cleaned && cleaned === botId) return { name: cleaned, verbatim: true };
  const hash = createHash("sha1").update(botId).digest("hex").slice(0, 8);
  return { name: cleaned ? `${cleaned}-${hash}` : `bot-${hash}`, verbatim: false };
}

function botDir(botId) {
  const { name, verbatim } = sanitizeBotIdParts(botId);
  // Verbatim ids keep bots/<id>/. Sanitised ids live under .sanitized/ —
  // a leading-dot directory a verbatim id can never produce (leading
  // dots are stripped during sanitisation, and a verbatim id must equal
  // its cleaned form) — so a crafted id like "a/b" can never collide
  // with the literal safe id "a_b-<hash of a/b>" and inherit its profile.
  // Pre-fix sanitised profiles under bots/<cleaned>-<hash>/ are orphaned
  // by this move (affected bots log in once more); real Dias bot ids are
  // filename-safe and unaffected.
  return verbatim
    ? path.join(diasHome(), "bots", name)
    : path.join(diasHome(), "bots", ".sanitized", name);
}

function profileDir(botId) {
  return path.join(botDir(botId), "browser");
}
function stateFile(botId) {
  return path.join(profileDir(botId), "storage-state.json");
}
// The bot's REAL Chromium user-data-dir (persistent context profile).
// This directory is the bot's browser state; it is only ever removed
// by `purge`, never by cooling, eviction, recycling or shutdown.
function persistentProfileDir(botId) {
  return path.join(profileDir(botId), "profile");
}

// The bot's last known URL as persisted in profile.json by
// saveBotState — the only last-URL record that survives a sidecar
// restart (the `lastUrls` map is process memory). Null when the bot
// never saved one (or the file is unreadable / malformed).
function persistedLastUrl(botId) {
  try {
    const meta = JSON.parse(
      fs.readFileSync(path.join(profileDir(botId), "profile.json"), "utf8")
    );
    const url = meta && meta.last_url;
    return typeof url === "string" && /^https?:\/\//i.test(url) ? url : null;
  } catch {
    return null;
  }
}

// ---------------------------------------------------------------------------
// Pool state. `bots` tracks LIVE bots only (hot/warm); a cold bot has
// no entry — its profile persists on disk. `lastUrls` survives cooling
// for the life of the process so a rehydrated bot reopens where it was.
// ---------------------------------------------------------------------------
const shards = []; // { botId, browser, context, botIds: Set<botId>, pid, userDataDir, startedAt, rssMb }
// One shard per live bot: the bot's own Chromium process, reported
// under the historical "shard" name in status (see the header).
// Every discovered Chromium root PID, from discovery until the
// bot's teardown completes. The hard-kill sweeps (shutdown, the
// process "exit" hook) consult THIS set, not `shards`: a shard
// leaves `shards` the moment its teardown starts, which is exactly
// when its process most needs killing if the graceful close failed.
const liveBrowserPids = new Set();
const recycleStats = { total: 0, last_at_ms: null, last_reason: null };
// Q4 (C-G5): the last wedged-bot teardown (CALL_TIMEOUT path).
// A timeout and its recycle are two separate traces; the shared
// correlation id is what joins them. Shard recycles (recycleStats
// above, the RSS/age watchdog) are a different event and keep
// their own record — this one is set when the CALL_TIMEOUT
// teardown is enqueued, and status reports it in `recycles`.
const lastWedgedTeardown = { correlation_id: null, bot_id: null, at_ms: null };
let lastPoolRssMb = null; // pool tree RSS at the last measured sweep
const bots = new Map(); // botId -> { shard, context, page|null, usedAt, cdp, cdpPage, viewing }
const lastUrls = new Map(); // botId -> last known http(s) URL
const saveTimers = new Map(); // botId -> debounce Timeout

function noteLastUrl(botId, url) {
  lastUrls.set(botId, url);
  if (lastUrls.size <= MAX_TRACKED_URLS) return;
  for (const id of lastUrls.keys()) {
    if (lastUrls.size <= MAX_TRACKED_URLS) break;
    if (!bots.has(id)) lastUrls.delete(id);
  }
}

// v2 state that must survive a bot cooling (its live entry is deleted
// on cold), so it lives in its own maps, keyed by bot id:
//   controlHeld  — the action barrier: a human is driving this bot.
//   helpRequests — the bot asked for help ({reason, since_ms}).
// Download outcomes are pool-wide observability, newest last, capped.
const controlHeld = new Map(); // botId -> true
const helpRequests = new Map(); // botId -> { reason, since_ms }
// Wave 6 hand-back resolutions: how the most recent help request
// for a bot ended when the human handed control back WITH an
// explicit outcome ("done" | "skipped"). Written ONLY by a
// control_set release that carries help_outcome while a help
// request is pending; an unmarked release records nothing (the
// pre-Wave-6 behavior). Surfaced per-bot in status as
// `last_help_resolution` (and pool-wide, like help_requests, so a
// cold bot's resolution is not lost with its live entry).
const lastHelpResolutions = new Map(); // botId -> { outcome, reason, at_ms }
// Takeover D3 — perception generation (hand-back freshness).
// Snapshot refs are plain per-snapshot indices ("e1", "e2", …)
// into the page-side window.__diasRefs table, which every new
// snapshot overwrites wholesale: the SAME ref string is re-issued
// by the next snapshot, so a ref carries nothing a handler could
// bind a generation to. The closest equivalent invalidation for
// this mechanism is a server-side per-bot perception epoch:
//   perceptionGen        — the bot's current epoch; bumped on
//                          every hold SET and every hold RELEASE
//                          (control_set transitions only).
//   perceptionIssuedGen  — the epoch at which the bot's current
//                          refs were issued (stamped by every
//                          takeSnapshot: open/snapshot/click/type
//                          all return one).
// click/type/fill_login refuse with STALE_PERCEPTION whenever the
// issued epoch differs from the current one (or no snapshot was
// ever issued in it). Invariant: after a hold→release cycle, NO
// action driven by pre-hold perception can succeed until the bot
// takes a fresh snapshot; refs from that snapshot then work. The
// epoch is internal bookkeeping only — it is never written into
// status, snapshots or any other bot-visible payload (D4).
const perceptionGen = new Map(); // botId -> integer (absent = 0)
const perceptionIssuedGen = new Map(); // botId -> integer
function currentPerceptionGen(botId) {
  return perceptionGen.get(botId) || 0;
}
function bumpPerceptionGen(botId) {
  perceptionGen.set(botId, currentPerceptionGen(botId) + 1);
}
function assertFreshPerception(botId) {
  if (perceptionIssuedGen.get(botId) !== currentPerceptionGen(botId)) {
    throw new RpcError(
      -32007,
      "STALE_PERCEPTION",
      "STALE_PERCEPTION: control of this browser changed hands since your " +
        "last snapshot, so refs from it are no longer valid — take a fresh " +
        "browser_snapshot first, then act on its refs"
    );
  }
}

// Browser proficiency (W1) — ref identity + snapshot baselines.
//
// refRegistry: botId -> Map(ref -> { frame, fingerprint }). Every
// snapshot records, per ref, WHERE the element lives (its Playwright
// Frame — main frame or an iframe) and WHAT it is: a fingerprint of
// {tag, type, role, label, name, href} captured at snapshot time.
// window.__diasRefs (per frame) remains the fast path, but pages
// re-render constantly: frameworks rebuild nodes wholesale, and the
// stored node goes detached. When that happens resolveRef
// RE-GROUNDS: it searches the ref's own frame for a live element
// whose fingerprint matches EXACTLY (every captured field). Only a
// UNIQUE exact match is acted on — the same criterion the model
// itself used to pick the element from the snapshot — and the
// result is flagged `regrounded`. Zero matches -> ELEMENT_GONE,
// several -> ELEMENT_AMBIGUOUS; the sidecar never guesses between
// candidates (a wrong-element click is worse than an honest error).
// The registry is replaced wholesale by every snapshot, like the
// page-side table it mirrors.
const refRegistry = new Map(); // botId -> Map(ref -> { frame, fingerprint })
// snapBaseline: botId -> { url, title, keys: Map(elementKey -> count) }
// — the compact shape of the last snapshot ISSUED to the model, used
// to compute the `change` summary attached to action results (what
// did this click actually change?). Element key = tag|type|label.
const snapBaseline = new Map();

// Browser proficiency (W3) — dialogs and tabs.
//
// pendingDialogs: botId -> { dialog, info: {type, message,
// default_value}, page }. A JS dialog (alert/confirm/prompt) BLOCKS
// the page's JS until handled; Playwright's no-listener default
// silently dismisses it (confirm -> false), which made whole site
// flows uncompletable and invisible. Dias instead HOLDS the dialog,
// surfaces it in the action result, and lets the model resolve it
// with the `dialog` RPC.
const pendingDialogs = new Map();
// pageStack: botId -> Page[] — pages the bot was on before a popup
// adoption (bottom first). pendingTabNotes: botId -> { url } — a
// one-shot note the next snapshot surfaces as `new_tab`.
const pageStack = new Map();
const pendingTabNotes = new Map();
const wiredPages = new WeakSet(); // pages with dialog/download wiring

// Phase-2 event waiters (audit §4.2): the click path used to POLL
// for dialogs and popup adoptions on fixed quanta (200ms dialog
// poll, 200ms popup floor). These waiter sets let the producers
// (the dialog wiring, popup adoption) resolve the consumers
// (awaitActionOrDialog, waitForPopupAdoption) the moment the
// event lands instead. dialogWaiters / popupWaiters:
// botId -> Set<resolve>.
const dialogWaiters = new Map();
const popupWaiters = new Map();
function addWaiter(map, botId, resolve) {
  let set = map.get(botId);
  if (!set) {
    set = new Set();
    map.set(botId, set);
  }
  set.add(resolve);
}
function notifyWaiters(map, botId) {
  const set = map.get(botId);
  if (!set) return;
  map.delete(botId);
  for (const resolve of set) resolve();
}

function dialogStubSnapshot(botId, page) {
  const pend = pendingDialogs.get(botId);
  const base = snapBaseline.get(botId);
  return {
    title: base ? base.title : "",
    url: page ? safeUrl(page) || (base ? base.url : "") : base ? base.url : "",
    text: "",
    elements: [],
    element_count: 0,
    bot_id: botId,
    dialog: pend ? pend.info : null,
    dialog_pending: true,
  };
}

function elementKeyOf(item) {
  return `${item.tag}|${item.type || ""}|${item.label || ""}`;
}

// Strict identity for the nothing-changed determination: a field's
// VALUE is part of its visible state (typing changes no label, but
// the page the model sees did change).
function elementStrictKeyOf(item) {
  return (
    `${elementKeyOf(item)}|${item.value || ""}|${item.selected_label || ""}` +
    `|${item.disabled ? "d" : ""}${item.checked ? "c" : ""}`
  );
}

function keyMultiset(elements, keyFn) {
  const map = new Map();
  for (const el of elements || []) {
    const k = keyFn(el);
    map.set(k, (map.get(k) || 0) + 1);
  }
  return map;
}

function sameMultiset(a, b) {
  if (a.size !== b.size) return false;
  for (const [k, n] of a) if (b.get(k) !== n) return false;
  return true;
}

function computeChange(before, snap) {
  if (!before) return null;
  const after = keyMultiset(snap.elements, elementKeyOf);
  const appeared = [];
  const disappeared = [];
  for (const [k, n] of after) {
    const d = n - (before.keys.get(k) || 0);
    for (let i = 0; i < d && appeared.length < 8; i++) appeared.push(k.split("|")[2] || k);
  }
  for (const [k, n] of before.keys) {
    const d = n - (after.get(k) || 0);
    for (let i = 0; i < d && disappeared.length < 8; i++) disappeared.push(k.split("|")[2] || k);
  }
  const change = {};
  if (before.url !== snap.url) change.url = { from: before.url, to: snap.url };
  if (before.title !== snap.title) change.title = { from: before.title, to: snap.title };
  if (appeared.length) change.appeared = appeared;
  if (disappeared.length) change.disappeared = disappeared;
  if (before.text !== snap.text) change.text_changed = true;
  const strictSame =
    before.url === snap.url &&
    before.title === snap.title &&
    before.text === snap.text &&
    sameMultiset(before.keys, after) &&
    sameMultiset(before.strictKeys, keyMultiset(snap.elements, elementStrictKeyOf));
  if (strictSame) {
    change.nothing_changed = true;
    change.note =
      "the action produced no visible change (same page, same elements) — " +
      "if the task is not done, try a different element or approach instead of repeating this action";
  } else if (Object.keys(change).length === 0) {
    // B-G7: only strict state moved (checked / disabled / value)
    // with no label, text or URL movement — say so instead of
    // returning an empty object the model cannot read.
    change.state_changed = true;
  }
  return change;
}

// Q4 action-layer repeat tracking (B-G1/G2/G3/G4/G8).
//
// One streak per bot: { key, count, kind, detail }. `key` names the
// action by STABLE element identity — the fingerprint
// {tag,type,role,label,name,href} the refRegistry already keeps —
// never by the ref string ("e3"/"e7"), which is re-issued on every
// snapshot (B-G5). The page URL is part of the key, so the same
// button on a different page is a different action. `kind` is
// "no_change" (the action ran and changed nothing), "error" (it
// failed), or "dialog" (it opened the same dialog again); `detail`
// is the error code for kind "error", so two different failures on
// the same element do not count as one streak.
//
// Consecutiveness is judged over repeatable ACTIONS: pure reads
// (snapshot, status) neither count nor break a streak — otherwise
// interleaving a snapshot between two identical clicks would evade
// the ladder (audit scenario 4). Any other tracked action with a
// different key, or a changed outcome, resets the streak.
//
// Ladder: 1st time = the existing note; 2nd consecutive time = a
// stronger warning naming the count; 3rd consecutive time =
// refused before running (REPEATED_NO_CHANGE /
// REPEATED_SAME_ERROR) with an instruction to try a different
// element or approach. A fresh snapshot resets an ERROR streak
// only: the error may be stale perception (the element is back
// after a re-render), while a no-change streak survives snapshots
// — snapshotting does not make a no-op action productive.
const repeatTracker = new Map(); // botId -> { key, count, kind, detail }
function fingerprintKey(fp) {
  if (!fp) return null;
  return JSON.stringify([
    fp.tag || "",
    fp.type || "",
    fp.role || "",
    fp.label || "",
    fp.name || "",
    fp.href || "",
  ]);
}
function registryFingerprint(botId, ref) {
  if (typeof ref !== "string") return null;
  const entry = (refRegistry.get(botId) || new Map()).get(ref);
  return entry ? entry.fingerprint : null;
}
// Normalize a URL for repeat comparison: drop the fragment and a
// trailing slash, so "…/page", "…/page/" and "…/page#top" count as
// the same re-open. Query strings are kept — they usually mean a
// different view.
function normalizeUrlForRepeat(url) {
  if (typeof url !== "string" || !url) return "";
  try {
    const u = new URL(url);
    u.hash = "";
    return u.toString().replace(/\/$/, "");
  } catch {
    return url;
  }
}
// Stable action key: action + page URL + element fingerprint
// (falling back to the ref string when the ref is unknown) + an
// action-specific extra (typed-text hash, file name, ...). Typed
// text is hashed, never stored raw — it may be a secret.
function actionKey(botId, action, ref, url, extra) {
  const fp = registryFingerprint(botId, ref);
  const ident = fp ? fingerprintKey(fp) : `ref:${ref || "?"}`;
  return `${action}|${url || ""}|${ident}${extra ? `|${extra}` : ""}`;
}
function repeatNote(botId, key, kind, detail) {
  const st = repeatTracker.get(botId);
  if (st && st.key === key && st.kind === kind && st.detail === detail) {
    st.count += 1;
    return st.count;
  }
  repeatTracker.set(botId, { key, count: 1, kind, detail: detail ?? null });
  return 1;
}
function repeatReset(botId) {
  repeatTracker.delete(botId);
}
function repeatResetErrors(botId) {
  const st = repeatTracker.get(botId);
  if (st && st.kind === "error") repeatTracker.delete(botId);
}
function repeatCheck(botId, key) {
  const st = repeatTracker.get(botId);
  if (!st || st.key !== key || st.count < REPEAT_REFUSE_AFTER) return;
  if (st.kind === "error") {
    throw new RpcError(
      -32022,
      "REPEATED_SAME_ERROR",
      `REPEATED_SAME_ERROR: this exact action has already failed the same way (${st.detail || "same error"}) ${st.count} times in a row — stop repeating it; take a fresh browser_snapshot and try a different element or approach`
    );
  }
  throw new RpcError(
    -32022,
    "REPEATED_NO_CHANGE",
    `REPEATED_NO_CHANGE: this exact action has already produced no visible change ${st.count} times in a row — stop repeating it; pick a different element or try a different approach instead`
  );
}
// Count one deterministic failure; on the 2nd consecutive identical
// failure, strengthen the error message with the count. Passes
// non-RpcError values through untouched.
function repeatTrackError(botId, key, e) {
  if (!(e instanceof RpcError)) return e;
  const count = repeatNote(botId, key, "error", e.dataCode || "UNKNOWN");
  if (count >= 2) {
    e.message += ` (this exact action has now failed the same way ${count} times in a row — try a different element or approach instead of repeating it)`;
  }
  return e;
}
// Apply the repeat ladder to an action result's `change`: a changed
// outcome breaks the streak; a no-change outcome extends it, and
// the 2nd consecutive one carries a stronger warning in the note.
function applyChangeLadder(botId, key, change) {
  if (!change) return change;
  if (change.nothing_changed) {
    const count = repeatNote(botId, key, "no_change", null);
    if (count >= 2) {
      change.note =
        `this action has now changed nothing ${count} times in a row — ` +
        "stop repeating it; pick a different element or try a different approach instead";
    }
  } else {
    repeatReset(botId);
  }
  return change;
}
// Count one dialog opening; on the 2nd consecutive appearance of
// the same dialog, return a note for the dialog stub. Never refuses
// — the click that would open the dialog a 3rd time is judged by
// its own click streak, not by the dialog's.
function dialogRepeatNote(botId, page, info) {
  const key = `dialog|${safeUrl(page) || ""}|${info.type}|${String(info.message || "").slice(0, 120)}`;
  const count = repeatNote(botId, key, "dialog", null);
  if (count >= 2) {
    return `this ${info.type} dialog has appeared ${count} times in a row — deal with what it asks for (or dismiss it and move on) instead of triggering it again`;
  }
  return null;
}
// Phase 5 — typed-password consent records (DESIGN-SIGNAL §1b).
// `classify_refs` records each PASSWORD verdict here, per bot, keyed
// by ref: {gen, at, url} where gen is the bot's perception
// generation at probe time and url is the page URL captured at
// classify time. The `type` handler's dispatch re-check consults
// this map: a live password field may only be filled when a record
// for its ref exists, is unexpired (TTL below), was recorded at the
// CURRENT perception generation (a hold->release cycle bumps the
// generation and thereby kills every earlier record), AND was
// recorded for the page the bot is on NOW (exact URL match against
// page.url() at dispatch). The URL binding matters because refs are
// a per-snapshot namespace re-issued identically on every page: a
// record for "e2 is a password field" on page A must never validate
// a fill into a DIFFERENT field that happens to be e2 on page B
// (Phase-5 review N2). The record can only ever REFUSE — allowance
// comes exclusively from core's consent gate, which always
// classifies first in the legitimate flow, so a fresh record is
// present exactly when a consented fill arrives. Records carry no
// text and no field values, ever.
const PASSWORD_PROBE_TTL_MS = 300_000;
const passwordProbeRecords = new Map(); // botId -> Map(ref -> {gen, at, url})
function recordPasswordVerdict(botId, ref, url) {
  let perBot = passwordProbeRecords.get(botId);
  if (!perBot) {
    perBot = new Map();
    passwordProbeRecords.set(botId, perBot);
  }
  perBot.set(ref, { gen: currentPerceptionGen(botId), at: Date.now(), url });
}
function hasValidPasswordRecord(botId, ref, currentUrl) {
  const perBot = passwordProbeRecords.get(botId);
  const rec = perBot && perBot.get(ref);
  if (!rec) return false;
  if (Date.now() - rec.at > PASSWORD_PROBE_TTL_MS) return false;
  if (rec.gen !== currentPerceptionGen(botId)) return false;
  // Cross-page guard (N2): the record only speaks for the page it
  // was classified on. A missing/non-string URL on either side is a
  // mismatch — fail closed, exactly like having no record.
  if (typeof rec.url !== "string" || rec.url !== currentUrl) return false;
  return true;
}
const downloadRecords = []; // { bot_id, filename, url, state, path? }
const MAX_DOWNLOAD_RECORDS = 20;

function pageOpen(b) {
  return Boolean(b && b.page && !b.page.isClosed());
}
function tierOf(b) {
  return pageOpen(b) ? "hot" : "warm";
}
function safeUrl(page) {
  try {
    const u = page.url();
    return typeof u === "string" ? u : null;
  } catch {
    return null;
  }
}

// Browser error documents (a blocked or failed navigation commits
// chrome-error://chromewebdata/) are not pages a bot can work on:
// they carry no content and no usable refs. Adoption treats them
// as "the popup never really opened" (§4.6).
function isErrorPageUrl(url) {
  return typeof url === "string" && /^chrome-error:/i.test(url);
}

// A live entry whose browser died underneath it is dropped lazily;
// the next ensure recreates it from the on-disk state.
function liveBot(botId) {
  const b = bots.get(botId);
  if (!b) return null;
  if (!b.shard.browser.isConnected()) {
    b.shard.botIds.delete(botId);
    bots.delete(botId);
    return null;
  }
  return b;
}

// ---------------------------------------------------------------------------
// Process-table measurement (the watchdog's eyes). One read per sweep
// serves every shard: pid -> { ppid, rssKb }. Returns null when the
// platform's table cannot be read — the watchdog then stays inert
// and status reports rss_mb: null. It never guesses.
// ---------------------------------------------------------------------------
async function readProcessTable() {
  try {
    if (process.platform === "linux") {
      const table = new Map();
      for (const name of await fs.promises.readdir("/proc")) {
        if (!/^\d+$/.test(name)) continue;
        const pid = Number(name);
        try {
          const stat = await fs.promises.readFile(`/proc/${pid}/stat`, "utf8");
          // comm (field 2) may contain spaces/parens: fields after
          // the LAST ')' are state, ppid, ... in order.
          const rest = stat.slice(stat.lastIndexOf(")") + 2).split(" ");
          const ppid = Number(rest[1]);
          const status = await fs.promises.readFile(`/proc/${pid}/status`, "utf8");
          const m = /^VmRSS:\s+(\d+)\s*kB/m.exec(status);
          let cmdline = "";
          try {
            cmdline = (await fs.promises.readFile(`/proc/${pid}/cmdline`, "utf8"))
              .replace(/\0/g, " ");
          } catch {}
          table.set(pid, { ppid, rssKb: m ? Number(m[1]) : 0, cmdline });
        } catch {
          // The process exited mid-read; skip it.
        }
      }
      return table;
    }
    if (process.platform === "darwin") {
      const out = await new Promise((resolve, reject) => {
        execFile("ps", ["-axo", "pid=,ppid=,rss=,command="], { maxBuffer: 16 * 2 ** 20, timeout: 10_000 }, (e, stdout) =>
          e ? reject(e) : resolve(stdout)
        );
      });
      const table = new Map();
      for (const line of String(out).split("\n")) {
        const parts = line.trim().split(/\s+/);
        if (parts.length < 3) continue;
        const [pid, ppid, rss] = parts.slice(0, 3).map(Number);
        if (Number.isFinite(pid)) {
          table.set(pid, { ppid, rssKb: rss || 0, cmdline: parts.slice(3).join(" ") });
        }
      }
      return table;
    }
    if (process.platform === "win32") {
      const out = await new Promise((resolve, reject) => {
        execFile(
          "powershell.exe",
          [
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Get-CimInstance Win32_Process | Select-Object ProcessId,ParentProcessId,WorkingSetSize,CommandLine | ConvertTo-Json -Compress",
          ],
          { maxBuffer: 32 * 2 ** 20, timeout: 10_000 },
          (e, stdout) => (e ? reject(e) : resolve(stdout))
        );
      });
      const parsed = JSON.parse(String(out));
      const rows = Array.isArray(parsed) ? parsed : [parsed];
      const table = new Map();
      for (const r of rows) {
        const pid = Number(r && r.ProcessId);
        if (!Number.isFinite(pid)) continue;
        table.set(pid, {
          ppid: Number(r.ParentProcessId) || 0,
          rssKb: Math.round((Number(r.WorkingSetSize) || 0) / 1024),
          cmdline: typeof r.CommandLine === "string" ? r.CommandLine : "",
        });
      }
      return table;
    }
  } catch {
    return null;
  }
  return null;
}

// Descendant pids of rootPid (root included), from a table snapshot.
function subtreePids(table, rootPid) {
  const children = new Map();
  for (const [pid, info] of table) {
    const list = children.get(info.ppid);
    if (list) list.push(pid);
    else children.set(info.ppid, [pid]);
  }
  const out = [];
  const stack = [rootPid];
  while (stack.length) {
    const pid = stack.pop();
    out.push(pid);
    for (const c of children.get(pid) || []) stack.push(c);
  }
  return out;
}

// The root PID of the Chromium process tree serving one persistent
// profile: candidates are processes whose command line carries
// --user-data-dir=<dir> (the browser root AND its children can carry
// it); the root is the candidate whose parent is not itself a
// candidate (preferring a direct child of this sidecar when several
// qualify). Null when no candidate exists (process already gone, or
// the platform's table carries no command lines).
function findProfileRootPid(table, userDataDir) {
  const needle = `--user-data-dir=${userDataDir}`;
  const candidates = [];
  for (const [pid, info] of table) {
    if (info.cmdline && info.cmdline.includes(needle)) candidates.push(pid);
  }
  if (!candidates.length) return null;
  const candSet = new Set(candidates);
  const roots = candidates.filter((pid) => !candSet.has(table.get(pid).ppid));
  if (!roots.length) return candidates[0];
  const own = roots.find((pid) => table.get(pid).ppid === process.pid);
  return own !== undefined ? own : roots[0];
}

// Total RSS (MB, 1 decimal) of rootPid's process tree; null when the
// root is absent from the table (it already exited — no measurement,
// not zero).
function subtreeRssMb(table, rootPid) {
  if (!table.has(rootPid)) return null;
  let kb = 0;
  for (const pid of subtreePids(table, rootPid)) {
    const info = table.get(pid);
    if (info) kb += info.rssKb;
  }
  return Math.round((kb / 1024) * 10) / 10;
}

// The watchdog decision, pure like the eviction helpers: given
// per-shard measurements, pick AT MOST ONE shard to recycle this
// sweep (plus the reason), or null. Priority: a shard over its own
// RSS cap (fattest first) -> the pool over budget (fattest shard)
// -> an over-age shard with no hot bots (oldest). Protected shards
// (a human is driving or watching one of their bots) are invisible
// to every rule.
function planRecycle(infos, cfg) {
  const open = infos.filter((i) => !i.protected);
  // The shard cap is a PER-BOT allowance, not a flat per-process
  // one: it is multiplied by the number of bots the shard serves
  // (historically up to 6 contexts shared one process, and two
  // healthy contexts legitimately exceeded a single bot's cap —
  // two bots measured ~630 MB against the 600 MB default, and the
  // flat cap recycled the whole shard and cooled BOTH bots for
  // normal use). With persistent contexts a shard serves exactly
  // one bot, so the multiplier is 1. The pool budget below still
  // bounds the aggregate.
  const over = open.filter(
    (i) =>
      i.rssMb != null &&
      i.rssMb >
        (typeof i.allowanceMb === "number"
          ? i.allowanceMb
          : cfg.shardCapMb * Math.max(1, i.botCount ?? 1)),
  );
  if (over.length) {
    return { info: over.reduce((a, b) => (b.rssMb > a.rssMb ? b : a)), reason: "shard_rss_cap" };
  }
  const total = infos.reduce((n, i) => n + (i.rssMb || 0), 0);
  if (total > cfg.poolBudgetMb) {
    const fat = open.filter((i) => i.rssMb != null);
    if (fat.length) {
      return { info: fat.reduce((a, b) => (b.rssMb > a.rssMb ? b : a)), reason: "pool_rss_budget" };
    }
  }
  const stale = open.filter((i) => i.ageMs > cfg.maxAgeMs && i.hotCount === 0);
  if (stale.length) {
    return { info: stale.reduce((a, b) => (b.ageMs > a.ageMs ? b : a)), reason: "shard_max_age" };
  }
  return null;
}

function processAlive(pid) {
  if (!pid) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    return Boolean(e && e.code === "EPERM");
  }
}

// Kill a whole process tree (used for recycles and teardown when the
// browser does not exit on its own: browser.close() on a CDP-attached
// browser only disconnects — the spawned process keeps running).
async function killProcessTree(rootPid) {
  if (!rootPid) return;
  if (process.platform === "win32") {
    await new Promise((resolve) => {
      execFile("taskkill", ["/PID", String(rootPid), "/T", "/F"], () => resolve());
    });
    return;
  }
  const table = await readProcessTable();
  const pids = table ? subtreePids(table, rootPid) : [rootPid];
  for (const pid of pids) {
    try {
      process.kill(pid, "SIGTERM");
    } catch {}
  }
  await sleepMs(1_200);
  for (const pid of pids) {
    if (processAlive(pid)) {
      try {
        process.kill(pid, "SIGKILL");
      } catch {}
    }
  }
}

// ---------------------------------------------------------------------------
// Bot-process lifecycle. Each bot's Chromium is a Playwright
// PERSISTENT context over the bot's own on-disk profile
// (persistentProfileDir): the context owns its process, and closing
// the context closes the process. The executable resolution is the
// same findChromium() the pool has always used (playwright-core
// ships no browser of its own).
//
// Playwright's launch does not expose the browser PID, so the root
// PID is discovered from the process table (findProfileRootPid)
// shortly after launch and refreshed by the watchdog; it feeds the
// RSS measurement and the hard-kill fallbacks. A root that cannot
// be discovered leaves the watchdog inert for that bot (rss null),
// exactly like an unreadable process table did before.
// ---------------------------------------------------------------------------

// Defensive SingletonLock sweep (the OpenBot lesson): a sidecar
// that was SIGKILLed can leave Chromium's profile lock files behind
// in the user-data-dir, and a stale lock whose owner is gone can
// wedge the next launch on some Chromium builds. The lock is only
// removed when its recorded owner PID is not alive (or cannot be
// determined at all); a lock held by a LIVE process is left alone —
// the launch then fails honestly instead of two Chromiums sharing
// one profile.
function sweepStaleProfileLocks(userDataDir) {
  const lockPath = path.join(userDataDir, "SingletonLock");
  let lockPid = null;
  try {
    const st = fs.lstatSync(lockPath);
    let text = "";
    if (st.isSymbolicLink()) {
      text = fs.readlinkSync(lockPath); // "<hostname>-<pid>"
    } else if (st.isFile()) {
      text = fs.readFileSync(lockPath, "utf8");
    }
    const m = /(\d+)\s*$/.exec(text.trim());
    if (m) lockPid = Number(m[1]);
  } catch {
    return; // No lock file — nothing to sweep.
  }
  if (lockPid && processAlive(lockPid)) return;
  for (const name of ["SingletonLock", "SingletonCookie", "SingletonSocket"]) {
    try {
      fs.rmSync(path.join(userDataDir, name), { force: true });
    } catch {}
  }
}

// Background PID discovery for a freshly launched bot process:
// the process table is polled briefly until the root shows up.
// Fire-and-forget — a PID that never appears only means the
// watchdog cannot measure this bot, never a failed launch.
function discoverBotPid(shard) {
  void (async () => {
    for (let attempt = 0; attempt < 20 && !shard.pid; attempt++) {
      const table = await readProcessTable();
      if (table) {
        const pid = findProfileRootPid(table, shard.userDataDir);
        if (pid) {
          shard.pid = pid;
          liveBrowserPids.add(pid);
          return;
        }
      }
      await sleepMs(150);
    }
  })();
}

async function launchBotContext(botId) {
  const executablePath = findChromium();
  if (!executablePath) {
    throw new RpcError(
      -32001,
      "CHROMIUM_NOT_FOUND",
      "could not launch a Chromium/Chrome executable " +
        `(looked at DIAS_CHROMIUM_PATH, the Playwright cache at ${playwrightCacheDir()}, ` +
        "and system Chrome/Chromium installs)"
    );
  }
  const userDataDir = persistentProfileDir(botId);
  const profileExisted = fs.existsSync(userDataDir);
  fs.mkdirSync(userDataDir, { recursive: true });
  sweepStaleProfileLocks(userDataDir);
  // On a normal desktop account the Chromium sandbox stays ON; it is
  // dropped only where Chromium cannot run with it (root) or the
  // operator explicitly opted in.
  const runningAsRoot = typeof process.getuid === "function" && process.getuid() === 0;
  const sandboxDisabled = process.env.DIAS_BROWSER_NO_SANDBOX === "1" || runningAsRoot;
  if (sandboxDisabled) {
    console.error(
      `browser: Chromium sandbox disabled (${runningAsRoot ? "running as root — root cannot run Chromium's sandbox" : "DIAS_BROWSER_NO_SANDBOX=1 explicit opt-in"})`
    );
  }
  const proxyOpt = await getProxyOption();
  // Cert validation stays ON by default; it is relaxed only when a
  // proxy is in play (the sandbox egress proxy TLS-intercepts with a
  // private CA — the documented environment pattern) or the operator
  // explicitly opted in via DIAS_BROWSER_IGNORE_HTTPS_ERRORS=1.
  const ignoreHTTPSErrors =
    process.env.DIAS_BROWSER_IGNORE_HTTPS_ERRORS === "1" || Boolean(proxyOpt && proxyOpt.server);
  const opts = {
    executablePath,
    headless: true,
    chromiumSandbox: !sandboxDisabled,
    args: ["--disable-dev-shm-usage", "--no-first-run", "--mute-audio", "--no-zygote"],
    ignoreHTTPSErrors,
    viewport: { width: 1280, height: 900 },
    locale: "en-US",
    acceptDownloads: true,
  };
  if (proxyOpt && proxyOpt.server) {
    // The egress-proxy case: the auth relay (or the plain proxy)
    // serves the context; cert acceptance rides ignoreHTTPSErrors
    // above, as it did for pool contexts.
    opts.proxy = { server: proxyOpt.server, bypass: proxyOpt.bypass };
  }
  let context;
  const launchStartedAt = TIMING ? performance.now() : 0;
  try {
    // Q4 (A-GAP-7): launchPersistentContext had no deadline — a
    // wedged Chromium launch only died at the 75s outer deadline.
    // 60s bounds the launch itself; the launch is NOT cancelled
    // (Playwright cannot cancel it), but the RPC answers on time
    // and teardown reclaims whatever the launch left behind.
    // A launch timeout is its own code, not CHROMIUM_NOT_FOUND:
    // Chromium exists, it just did not start in time.
    context = await withDeadline(
      chromium.launchPersistentContext(userDataDir, opts),
      LAUNCH_TIMEOUT_MS,
      "Chromium launch",
      "LAUNCH_TIMEOUT"
    );
  } catch (e) {
    if (e instanceof RpcError) throw e;
    throw new RpcError(
      -32001,
      "CHROMIUM_NOT_FOUND",
      `could not launch a Chromium/Chrome executable (${executablePath}): ${String(e).slice(0, 300)}`
    );
  }
  if (TIMING) tlog("launch.persistent_context", launchStartedAt, `bot=${botId} profile_existed=${profileExisted}`);
  const shard = {
    botId,
    browser: context.browser(),
    context,
    botIds: new Set([botId]),
    pid: null,
    userDataDir,
    startedAt: Date.now(),
    rssMb: null,
  };
  shards.push(shard);
  discoverBotPid(shard);
  return { context, shard, profileExisted };
}

// Full teardown of one bot process: close the persistent context
// (which closes its Chromium), kill the process tree if it lingers,
// and drop the shard record. The user-data-dir is the bot's PROFILE
// — it is never deleted here; only `purge` removes it.
async function destroyShard(shard) {
  const i = shards.indexOf(shard);
  if (i !== -1) shards.splice(i, 1);
  if (shard.context) {
    try {
      await withDeadline(shard.context.close(), OP_TIMEOUT_MS, "context.close()", "OP_TIMEOUT");
    } catch {}
  }
  if (shard.pid && processAlive(shard.pid)) {
    await killProcessTree(shard.pid);
  }
  if (shard.pid) liveBrowserPids.delete(shard.pid);
}

async function maybeCloseShard(shard) {
  if (!shard || shard.botIds.size > 0) return;
  await destroyShard(shard);
}

function countWhere(pred) {
  let n = 0;
  for (const b of bots.values()) if (pred(b)) n++;
  return n;
}

// Eviction victim among the OTHER bots: warm bots before hot ones
// (cooling a warm bot frees a whole context, not just a page), then
// least-recently-used. The requester is excluded — it is by definition
// the most recently used.
function lruVictim(exceptBotId, { hotOnly = false } = {}) {
  let best = null;
  for (const [id, b] of bots) {
    if (id === exceptBotId) continue;
    const rank = pageOpen(b) ? 1 : 0;
    if (hotOnly && rank === 0) continue;
    if (
      !best ||
      rank < best.rank ||
      (rank === best.rank && b.usedAt < best.usedAt)
    ) {
      best = { id, rank, usedAt: b.usedAt };
    }
  }
  return best ? best.id : null;
}

// ---------------------------------------------------------------------------
// Derived snapshot: the bot's real state lives in its persistent
// profile (user-data-dir) and needs no saving at all. What
// saveBotState still writes is the DERIVED storage-state.json
// snapshot (cookies + localStorage), for the two consumers named in
// the header: session-cookie restore at launch, and dias-core's
// disk-truth awareness reader. Saves are best-effort: a failed save
// must never fail the call that triggered it.
// ---------------------------------------------------------------------------

// Read-modify-write profile.json (the bot's identity note in its
// browser dir): existing fields survive — the migration stamp and
// any future markers must not be clobbered by a routine save, and a
// routine save's fields (bot_id, last_url) must not clobber them.
function writeProfileJson(botId, patch) {
  const dir = profileDir(botId);
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  let meta = {};
  try {
    const parsed = JSON.parse(fs.readFileSync(path.join(dir, "profile.json"), "utf8"));
    if (parsed && typeof parsed === "object") meta = parsed;
  } catch {}
  Object.assign(meta, patch);
  fs.writeFileSync(path.join(dir, "profile.json"), JSON.stringify(meta), { mode: 0o600 });
  try { fs.chmodSync(path.join(dir, "profile.json"), 0o600); } catch {}
}

async function saveBotState(botId) {
  const b = bots.get(botId);
  if (!b || !b.context) return;
  try {
    const dir = profileDir(botId);
    // storage-state.json is login state (cookies + localStorage) —
    // same 0600 treatment as the rest of Dias's secrets-bearing
    // state; chmod is best-effort (no-op-ish on Windows).
    fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
    try { fs.chmodSync(dir, 0o700); } catch {}
    await withDeadline(
      b.context.storageState({ path: stateFile(botId) }),
      OP_TIMEOUT_MS,
      "storageState()",
      "OP_TIMEOUT"
    );
    try { fs.chmodSync(stateFile(botId), 0o600); } catch {}
    // Identity note so `status` can map a profile dir back to its bot
    // id even when the id had to be sanitized for the filesystem.
    // It also carries the bot's last known URL: `lastUrls` itself is
    // process memory, so persisting it here is what lets a bot
    // reopen where it left off after a sidecar restart (the seed is
    // read back in persistedLastUrl). This rides the existing save
    // flow — noteLastUrl fires from snapshots and tier-downs, which
    // are exactly the paths that schedule or perform a save.
    try {
      const patch = { bot_id: botId };
      const lastUrl = lastUrls.get(botId);
      if (lastUrl) patch.last_url = lastUrl;
      writeProfileJson(botId, patch);
    } catch {}
  } catch (e) {
    console.error(
      `browser: state save for bot "${botId}" failed: ${String(e).slice(0, 200)}`
    );
  }
}

// The parsed derived snapshot for a bot, or null when it does not
// exist / is unreadable / is malformed (callers treat that as "no
// snapshot", never as an error).
function readSnapshot(botId) {
  try {
    const parsed = JSON.parse(fs.readFileSync(stateFile(botId), "utf8"));
    return parsed && typeof parsed === "object" ? parsed : null;
  } catch {
    return null;
  }
}

// Session-cookie restore (the OpenBot lesson): Chromium drops
// cookies with no expiry when the browser process closes, even with
// a persistent profile — so a bot whose site keeps its session ONLY
// in a session cookie would be logged out at every cool. The derived
// snapshot is the countermeasure: at every launch, the snapshot's
// session cookies (expires <= 0 in storageState form) are re-added
// to the fresh context. addCookies overwrites by name/domain/path,
// so this is idempotent. PERSISTENT cookies are deliberately NOT
// re-added: the profile's own cookie store kept them, and re-adding
// a stale snapshot copy could resurrect a cookie the site expired
// on purpose (logout). Best-effort: a failed restore never fails
// the launch.
async function restoreSessionCookies(botId, entry) {
  const state = readSnapshot(botId);
  if (!state || !Array.isArray(state.cookies)) return;
  const sessionCookies = state.cookies.filter(
    (c) => c && typeof c.name === "string" && !(typeof c.expires === "number" && c.expires > 0)
  );
  if (!sessionCookies.length) return;
  try {
    await entry.context.addCookies(sessionCookies);
  } catch (e) {
    console.error(
      `browser: session-cookie restore for bot "${botId}" failed: ${String(e).slice(0, 200)}`
    );
  }
}

// Legacy migration, run once on a bot's first persistent-context
// launch when a pre-migration storage-state.json exists but no
// profile/ dir did: seed the fresh profile from the snapshot —
// EVERY cookie (the profile is empty; nothing stale can be
// resurrected) plus each origin's localStorage pairs, written by
// visiting the origin and setting them in page context. Per-origin
// best-effort: an unreachable origin loses only its own
// localStorage, never the cookies and never the migration. The
// caller stamps profile.json afterwards, so a bot never re-seeds
// over newer live state.
async function migrateLegacyState(botId, entry) {
  const state = readSnapshot(botId);
  if (!state) return;
  if (Array.isArray(state.cookies) && state.cookies.length) {
    try {
      await entry.context.addCookies(state.cookies);
    } catch (e) {
      console.error(
        `browser: legacy cookie migration for bot "${botId}" failed: ${String(e).slice(0, 200)}`
      );
    }
  }
  const origins = Array.isArray(state.origins) ? state.origins : [];
  let seedPage = null;
  for (const o of origins) {
    const pairs = (o && Array.isArray(o.localStorage) ? o.localStorage : []).filter(
      (p) => p && typeof p.name === "string"
    );
    if (!o || typeof o.origin !== "string" || !pairs.length) continue;
    try {
      // Two attempts per origin: migration runs exactly once in a
      // bot's life, and a transient failure (a guard install losing
      // a race under load, a slow origin) must not silently cost
      // the bot its saved localStorage. A failed attempt drops the
      // seed page; the retry starts from a fresh one.
      let seeded = false;
      let lastError = null;
      for (let attempt = 0; attempt < 2 && !seeded; attempt++) {
        try {
          if (!seedPage || seedPage.isClosed()) {
            seedPage = await entry.context.newPage();
          }
          // The guard install is awaited BEFORE navigating, like
          // ensureBotPage does for the tracked page: navigating
          // first would race the context listener, which closes a
          // page whose guard cannot be installed.
          await installSsrfGuard(entry, seedPage);
          // The seed navigation goes through the same SSRF-guarded
          // goto machinery as every other navigation, with the
          // origin URL as its one-shot entry exemption (the origin
          // comes from the bot's OWN saved state — and loopback
          // test fixtures would otherwise be unseedable, exactly
          // like RPC opens).
          const seedUrl = o.origin.endsWith("/") ? o.origin : `${o.origin}/`;
          // Loopback-only, like every entry exemption (see
          // ssrfIsLoopbackUrl): a saved origin on a LAN/metadata
          // address is NOT exempted and its seed navigation goes
          // through the normal guard decision.
          entry.ssrfExemption = ssrfIsLoopbackUrl(seedUrl) ? seedUrl : null;
          try {
            await seedPage.goto(seedUrl, {
              waitUntil: "domcontentloaded",
              timeout: 15_000,
            });
          } finally {
            if (entry.ssrfExemption === seedUrl) entry.ssrfExemption = null;
          }
          await seedPage.evaluate(
            (items) => {
              for (const it of items) {
                try {
                  localStorage.setItem(it.name, it.value);
                } catch {}
              }
            },
            pairs.map((p) => ({ name: p.name, value: String(p.value ?? "") }))
          );
          seeded = true;
        } catch (e) {
          lastError = e;
          if (seedPage) {
            try {
              await seedPage.close();
            } catch {}
            seedPage = null;
          }
        }
      }
      if (!seeded) throw lastError || new Error("seed failed");
    } catch (e) {
      console.error(
        `browser: legacy localStorage migration for bot "${botId}" at ${o.origin} failed: ${String(e).slice(0, 200)}`
      );
    }
  }
  if (seedPage) {
    try {
      await seedPage.close();
    } catch {}
  }
}

function scheduleSave(botId) {
  const existing = saveTimers.get(botId);
  if (existing) clearTimeout(existing);
  const timer = setTimeout(() => {
    saveTimers.delete(botId);
    enqueue(() => saveBotState(botId), "save", botId);
  }, SAVE_DEBOUNCE_MS);
  if (timer.unref) timer.unref();
  saveTimers.set(botId, timer);
}

// ---------------------------------------------------------------------------
// Live view (screencast) + human input, over a per-page CDP session.
//
// One CDP session is cached per bot entry and shared by the
// screencast and by `input`. The screencast frame listener is
// attached once, when the session is created; it emits ONLY while
// `b.viewing` is set, and acks every frame (an unacked frame stalls
// Chromium's screencast). Frames are stdio notifications — they are
// written straight to stdout from the CDP event, outside the request
// queue, so a slow request can never delay an ack.
// ---------------------------------------------------------------------------
async function stopViewQuiet(b) {
  if (!b) return;
  const wasViewing = b.viewing;
  b.viewing = false;
  if (wasViewing && b.cdp) {
    try {
      await b.cdp.send("Page.stopScreencast");
    } catch {}
  }
  if (b.cdp) {
    try {
      await b.cdp.detach();
    } catch {}
    b.cdp = null;
    b.cdpPage = null;
  }
  b.cdpPromise = null;
  b.cdpPromisePage = null;
  b.attachPromise = null;
  b.attachPromisePage = null;
}

async function cdpSessionFor(botId, b) {
  if (b.cdp && b.cdpPage === b.page && pageOpen(b)) return b.cdp;
  // Single-flight: concurrent callers (the queued handlers and the
  // view fast lane) must share ONE session creation — a
  // check-then-await race would create two sessions, cache one and
  // leak the other (its screencast listener is suppressed by the
  // `b.cdp !== session` guard, so its frames would stall unacked).
  if (b.cdpPromise && b.cdpPromisePage === b.page && pageOpen(b)) return b.cdpPromise;
  if (b.cdp) {
    // The cached session belongs to a page this entry no longer
    // shows (re-navigation replaced it): that session's screencast
    // is dead with its page, so the view is down before the detach.
    const stale = b.cdp;
    b.cdp = null;
    b.cdpPage = null;
    b.viewing = false;
    try {
      await stale.detach();
    } catch {}
  }
  const page = b.page;
  const creating = createCdpSession(botId, b, page);
  b.cdpPromise = creating;
  b.cdpPromisePage = page;
  try {
    return await creating;
  } finally {
    if (b.cdpPromise === creating) {
      b.cdpPromise = null;
      b.cdpPromisePage = null;
    }
  }
}

async function createCdpSession(botId, b, page) {
  const cdpStartedAt = TIMING ? performance.now() : 0;
  const session = await withDeadline(b.context.newCDPSession(page), OP_TIMEOUT_MS, "newCDPSession()", "OP_TIMEOUT");
  if (TIMING) tlog("view.cdp_session", cdpStartedAt, `bot=${botId}`);
  // The page moved on while this session was being created (the
  // entry navigated / the page closed): caching the session would
  // overwrite a NEWER page's session when this stale creation
  // finishes late. Detach it and fail — the caller's queued path
  // re-resolves the current page.
  if (b.page !== page || page.isClosed()) {
    try {
      await session.detach();
    } catch {}
    throw internal("page changed during CDP session attach");
  }
  session.on("Page.screencastFrame", (ev) => {
    if (!b.viewing || b.cdp !== session) return;
    if (TIMING && b.viewStartedAt) {
      tlog("view.first_frame", b.viewStartedAt, `bot=${botId}`);
      b.viewStartedAt = 0;
    }
    const meta = ev.metadata || {};
    send({
      jsonrpc: "2.0",
      method: "frame",
      params: {
        bot_id: botId,
        jpeg_base64: ev.data,
        width: Math.round(meta.deviceWidth || 0),
        height: Math.round(meta.deviceHeight || 0),
      },
    });
    session
      .send("Page.screencastFrameAck", { sessionId: ev.sessionId })
      .catch(() => {});
  });
  page.once("close", () => {
    if (b.cdpPage === page) {
      b.viewing = false;
      b.cdp = null;
      b.cdpPage = null;
    }
  });
  b.cdp = session;
  b.cdpPage = page;
  return session;
}

// The Page.startScreencast send, bounded by
// SCREENCAST_START_DEADLINE_MS via withDeadline (N2): on timeout
// the send rejects, attachScreencast's catch resets `viewing`, and
// the shared attach promise settles for every waiter instead of
// hanging until a stop/close path happens to clear it.
//
// Test-only fault injection (default OFF; read once at process
// start): DIAS_BROWSER_TEST_SCREENCAST=fail rejects every send,
// =fail-once rejects only the first send of the process, and
// =hang-once makes the first send never settle (the deadline must
// fire). It exists so tests/fastlane-attach-reject.test.mjs can
// drive the shared-rejection and deadline paths deterministically
// against a real Chromium; production runs never set it.
const TEST_SCREENCAST_MODE = process.env.DIAS_BROWSER_TEST_SCREENCAST || "";
let testScreencastSendSeen = false;
function startScreencastSend(session) {
  if (TEST_SCREENCAST_MODE === "fail" ||
      ((TEST_SCREENCAST_MODE === "fail-once" || TEST_SCREENCAST_MODE === "hang-once") &&
        !testScreencastSendSeen)) {
    testScreencastSendSeen = true;
    if (TEST_SCREENCAST_MODE === "hang-once") {
      return new Promise(() => {}); // never settles — the deadline's job
    }
    return Promise.reject(new Error("test-injected screencast failure"));
  }
  return session.send("Page.startScreencast", {
    format: "jpeg",
    quality: 55,
    maxWidth: 1280,
    maxHeight: 800,
    everyNthFrame: 1,
  });
}

// Attach the screencast to a bot entry's open page (idempotent:
// a bot already viewing keeps its existing stream). Shared by the
// queued view_start handler and the view fast lane in handleLine.
//
// Single-flight at the ATTACH level (Finding 3): session creation
// was already single-flight (cdpPromise), but two concurrent
// attachers both passed the `viewing` check before either set it
// and both sent Page.startScreencast on the shared session.
// Concurrent callers now share ONE attach promise; a shared failure
// rejects for all of them (viewing stays false and the session
// stays cached for the next attempt — nobody detaches it out from
// under another consumer; see the tryFastLane catch guard).
async function attachScreencast(botId, b) {
  if (b.viewing) return;
  if (b.attachPromise && b.attachPromisePage === b.page && pageOpen(b)) {
    return b.attachPromise;
  }
  const page = b.page;
  const attaching = (async () => {
    const session = await cdpSessionFor(botId, b);
    b.viewing = true;
    b.viewStartedAt = TIMING ? performance.now() : 0;
    const castStartedAt = TIMING ? performance.now() : 0;
    try {
      await withDeadline(
        startScreencastSend(session),
        SCREENCAST_START_DEADLINE_MS,
        "Page.startScreencast",
        "OP_TIMEOUT"
      );
    } catch (e) {
      b.viewing = false;
      throw internal(`could not start screencast: ${String(e).slice(0, 200)}`);
    }
    if (TIMING) tlog("view.start_screencast", castStartedAt, `bot=${botId}`);
  })();
  b.attachPromise = attaching;
  b.attachPromisePage = page;
  try {
    return await attaching;
  } finally {
    if (b.attachPromise === attaching) {
      b.attachPromise = null;
      b.attachPromisePage = null;
    }
  }
}

// ---------------------------------------------------------------------------
// Action barrier: while a human holds control of a bot's browser, the
// bot's own actions (open/click/type) are refused immediately — never
// queued for later. One driver at a time.
// ---------------------------------------------------------------------------
function assertNotHeld(botId) {
  if (controlHeld.get(botId)) {
    throw new RpcError(
      -32001,
      "CONTROL_HELD",
      "CONTROL_HELD: the user is driving this bot's browser"
    );
  }
}

// ---------------------------------------------------------------------------
// Downloads. The permission file is re-read for EVERY event (an admin
// flipping a setting takes effect on the next download, no restart):
//   $DIAS_HOME/browser-permissions.json
//   {"visit": "allow|ask|deny", "submit": ..., "download": ...,
//    "fill_login": ...}
// Only "download" is consulted here. This mirrors dias-core's
// contract in tools/browser.rs (a missing file or key allows the
// action; a file that is not valid JSON denies gated actions rather
// than silently allowing). One deliberate divergence: a file that
// exists but cannot be READ (permissions, transient I/O) denies
// here, where core allows — fail closed. fill_login is gated on the
// Rust side, not here.
// ---------------------------------------------------------------------------
function downloadPolicy() {
  let raw;
  try {
    raw = fs.readFileSync(
      path.join(diasHome(), "browser-permissions.json"),
      "utf8"
    );
  } catch (e) {
    return e && e.code === "ENOENT" ? "allow" : "deny";
  }
  let parsed;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return "deny";
  }
  const v = parsed && parsed.download;
  return typeof v === "string" ? v.trim().toLowerCase() : "allow";
}

function downloadDirStats(dir) {
  let files = 0;
  let bytes = 0;
  try {
    for (const name of fs.readdirSync(dir)) {
      try {
        const st = fs.statSync(path.join(dir, name));
        if (st.isFile()) {
          files += 1;
          bytes += st.size;
        }
      } catch {}
    }
  } catch {}
  return { files, bytes };
}

const reservedDownloadPaths = new Set();

function sanitizeDownloadName(name) {
  const base = String(name || "download")
    .split(/[\\/]/)
    .pop()
    .replace(/[\x00-\x1f\x7f]/g, "")
    .replace(/^\.+/, "")
    .trim();
  return (base || "download").slice(0, 200);
}

function dedupePath(dir, name) {
  let dest = path.join(dir, name);
  if (!fs.existsSync(dest) && !reservedDownloadPaths.has(dest)) {
    reservedDownloadPaths.add(dest);
    return dest;
  }
  const ext = path.extname(name);
  const stem = name.slice(0, name.length - ext.length) || "download";
  for (let i = 1; i < 1000; i++) {
    dest = path.join(dir, `${stem}-${i}${ext}`);
    if (!fs.existsSync(dest) && !reservedDownloadPaths.has(dest)) {
      reservedDownloadPaths.add(dest);
      return dest;
    }
  }
  dest = path.join(dir, `${stem}-${Date.now()}${ext}`);
  reservedDownloadPaths.add(dest);
  return dest;
}

function pushDownloadRecord(rec) {
  downloadRecords.push(rec);
  while (downloadRecords.length > MAX_DOWNLOAD_RECORDS) {
    downloadRecords.shift();
  }
}

async function handleDownload(botId, download) {
  let filename = "download";
  let url = "";
  try {
    filename = sanitizeDownloadName(download.suggestedFilename());
  } catch {}
  try {
    url = download.url();
  } catch {}
  try {
    if (downloadPolicy() === "deny") {
      try { await download.cancel(); } catch {}
      pushDownloadRecord({ bot_id: botId, filename, url, state: "denied" });
      return;
    }
    const dir = path.join(botDir(botId), "downloads");
    fs.mkdirSync(dir, { recursive: true });
    if (downloadDirStats(dir).files >= DOWNLOAD_MAX_FILES) {
      try { await download.cancel(); } catch {}
      pushDownloadRecord({ bot_id: botId, filename, url, state: "quota_exceeded", reason: "file_count" });
      return;
    }
    const dest = dedupePath(dir, filename);
    try {
      // Bounded: a wedged saveAs must not pin the reserved name (or
      // the handler) forever. On timeout the record lands as
      // "failed" via the outer catch; the file itself may still
      // arrive later and is then counted by the next event's stats.
      await withDeadline(download.saveAs(dest), DOWNLOAD_SAVE_TIMEOUT_MS, "download saveAs()", "OP_TIMEOUT");
      const st = fs.statSync(dest);
      const stats = downloadDirStats(dir);
      if (st.size > DOWNLOAD_MAX_FILE_BYTES || stats.bytes > DOWNLOAD_MAX_TOTAL_BYTES) {
        try { fs.rmSync(dest, { force: true }); } catch {}
        pushDownloadRecord({
          bot_id: botId,
          filename: path.basename(dest),
          url,
          state: "quota_exceeded",
          reason: st.size > DOWNLOAD_MAX_FILE_BYTES ? "file_size" : "total_size",
        });
      } else {
        pushDownloadRecord({
          bot_id: botId,
          filename: path.basename(dest),
          url,
          state: "saved",
          path: dest,
          size_bytes: st.size,
        });
      }
    } finally {
      reservedDownloadPaths.delete(dest);
    }
  } catch (e) {
    // A failed/cancelled download is recorded, never thrown: the
    // pool and the request that triggered it carry on.
    pushDownloadRecord({ bot_id: botId, filename, url, state: "failed" });
    console.error(
      `browser: download for bot "${botId}" did not complete: ${String(e).slice(0, 200)}`
    );
  }
}

// ---------------------------------------------------------------------------
// Login-form finder for fill_login. Runs inside the page and returns
// handles: the first VISIBLE password input, and the nearest visible
// text-like input BEFORE it in DOM order (the username field). The
// values being filled never pass through here — this only locates
// elements.
// ---------------------------------------------------------------------------
function findLoginFieldsInPage() {
  const visible = (el) => {
    const rect = el.getBoundingClientRect();
    const cs = getComputedStyle(el);
    return (
      rect.width > 0 &&
      rect.height > 0 &&
      cs.visibility !== "hidden" &&
      cs.display !== "none" &&
      !el.disabled
    );
  };
  const inputs = Array.from(document.querySelectorAll("input"));
  let password = null;
  let pwIndex = -1;
  for (let i = 0; i < inputs.length; i++) {
    const t = (inputs[i].getAttribute("type") || "").toLowerCase();
    if (t === "password" && visible(inputs[i])) {
      password = inputs[i];
      pwIndex = i;
      break;
    }
  }
  let username = null;
  if (password) {
    for (let i = pwIndex - 1; i >= 0; i--) {
      const t = (inputs[i].getAttribute("type") || "text").toLowerCase();
      if (
        ["text", "email", "tel", "url", "search"].includes(t) &&
        visible(inputs[i])
      ) {
        username = inputs[i];
        break;
      }
    }
  }
  return { username, password };
}

// ---------------------------------------------------------------------------
// SSRF navigation guard (A3-N28) — the header comment above carries
// the full policy, scope decision, exemption rationale and the
// remaining-residual wording. The BlockList below mirrors dias-core's
// blocked_nets() / ip_is_blocked() (braining/dias-core/src/tools/mod.rs)
// range for range; keep the two in sync.
// ---------------------------------------------------------------------------
const SSRF_BLOCK_LIST = (() => {
  const bl = new net.BlockList();
  // IPv4.
  bl.addSubnet("127.0.0.0", 8, "ipv4"); // loopback
  bl.addSubnet("10.0.0.0", 8, "ipv4"); // private
  bl.addSubnet("172.16.0.0", 12, "ipv4"); // private
  bl.addSubnet("192.168.0.0", 16, "ipv4"); // private
  bl.addSubnet("100.64.0.0", 10, "ipv4"); // CGNAT (RFC 6598)
  bl.addSubnet("169.254.0.0", 16, "ipv4"); // link-local
  bl.addSubnet("0.0.0.0", 8, "ipv4"); // "this network"
  bl.addSubnet("224.0.0.0", 4, "ipv4"); // multicast
  // IPv6.
  bl.addSubnet("::1", 128, "ipv6"); // loopback
  bl.addSubnet("fc00::", 7, "ipv6"); // unique local
  bl.addSubnet("fe80::", 10, "ipv6"); // link-local
  bl.addSubnet("ff00::", 8, "ipv6"); // multicast
  bl.addSubnet("::", 128, "ipv6"); // unspecified
  return bl;
})();

function ssrfIpIsBlocked(ip) {
  const version = net.isIP(ip);
  if (!version) return false;
  return SSRF_BLOCK_LIST.check(ip, version === 6 ? "ipv6" : "ipv4");
}

// Is `urlStr` an http(s) URL whose host is loopback — a literal IP
// in 127.0.0.0/8 or ::1, or the name `localhost` (optionally a
// `*.localhost` subdomain, trailing dot tolerated)? Purely
// syntactic (WHATWG URL parsing normalizes exotic IPv4 spellings
// and IPv6 forms first): NO DNS resolution, so a name that merely
// resolves to a loopback address is NOT loopback here. This mirrors
// dias-core's `browser_url_is_loopback` and is the ONLY class of
// entry URL the one-shot entry exemption below may cover — the
// loopback policy for bot-instructed `browser_open` (core:
// `ssrf_check_browser_open_url`). Every non-loopback private
// target (RFC1918, link-local incl. 169.254.169.254, CGNAT, IPv6
// unique-local, …) must go through the normal guard decision at
// EVERY layer, including a direct RPC open that bypasses core.
function ssrfIsLoopbackUrl(urlStr) {
  let parsed = null;
  try {
    parsed = new URL(urlStr);
  } catch {
    return false;
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return false;
  // WHATWG URL keeps the brackets on an IPv6 hostname.
  const host = (parsed.hostname || "").replace(/^\[(.*)\]$/, "$1").toLowerCase();
  if (!host) return false;
  const version = net.isIP(host);
  if (version === 4) return host.split(".")[0] === "127";
  if (version === 6) return host === "::1";
  const name = host.replace(/\.$/, "");
  return name === "localhost" || name.endsWith(".localhost");
}

// URL.origin for http(s) URLs; null for anything else / unparsable.
function ssrfOriginOf(urlStr) {
  try {
    const u = new URL(urlStr);
    if (u.protocol !== "http:" && u.protocol !== "https:") return null;
    return u.origin;
  } catch {
    return null;
  }
}

function recordSsrfBlock(entry, url, reason, isMainFrame, page = null) {
  const rec = { url, reason, isMainFrame: Boolean(isMainFrame), at_ms: Date.now(), page };
  entry.ssrfBlock = rec;
  // Dedicated main-frame slot (F2): the guarded goto's SSRF_BLOCKED
  // decision consults this slot for its own page, and the slot is
  // never evicted by the FIFO below — a hostile page spamming
  // blocked iframe navigations during an in-flight open cannot
  // evict the main-frame record the surfacing decision needs.
  // Cleared at the start of every guarded goto (see there), so a
  // stale popup block can never surface as a later open's failure.
  if (rec.isMainFrame) {
    // Prefer page-tagged records in the slot: a popup block
    // recorded without a page handle (route layer, before the
    // popup page surfaces) must not clobber the tracked page's
    // main-frame record for the in-flight attempt.
    const cur = entry.ssrfMainBlock;
    if (!cur || cur.page === rec.page || (rec.page && !cur.page)) {
      entry.ssrfMainBlock = rec;
    }
  }
  if (!Array.isArray(entry.ssrfBlocks)) entry.ssrfBlocks = [];
  entry.ssrfBlocks.push(rec);
  // Navigations outside a guarded goto (link clicks, self-loading
  // iframes) can record blocks with no consumer; cap the backlog so
  // a page that keeps trying cannot grow it without bound. The next
  // guarded goto clears the list at its start regardless. Eviction
  // prefers non-main-frame records for the same reason as the slot.
  while (entry.ssrfBlocks.length > 20) {
    const idx = entry.ssrfBlocks.findIndex((b) => !b.isMainFrame);
    if (idx === -1) entry.ssrfBlocks.shift();
    else entry.ssrfBlocks.splice(idx, 1);
  }
  return rec;
}

// Bounded CDP send for the guard's decision path (F3): a
// continue/fail send that Chromium never answers must not stall
// the handler past a few seconds. Returns true when the send
// completed, false on error or deadline — the caller treats both
// the same (the pause is simply not answered by this layer; see
// the header for why that stays fail-closed).
const SSRF_SEND_DEADLINE_MS = 3_000;
async function ssrfSendBounded(session, method, params) {
  let timer = null;
  const deadline = new Promise((resolve) => {
    timer = setTimeout(() => resolve(null), SSRF_SEND_DEADLINE_MS);
    if (timer.unref) timer.unref();
  });
  try {
    const sent = Promise.resolve(session.send(method, params)).then(
      () => true,
      () => false
    );
    const result = await Promise.race([sent, deadline]);
    return result === true;
  } catch {
    return false;
  } finally {
    if (timer) clearTimeout(timer);
  }
}

// ---------------------------------------------------------------------------
// First-request decision registry (F1): the route gatekeeper and
// the CDP Fetch handler can BOTH be delivered the same first
// navigation request of a page (the route layer pauses it in
// Playwright's session, the Fetch layer in the guard session).
// Exactly one of them may run the exemption/reference/DNS decision
// — the other must mirror the verdict, or the two could race the
// one-shot exemption and diverge (e.g. the route handler judging
// an exempted loopback entry URL against the previous page's
// origin after the Fetch handler already consumed the exemption).
// The first decider to synchronously BEGIN an (entry, URL)
// decision is primary; it publishes the verdict with
// ssrfDecisionFinish BEFORE acting on it. The other waits
// (bounded) for the verdict and mirrors it. Keying is per bot
// ENTRY (not per page) because the route handler cannot obtain
// the page object for a popup's first request at all (the frame
// does not exist yet — see handleSsrfRoute); the widening is
// benign because a verdict is a function of the URL, the entry's
// exemption state and the committing page's origin, and pages of
// one bot entry that navigate concurrently to the identical URL
// are judged against materially the same reference. A finished
// verdict is retained ~1.5s so a decider delivered the same
// request slightly late still mirrors instead of re-deciding; a
// genuinely new navigation to the same URL re-decides (document
// navigations on one frame serialize — a new one cannot be in
// flight while the previous request still has an unanswered
// pause in either layer, and after 1.5s the entry is gone
// regardless).
// ---------------------------------------------------------------------------
const ssrfFirstDecisions = new WeakMap(); // entry -> Map<url, decision>
function ssrfDecisionBegin(entry, url) {
  if (!entry) return null;
  let byUrl = ssrfFirstDecisions.get(entry);
  if (!byUrl) {
    byUrl = new Map();
    ssrfFirstDecisions.set(entry, byUrl);
  }
  const existing = byUrl.get(url);
  if (existing) {
    if (!existing.done) return { decision: existing, primary: false };
    if (Date.now() - existing.finished_at_ms < 1_500) {
      return { decision: existing, primary: false };
    }
    byUrl.delete(url);
  }
  let resolveFn = null;
  const promise = new Promise((r) => {
    resolveFn = r;
  });
  const decision = {
    done: false,
    blocked: false,
    reason: null,
    finished_at_ms: 0,
    promise,
    resolve: resolveFn,
  };
  byUrl.set(url, decision);
  while (byUrl.size > 32) byUrl.delete(byUrl.keys().next().value);
  return { decision, primary: true };
}
function ssrfDecisionFinish(entry, url, decision, blocked, reason) {
  if (!decision || decision.done) return;
  decision.done = true;
  decision.blocked = Boolean(blocked);
  decision.reason = reason || null;
  decision.finished_at_ms = Date.now();
  decision.resolve(decision);
  const timer = setTimeout(() => {
    const byUrl = ssrfFirstDecisions.get(entry);
    if (byUrl && byUrl.get(url) === decision) byUrl.delete(url);
  }, 15_000);
  if (timer.unref) timer.unref();
}
async function ssrfDecisionWait(decision, ms) {
  if (!decision) return null;
  if (decision.done) return decision;
  const result = await Promise.race([
    decision.promise,
    sleepMs(ms).then(() => null),
  ]);
  return result && result.done ? result : null;
}

// The guard decision for ONE cross-origin navigation destination,
// shared by every hop: returns a human-readable block reason, or
// null when the destination may proceed. Mirrors core's
// ssrf_check_url: about:blank and same-reference-origin destinations
// pass, non-http(s) schemes are refused, a literal IP is checked
// against the BlockList directly, and a hostname is resolved and
// refused if ANY address is blocked (lookup failure / no addresses
// also refuses — fail closed). With a proxy the hostname check is
// skipped (the proxy resolves names; a Node-side lookup would
// measure the wrong resolver) but the literal check still applies.
async function ssrfNavigationBlockReason(entry, urlStr, referenceOrigin) {
  if (urlStr === "about:blank") return null;
  let parsed = null;
  try {
    parsed = new URL(urlStr);
  } catch {
    return `unparsable navigation URL ${JSON.stringify(urlStr)}`;
  }
  if (referenceOrigin && ssrfOriginOf(urlStr) === referenceOrigin) return null;
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return `scheme ${JSON.stringify(parsed.protocol.replace(/:$/, ""))} is not allowed (only http/https)`;
  }
  // WHATWG URL keeps the brackets on an IPv6 hostname.
  const host = (parsed.hostname || "").replace(/^\[(.*)\]$/, "$1");
  if (!host) return "URL has no host";
  if (net.isIP(host)) {
    return ssrfIpIsBlocked(host) ? `destination is blocked IP address ${host}` : null;
  }
  if (entry.hasProxy) return null;
  let addresses = null;
  try {
    addresses = await dns.promises.lookup(host, { all: true, verbatim: true });
  } catch (e) {
    return `DNS resolution failed for '${host}': ${String((e && e.message) || e).slice(0, 200)}`;
  }
  if (!addresses || addresses.length === 0) {
    return `host '${host}' resolved to no addresses`;
  }
  for (const addr of addresses) {
    if (addr && addr.address && ssrfIpIsBlocked(addr.address)) {
      return `host '${host}' resolves to blocked address ${addr.address}`;
    }
  }
  return null;
}

// Frame state for reference-origin + main-frame decisions, kept
// WITHOUT any CDP round-trip at pause time: a session.send() issued
// while one of its Fetch requests is paused is never answered by
// this Chromium build (measured: Page.getFrameTree hung past a 30s
// goto timeout), so the guard session enables the Page domain at
// install time and mirrors every Page.frameNavigated commit into a
// per-page map (frameId -> {url, parentId}). At pause time the map
// still holds each frame's PREVIOUS committed URL — exactly the
// reference a new navigation must be judged against.
const ssrfPageFrames = new WeakMap(); // page -> Map<frameId, {url, parentId}>
// Main-frame commit counter per page ({seq, url, at_ms}), fed by
// the same Page.frameNavigated mirror. gotoWithSsrfGuard uses it to
// wait out a blocked navigation's error-page commit (see there):
// that commit is asynchronous and can lag hundreds of ms behind the
// Fetch failRequest that caused it under load.
const ssrfPageMainCommits = new WeakMap(); // page -> {seq, url, at_ms}

function ssrfFrameInfoSync(page, frameId) {
  const frames = ssrfPageFrames.get(page);
  if (!frames || !frameId) return null;
  const self = frames.get(frameId);
  if (!self) return null;
  const parent = self.parentId ? frames.get(self.parentId) : null;
  return {
    isMainFrame: ssrfPageMainFrameIds.get(page) === frameId,
    committedUrl: self.url || "",
    parentUrl: parent ? parent.url || "" : "",
  };
}

// The interception handler: one CDP Fetch.requestPaused event. It
// must never throw and must answer every paused request exactly
// once (continueRequest / failRequest), or the page hangs.
// Only Document requests are navigations (main frame + iframes) and
// get the guard decision; every other resource type is a
// subresource and continues unchecked (the scope decision).
async function handleSsrfFetchPaused(entry, page, session, ev) {
  const requestId = ev && ev.requestId;
  if (!requestId) return;
  const continueRequest = async () => {
    await ssrfSendBounded(session, "Fetch.continueRequest", { requestId });
  };
  const urlStr = (ev.request && ev.request.url) || "";
  if (ev.resourceType !== "Document") {
    await continueRequest();
    return;
  }
  const failRequest = async (reason, frameInfo) => {
    let isMainFrame = false;
    if (frameInfo) {
      isMainFrame = frameInfo.isMainFrame;
    } else {
      try {
        isMainFrame = ssrfPageMainFrameIds.get(page) === ev.frameId;
      } catch {}
    }
    recordSsrfBlock(entry, urlStr, reason, isMainFrame, page);
    await ssrfSendBounded(session, "Fetch.failRequest", {
      requestId,
      errorReason: "BlockedByClient",
    });
  };
  try {
    // Redirect hops of one navigation share its networkId, and
    // each hop also names its predecessor via redirectedRequestId:
    // the first paused request of a chain registers the chain's
    // root (URL + origin), and every later hop is judged against
    // the root's origin — the Fetch-domain equivalent of walking
    // request.redirectedFrom() to its root. Correlation accepts
    // EITHER key (a hop is re-registered under its own requestId
    // and networkId), so the chain survives a Chromium build that
    // changes one of the two mid-chain.
    const networkId = ev.networkId || null;
    let chain = networkId ? entry.ssrfChains.get(networkId) : null;
    if (!chain && ev.redirectedRequestId) {
      chain = entry.ssrfChainByRequest.get(ev.redirectedRequestId) || null;
      if (chain && networkId) entry.ssrfChains.set(networkId, chain);
    }
    if (!chain) {
      // Chain start. First-request decisions are shared with the
      // route gatekeeper through the decision registry: if the
      // route handler is already deciding (or just decided) this
      // exact request, mirror its verdict instead of deciding
      // again (see ssrfDecisionBegin).
      const begun = ssrfDecisionBegin(entry, urlStr);
      if (begun && !begun.primary) {
        const verdict = await ssrfDecisionWait(begun.decision, 8_000);
        if (verdict) {
          if (verdict.blocked) {
            await failRequest(verdict.reason || "blocked by SSRF guard", null);
            return;
          }
          const mirroredChain = {
            rootUrl: urlStr,
            rootOrigin: ssrfOriginOf(urlStr),
          };
          if (networkId) entry.ssrfChains.set(networkId, mirroredChain);
          if (requestId) entry.ssrfChainByRequest.set(requestId, mirroredChain);
          await continueRequest();
          return;
        }
        // The primary never published: fall through and decide
        // below; ssrfDecisionFinish is first-writer-wins, so the
        // late primary cannot overwrite this handler's verdict.
      }
      const finishDecision = (blocked, reason) => {
        if (begun) {
          ssrfDecisionFinish(entry, urlStr, begun.decision, blocked, reason);
        }
      };
      // Chain start. The entry-URL exemption is exact-match and
      // single-use, and only ever set by the two RPC goto sites
      // immediately before their own goto.
      const exempted = Boolean(entry.ssrfExemption) && urlStr === entry.ssrfExemption;
      if (exempted) entry.ssrfExemption = null;
      if (!exempted && urlStr !== "about:blank") {
        // Reference origin: the frame's own committed origin; a
        // fresh subframe (about:blank / empty) falls back to its
        // parent frame's committed origin, then to the page's
        // current URL (the main frame's committed URL).
        const frameInfo = ssrfFrameInfoSync(page, ev.frameId);
        let referenceOrigin = null;
        if (frameInfo) {
          if (frameInfo.committedUrl && frameInfo.committedUrl !== "about:blank") {
            referenceOrigin = ssrfOriginOf(frameInfo.committedUrl);
          }
          if (!referenceOrigin && frameInfo.parentUrl && frameInfo.parentUrl !== "about:blank") {
            referenceOrigin = ssrfOriginOf(frameInfo.parentUrl);
          }
        }
        if (!referenceOrigin) {
          try {
            referenceOrigin = ssrfOriginOf(page.url());
          } catch {}
        }
        const reason = await ssrfNavigationBlockReason(entry, urlStr, referenceOrigin);
        if (reason) {
          finishDecision(true, reason);
          await failRequest(reason, frameInfo);
          return;
        }
      }
      finishDecision(false, null);
      const newChain = {
        rootUrl: urlStr,
        rootOrigin: ssrfOriginOf(urlStr),
      };
      if (networkId) entry.ssrfChains.set(networkId, newChain);
      if (requestId) entry.ssrfChainByRequest.set(requestId, newChain);
      // Chains are only consulted while their navigation is in
      // flight; cap the maps so finished chains cannot grow them.
      while (entry.ssrfChains.size > 128) {
        entry.ssrfChains.delete(entry.ssrfChains.keys().next().value);
      }
      while (entry.ssrfChainByRequest.size > 128) {
        entry.ssrfChainByRequest.delete(entry.ssrfChainByRequest.keys().next().value);
      }
      await continueRequest();
      return;
    }
    // Redirect hop of a known chain: judged against the root origin.
    // Re-register the chain under THIS hop's ids first, so the next
    // hop can correlate by redirectedRequestId even if the
    // networkId changes mid-chain.
    if (networkId && !entry.ssrfChains.has(networkId)) {
      entry.ssrfChains.set(networkId, chain);
    }
    if (requestId) entry.ssrfChainByRequest.set(requestId, chain);
    const reason = await ssrfNavigationBlockReason(entry, urlStr, chain.rootOrigin);
    if (reason) {
      await failRequest(reason, null);
      return;
    }
    await continueRequest();
  } catch {
    // The guard itself failed unexpectedly: fail closed for
    // navigations rather than letting an unexamined one through.
    await ssrfSendBounded(session, "Fetch.failRequest", {
      requestId,
      errorReason: "BlockedByClient",
    });
  }
}

// Per-page guard installation state: page -> in-flight/done install
// promise (popup pages and the tracked page share one install), and
// page -> the CDP id of its main frame (a fallback for telling
// main-frame blocks from subframe blocks when the frame tree cannot
// be read at pause time).
const ssrfInstalls = new WeakMap();
const ssrfPageMainFrameIds = new WeakMap();

// Install the guard on ONE page: a dedicated CDP session with the
// Fetch domain enabled for every request. Called for the context's
// pages as they appear (context "page" event, registered in
// ensureBot, so popup pages are covered too), awaited by
// ensureBotPage for the tracked page before any navigation is
// issued on it, and awaited by the route gatekeeper before a
// popup's first navigation is continued (the route layer decides
// that first request itself; this install is what covers every
// hop and navigation after it). Installs are idempotent per page
// (the ssrfInstalls WeakMap hands every caller the same promise).
// Fails closed: if the session, Page.enable or Fetch.enable
// fails, the install promise rejects and the caller refuses to
// use the page.
function installSsrfGuard(entry, page) {
  const existing = ssrfInstalls.get(page);
  if (existing) return existing;
  const install = (async () => {
    const session = await withDeadline(
      entry.context.newCDPSession(page),
      OP_TIMEOUT_MS,
      "ssrf newCDPSession()",
      "OP_TIMEOUT"
    );
    session.on("Fetch.requestPaused", (ev) => {
      void handleSsrfFetchPaused(entry, page, session, ev);
    });
    // Mirror frame commits into the per-page map the pause handler
    // reads (see ssrfFrameInfoSync for why this must be event-fed,
    // never queried at pause time).
    const frames = new Map();
    ssrfPageFrames.set(page, frames);
    session.on("Page.frameNavigated", (ev) => {
      const f = ev && ev.frame;
      if (!f || !f.id) return;
      if (!f.parentId) {
        // A main-frame commit under a NEW frame id (cross-process
        // navigation) invalidates every subframe entry.
        if (ssrfPageMainFrameIds.get(page) !== f.id) frames.clear();
        ssrfPageMainFrameIds.set(page, f.id);
        // The entry's most recent main-frame commit, on any of its
        // pages: the route gatekeeper uses it as the reference
        // origin for a popup's first request, whose opener is the
        // page that committed most recently in this entry in the
        // overwhelmingly common single-active-page case (the
        // popup's own frame does not exist yet at decision time).
        if (f.url) entry.ssrfLastMainUrl = f.url;
        const prevCommit = ssrfPageMainCommits.get(page);
        ssrfPageMainCommits.set(page, {
          seq: (prevCommit ? prevCommit.seq : 0) + 1,
          url: f.url || "",
          at_ms: Date.now(),
        });
      }
      frames.set(f.id, { url: f.url || "", parentId: f.parentId || null });
      while (frames.size > 128) {
        const oldest = frames.keys().next().value;
        if (oldest === ssrfPageMainFrameIds.get(page)) break;
        frames.delete(oldest);
      }
    });
    session.on("Page.frameDetached", (ev) => {
      if (ev && ev.frameId) frames.delete(ev.frameId);
    });
    page.once("close", () => {
      entry.ssrfChains.clear();
      entry.ssrfChainByRequest.clear();
      // detach() rejects when the target is already gone (teardown
      // races); that rejection must be handled, never unhandled.
      try {
        const p = session.detach();
        if (p && typeof p.catch === "function") p.catch(() => {});
      } catch {}
    });
    // Page.enable feeds the frame events above, and the pause
    // handler's attribution depends on them EXCLUSIVELY: main vs
    // subframe classification, the per-frame reference origins and
    // the error-commit settle tracker all come from the
    // Page.frameNavigated mirror. Page.enable is therefore NOT
    // best-effort (F4): if it fails, the install fails closed —
    // the promise rejects, the session is detached, and callers
    // close the page / abort the navigation rather than run with
    // a guard that would misclassify main-frame blocks as
    // subframe ones. The one-off getFrameTree below stays
    // best-effort: it only seeds the main-frame id for a page that
    // already committed a document before this session attached;
    // with Page.enable live, any later commit corrects the seed
    // (neither call happens at pause time).
    try {
      await withDeadline(
        session.send("Page.enable"),
        3_000,
        "ssrf Page.enable",
        "OP_TIMEOUT"
      );
    } catch (e) {
      try {
        const detached = session.detach();
        if (detached && typeof detached.catch === "function") {
          detached.catch(() => {});
        }
      } catch {}
      throw e;
    }
    try {
      const { frameTree } = await withDeadline(
        session.send("Page.getFrameTree"),
        3_000,
        "ssrf Page.getFrameTree",
        "OP_TIMEOUT"
      );
      if (frameTree && frameTree.frame && frameTree.frame.id) {
        ssrfPageMainFrameIds.set(page, frameTree.frame.id);
        frames.set(frameTree.frame.id, {
          url: frameTree.frame.url || "",
          parentId: null,
        });
      }
    } catch {}
    // Fetch.enable is the guard's interception switch: like
    // Page.enable above it is NOT best-effort, and its send goes
    // through the same bounded mechanism as every other guard
    // send (F3) — a send Chromium never answers must not hang
    // the install, and a failed or timed-out enable fails the
    // install closed (detach + reject) rather than returning a
    // session that pauses nothing.
    const fetchEnabled = await ssrfSendBounded(session, "Fetch.enable", {
      patterns: [{ urlPattern: "*", requestStage: "Request" }],
    });
    if (!fetchEnabled) {
      try {
        const detached = session.detach();
        if (detached && typeof detached.catch === "function") {
          detached.catch(() => {});
        }
      } catch {}
      throw new Error("ssrf Fetch.enable failed or timed out");
    }
    return session;
  })();
  ssrfInstalls.set(page, install);
  return install;
}


// The route gatekeeper (guard layer 1, F1): one handler per bot
// context, registered in ensureBot before any page exists there.
// Playwright pauses every request of every page in the context in
// its own Fetch session, enabled during the page's initialization
// BEFORE the new target is resumed — so this handler is the only
// mechanism that can decide a popup's FIRST navigation before
// Chromium connects (see the header for the measured failure of
// external pause-on-start). Non-navigation requests continue
// unchecked (the scope decision). Navigation requests share the
// full guard decision with the CDP Fetch layer through the
// decision registry. Two shapes of navigation request arrive:
//
//   * Existing-frame navigations (tracked page, iframes, and any
//     later navigation of an already-surfaced popup): the frame
//     and page are available, the page's CDP guard is installed,
//     and layer 2 covers every redirect hop — this handler decides
//     (or mirrors) only the first request and releases it.
//
//   * New-page initial navigations (window.open / target=_blank
//     popups): request.frame() THROWS ("the request was issued
//     before the frame is created") and the popup's Page object
//     only surfaces in Playwright after its first navigation
//     commits, so neither the page nor a CDP session for it can
//     exist yet — measured live. This handler is therefore the
//     ONLY guard that can act on the popup's first chain at all:
//     it decides the first URL (reference origin = the entry's
//     last committed main-frame URL, i.e. the opener's), and for
//     GET/HEAD it then walks the redirect chain with route.fetch
//     (maxRedirects 0), deciding every hop URL BEFORE that hop is
//     fetched, so a cross-origin hop to a blocked address aborts
//     the navigation without the hop target ever being contacted
//     by Chromium or by the probe. Non-GET/HEAD popup chains are
//     decided on their first hop only — a documented residual
//     (their hops cannot be probed without re-issuing a body, and
//     the popup's later navigations are fully CDP-guarded once
//     the page surfaces and its install lands). A probe failure
//     aborts the navigation (fail closed): the chain could not be
//     verified, so it is not released. The same applies when the
//     walk's 10-hop budget runs out while the chain is still
//     redirecting: Chromium's own redirect limit is higher and no
//     other layer can see a popup's first chain, so the hops past
//     the budget are unverifiable and exhaustion aborts rather
//     than releasing a partially-decided chain. The walk's other
//     exits — a non-redirect response, a missing Location, a loop
//     back through already-decided URLs — release only chains
//     whose every reachable URL was decided.
//
// This handler must never throw and must answer every route
// exactly once.
async function handleSsrfRoute(entry, route, request) {
  const safeFallback = async () => {
    try {
      await route.fallback();
    } catch {}
  };
  const safeAbort = async () => {
    try {
      await route.abort("blockedbyclient");
    } catch {}
  };
  let isNavigation = false;
  try {
    isNavigation = request.isNavigationRequest();
  } catch {
    isNavigation = false;
  }
  if (!isNavigation) {
    await safeFallback();
    return;
  }
  let urlStr = "";
  try {
    urlStr = request.url() || "";
  } catch {}
  if (!urlStr || urlStr === "about:blank") {
    await safeFallback();
    return;
  }
  let page = null;
  let frame = null;
  let frameUnavailable = false;
  try {
    frame = request.frame();
    page = frame ? frame.page() : null;
  } catch {
    // The popup shape: the request was issued before its frame
    // was created. page stays null; the navigation is the new
    // page's main-frame navigation by construction.
    frameUnavailable = true;
  }
  if (!frameUnavailable && (!page || !frame)) {
    // A navigation that cannot be attributed to a frame cannot be
    // judged — fail closed rather than releasing it unexamined.
    await safeAbort();
    return;
  }
  const isMainFrame = frameUnavailable
    ? true
    : (() => {
        try {
          return frame.parentFrame() == null;
        } catch {
          return false;
        }
      })();
  // Arbitrate with the CDP layer FIRST (synchronously, before any
  // await that could let it start deciding in parallel): if it is
  // already deciding this exact request, mirror its verdict. (For
  // the popup shape the CDP layer cannot be deciding — the page
  // has not surfaced — so this handler is primary there.)
  const begun = ssrfDecisionBegin(entry, urlStr);
  if (begun && !begun.primary) {
    const verdict = await ssrfDecisionWait(begun.decision, 8_000);
    if (verdict) {
      if (verdict.blocked) await safeAbort();
      else await safeFallback();
      return;
    }
    // No verdict within the bound: decide below (first finish
    // wins, so a late verdict from the CDP layer cannot override
    // this handler's own decision after the fact).
  }
  const finishDecision = (blocked, reason) => {
    if (begun) ssrfDecisionFinish(entry, urlStr, begun.decision, blocked, reason);
  };
  try {
    if (!frameUnavailable) {
      // Layer 2 must be live on this page before its navigation
      // proceeds, or the hops would escape. The install is
      // idempotent per page; for the tracked page it has already
      // completed (ensureBotPage awaited it before any goto).
      const installOk = await Promise.race([
        installSsrfGuard(entry, page).then(
          () => true,
          () => false
        ),
        sleepMs(8_000).then(() => false),
      ]);
      if (!installOk) {
        const reason = "SSRF navigation guard could not be installed on this page";
        finishDecision(true, reason);
        recordSsrfBlock(entry, urlStr, reason, isMainFrame, page);
        await safeAbort();
        return;
      }
    }
    // Entry-URL exemption: exact-match, single-use, consumed
    // synchronously exactly like the CDP layer does.
    const exempted = Boolean(entry.ssrfExemption) && urlStr === entry.ssrfExemption;
    if (exempted) entry.ssrfExemption = null;
    let reason = null;
    let blockedUrl = urlStr;
    if (!exempted && urlStr !== "about:blank") {
      // Reference origin: the frame's own committed origin; a
      // fresh subframe falls back to its parent frame's; a popup
      // (no frame yet) falls back to the entry's last committed
      // main-frame URL (its opener's); last resort the page's URL.
      let referenceOrigin = null;
      if (frameUnavailable) {
        if (entry.ssrfLastMainUrl && entry.ssrfLastMainUrl !== "about:blank") {
          referenceOrigin = ssrfOriginOf(entry.ssrfLastMainUrl);
        }
      } else {
        try {
          const frameUrl = frame.url();
          if (frameUrl && frameUrl !== "about:blank") {
            referenceOrigin = ssrfOriginOf(frameUrl);
          }
        } catch {}
        if (!referenceOrigin) {
          try {
            const parent = frame.parentFrame();
            const parentUrl = parent ? parent.url() : "";
            if (parentUrl && parentUrl !== "about:blank") {
              referenceOrigin = ssrfOriginOf(parentUrl);
            }
          } catch {}
        }
        if (!referenceOrigin) {
          try {
            const opener = await Promise.race([
              page.opener(),
              sleepMs(2_000).then(() => null),
            ]);
            if (opener) referenceOrigin = ssrfOriginOf(opener.url());
          } catch {}
        }
        if (!referenceOrigin) {
          try {
            referenceOrigin = ssrfOriginOf(page.url());
          } catch {}
        }
      }
      reason = await ssrfNavigationBlockReason(entry, urlStr, referenceOrigin);
      if (!reason && frameUnavailable) {
        // The popup's first chain: no CDP layer can see its hops
        // (the page has not surfaced), so walk the chain here for
        // GET/HEAD, deciding each hop before fetching it.
        let method = "GET";
        try {
          method = String(request.method() || "GET").toUpperCase();
        } catch {}
        if (method === "GET" || method === "HEAD") {
          const chainOrigin = ssrfOriginOf(urlStr);
          const visited = new Set([urlStr]);
          let currentUrl = urlStr;
          // True while the last probed response still redirects
          // onward to a decided URL whose own response has NOT
          // been probed yet: the chain continues past everything
          // this walk has seen. Reset at the top of every hop, so
          // the safe exits below (a non-3xx response, a missing
          // Location, a loop through already-decided URLs) clear
          // it — every URL reachable through those exits was
          // already decided. It stays set only when the loop ends
          // by exhausting the hop budget with a redirect pending.
          let chainContinues = false;
          for (let hop = 0; hop < 10 && !reason; hop++) {
            chainContinues = false;
            let resp = null;
            try {
              resp = await route.fetch({
                url: currentUrl,
                maxRedirects: 0,
                timeout: 15_000,
              });
            } catch (e) {
              reason = `popup redirect chain could not be verified at ${currentUrl}: ${String(
                (e && e.message) || e
              ).slice(0, 200)}`;
              blockedUrl = currentUrl;
              break;
            }
            let status = 0;
            try {
              status = resp.status();
            } catch {}
            if (status < 300 || status >= 400) break;
            let location = null;
            try {
              location = resp.headers()["location"] || null;
            } catch {}
            if (!location) break;
            let nextUrl = null;
            try {
              nextUrl = new URL(location, currentUrl).toString();
            } catch {
              reason = `popup redirect chain has an unparsable redirect target ${JSON.stringify(location)}`;
              blockedUrl = currentUrl;
              break;
            }
            if (visited.has(nextUrl)) break; // a loop through already-decided URLs
            visited.add(nextUrl);
            const hopReason = await ssrfNavigationBlockReason(
              entry,
              nextUrl,
              chainOrigin
            );
            if (hopReason) {
              reason = hopReason;
              blockedUrl = nextUrl;
              break;
            }
            currentUrl = nextUrl;
            chainContinues = true;
          }
          if (!reason && chainContinues) {
            // The hop budget ran out while the chain was still
            // redirecting: the remaining hops are unverifiable —
            // releasing here would let Chromium follow them with
            // no guard at all (its own redirect limit is 20, and
            // no other layer can exist for a popup's first chain).
            // Fail closed exactly like a probe failure above: set
            // the reason and let the shared block path below
            // publish the decision, record the block and abort.
            reason = `popup redirect chain could not be verified within the 10-hop walk budget: still redirecting at ${currentUrl}`;
            blockedUrl = currentUrl;
          }
        }
      }
    }
    finishDecision(Boolean(reason), reason);
    if (reason) {
      recordSsrfBlock(entry, blockedUrl, reason, isMainFrame, page);
      await safeAbort();
      return;
    }
    await safeFallback();
  } catch {
    // The gatekeeper itself failed: fail closed for navigations.
    finishDecision(true, "SSRF route gatekeeper failed");
    await safeAbort();
  }
}

// Guarded goto, used by BOTH navigation call sites (`open` and the
// botPageForRead rehydration). Records the target URL as the
// one-shot entry exemption when it is loopback (and only then),
// clears any stale block records, runs the
// goto, and — when the goto throws OR settles — surfaces a
// main-frame block recorded during the attempt as SSRF_BLOCKED.
// Subframe blocks recorded during the attempt are consumed silently
// (they aborted only their own frame). The exemption is always
// cleared when the goto settles, consumed or not.
async function gotoWithSsrfGuard(entry, url, gotoOptions) {
  // The one-shot exemption covers LOOPBACK entry URLs only (see
  // ssrfIsLoopbackUrl): a non-loopback entry URL gets no exemption
  // and its first hop goes through the normal guard decision, so a
  // direct RPC open to a private/LAN/metadata address is refused
  // by this layer too — not just by dias-core. Public entry URLs
  // need no exemption (the decision passes them); loopback is the
  // one class core deliberately allows at open that the guard
  // decision would otherwise refuse.
  entry.ssrfExemption = ssrfIsLoopbackUrl(url) ? url : null;
  entry.ssrfBlock = null;
  entry.ssrfBlocks = [];
  entry.ssrfMainBlock = null;
  // F6(b) tightening: a PREVIOUS attempt's blocked navigation can
  // still have its error-page commit in flight when the next goto
  // is issued; starting this goto on top of it can kill it with
  // an "interrupted by another navigation" NAV_FAILED. If the
  // page's latest main-frame commit is a very recent error-page
  // commit, wait briefly for the commit stream to go quiet before
  // issuing the goto (bounded — a commit that never settles must
  // not hang the call; the residual beyond this window is the one
  // documented in the header).
  if (entry.page) {
    const drainDeadline = Date.now() + 2_000;
    for (;;) {
      const commit = ssrfPageMainCommits.get(entry.page);
      if (
        !commit ||
        !String(commit.url || "").startsWith("chrome-error://") ||
        Date.now() - commit.at_ms >= 250 ||
        Date.now() >= drainDeadline
      ) {
        break;
      }
      await sleepMs(50);
    }
  }
  // Main-frame commit sequence at attempt start: a block below must
  // wait for a NEWER main-frame commit (the error page) to land and
  // go quiet before this helper returns — see the block branch.
  const commitAtStart = entry.page
    ? (ssrfPageMainCommits.get(entry.page) || {}).seq || 0
    : 0;
  let result = null;
  let gotoError = null;
  const gotoStartedAt = TIMING ? performance.now() : 0;
  try {
    result = await entry.page.goto(url, gotoOptions);
  } catch (e) {
    gotoError = e;
  }
  if (TIMING) tlog("nav.goto", gotoStartedAt, `url=${url} error=${gotoError ? "yes" : "no"}`);
  if (entry.ssrfExemption === url) entry.ssrfExemption = null;
  const blocks = Array.isArray(entry.ssrfBlocks) ? entry.ssrfBlocks : [];
  // The dedicated main-frame slot is consulted alongside the list
  // (F2): a main-frame block for THIS page recorded during the
  // attempt surfaces even if the capped list has since evicted it
  // under iframe-block spam. Blocks are page-tagged; a popup's
  // main-frame block (a different page of the same bot entry)
  // never fails this goto — it was aborted on its own page.
  const slotBlock =
    entry.ssrfMainBlock &&
    entry.ssrfMainBlock.isMainFrame &&
    (!entry.page || entry.ssrfMainBlock.page === entry.page)
      ? entry.ssrfMainBlock
      : null;
  const mainBlock =
    slotBlock ||
    blocks.find(
      (b) =>
        b.isMainFrame && (!entry.page || (b.page && b.page === entry.page))
    );
  entry.ssrfBlocks = [];
  entry.ssrfBlock = null;
  entry.ssrfMainBlock = null;
  if (mainBlock) {
    // A blocked main-frame navigation commits an error page, but
    // that commit is ASYNCHRONOUS: measured on this Chromium, the
    // chrome-error://chromewebdata/ frame commit can land ~400ms
    // AFTER the Fetch failRequest that caused it (longer under
    // load), and a plain waitForLoadState does NOT cover the gap —
    // it resolves against the PREVIOUS document, which is already
    // past domcontentloaded, while the error navigation has not
    // committed yet. Returning then lets the caller's NEXT goto
    // race the still-in-flight error navigation and die with
    // `Navigation to "..." is interrupted by another navigation to
    // "chrome-error://chromewebdata/"` (the A3-N28 case-3 failure:
    // a same-origin chain whose LANDING HOP WAS NEVER BLOCKED was
    // killed by the PREVIOUS test case's late error commit — CDP
    // traces show the hop paused with the chain's networkId /
    // redirectedRequestId intact and was continued; the reference
    // -origin logic was not the fault). So wait until a main-frame
    // commit NEWER than this attempt's start has landed AND no
    // further main commit has arrived for a quiet window (a prior
    // block's delayed commit can land inside this attempt, with
    // this attempt's own error commit following it), bounded so a
    // commit that never comes cannot hang the call.
    const settleDeadline = Date.now() + 8_000;
    while (Date.now() < settleDeadline) {
      const commit = entry.page ? ssrfPageMainCommits.get(entry.page) : null;
      if (
        commit &&
        commit.seq > commitAtStart &&
        Date.now() - commit.at_ms >= 500
      ) {
        break;
      }
      await sleepMs(50);
    }
    try {
      await entry.page.waitForLoadState("domcontentloaded", { timeout: 2000 });
    } catch {}
    try {
      await entry.page.waitForTimeout(100);
    } catch {}
    throw new RpcError(
      -32005,
      "SSRF_BLOCKED",
      `navigation blocked by SSRF guard: ${mainBlock.url} (${mainBlock.reason})`
    );
  }
  if (gotoError) throw gotoError;
  return result;
}

// ---------------------------------------------------------------------------
// Tier transitions
// ---------------------------------------------------------------------------

// Drop every in-memory record that is bound to the bot's LIVE
// context/pages, once that context is gone (cold, recycle, wedged
// teardown). Before this, only `purge` cleaned these maps, so a bot
// that had ever browsed leaked them for the life of the sidecar
// process — worst of all `refRegistry`, whose entries hold live
// Playwright Frame objects, and `snapBaseline`, which holds the
// last snapshot's full text. What must SURVIVE a cold is untouched:
// the on-disk profile (the login truth), `lastUrls` (rehydration),
// control/help state, download records, and any shard-cap override.
// Refs/baseline are rebuilt wholesale by the first snapshot after
// the bot wakes, and the perception epoch resets with them, so a
// pre-cold ref can never resolve against the new context.
function dropContextBoundState(botId) {
  refRegistry.delete(botId);
  snapBaseline.delete(botId);
  pageStack.delete(botId);
  pendingTabNotes.delete(botId);
  adoptionHolds.delete(botId);
  passwordProbeRecords.delete(botId);
  perceptionGen.delete(botId);
  perceptionIssuedGen.delete(botId);
  repeatTracker.delete(botId);
  // A dialog record belongs to a page of the dead context; the
  // context close resolves the dialog itself, so only the record
  // is dropped here (purge additionally dismisses it explicitly
  // because it closes the context by hand).
  pendingDialogs.delete(botId);
  // Wake any event waiter so it resolves now instead of lingering
  // until its own timeout against a context that no longer exists.
  notifyWaiters(dialogWaiters, botId);
  notifyWaiters(popupWaiters, botId);
}

async function coolToWarm(botId) {
  const b = bots.get(botId);
  if (!b) return;
  await stopViewQuiet(b);
  if (pageOpen(b)) {
    const url = safeUrl(b.page);
    if (url && /^https?:\/\//i.test(url)) noteLastUrl(botId, url);
  }
  // Warm means NO live page: close the working page AND every page
  // sitting on the popup return stack. The stack pages used to
  // survive cooling, so a "warm" bot kept one renderer per stacked
  // popup alive inside its context — the warm tier's measured
  // 178-185 MB floor is for a context with its pages closed.
  // Closing a page never touches the profile/cookies (login state
  // belongs to the context, not the page); the bot reopens at
  // lastUrl on its next use, exactly as after a main-page cool.
  const openPages = b.context.pages().filter((p) => !p.isClosed());
  if (openPages.length) {
    for (const p of openPages) {
      try {
        await withDeadline(p.close(), OP_TIMEOUT_MS, "page.close()", "OP_TIMEOUT");
      } catch {
        // Bounded per page: one stuck close must not strand the
        // others. Survivors are re-homed below.
      }
    }
    const survivors = b.context.pages().filter((p) => !p.isClosed());
    if (!survivors.length) {
      b.page = null;
      pageStack.delete(botId);
      pendingTabNotes.delete(botId);
    } else {
      // Some page did not close within its deadline: keep the
      // entry honestly hot (never report warm while a zombie page
      // lingers in the context); the next sweep retries the cool.
      // The working page stays the working page if it survived,
      // else a survivor takes over and the rest form the stack.
      const active = survivors.includes(b.page) ? b.page : survivors[0];
      b.page = active;
      const rest = survivors.filter((p) => p !== active);
      if (rest.length) pageStack.set(botId, rest);
      else pageStack.delete(botId);
    }
  }
  await saveBotState(botId);
}

async function coolToCold(botId) {
  const b = bots.get(botId);
  if (!b) return;
  await stopViewQuiet(b);
  if (pageOpen(b)) {
    const url = safeUrl(b.page);
    if (url && /^https?:\/\//i.test(url)) noteLastUrl(botId, url);
  }
  await saveBotState(botId);
  const shard = b.shard;
  bots.delete(botId);
  shard.botIds.delete(botId);
  dropContextBoundState(botId);
  // destroyShard closes the persistent context (its Chromium exits)
  // and kills the tree if it lingers; the profile dir stays on disk.
  await destroyShard(shard);
}

async function ensureBot(botId) {
  const existing = liveBot(botId);
  if (existing) return existing;
  // Enforce the warm cap before creating a context: cold-evict the
  // LRU other bots until there is room.
  while (bots.size >= CAPS.warm) {
    const victim = lruVictim(botId);
    if (!victim) break;
    await coolToCold(victim);
  }
  const proxyOpt = await getProxyOption();
  const { context, shard, profileExisted } = await launchBotContext(botId);
  // A concurrent ensure for the same bot (e.g. an abandoned call
  // whose handler resumed after its CALL_TIMEOUT) may have registered
  // an entry while this context was being created: never overwrite
  // it — destroy the duplicate process and defer to that entry.
  const raced = liveBot(botId);
  if (raced) {
    shard.botIds.delete(botId);
    try {
      await destroyShard(shard);
    } catch {}
    return raced;
  }
  // Seed the in-memory last-URL map from disk: after a sidecar
  // restart this is what lets botPageForRead reopen the page the
  // bot left (below) instead of landing on a blank page.
  if (!lastUrls.has(botId)) {
    const persisted = persistedLastUrl(botId);
    if (persisted) lastUrls.set(botId, persisted);
  }
  const entry = {
    shard,
    context,
    page: null,
    freshLaunch: true,
    usedAt: Date.now(),
    // SSRF guard state (A3-N28): whether this context was created
    // with a proxy (its Fetch handler skips the hostname DNS check),
    // the one-shot entry-URL exemption, the block record(s) from the
    // Fetch handler, and the in-flight redirect chains, keyed by
    // networkId and by Fetch requestId (for redirectedRequestId
    // correlation) -> {rootUrl, rootOrigin}.
    hasProxy: Boolean(proxyOpt && proxyOpt.server),
    ssrfExemption: null,
    ssrfBlock: null,
    ssrfBlocks: [],
    ssrfMainBlock: null,
    ssrfLastMainUrl: null,
    ssrfChains: new Map(),
    ssrfChainByRequest: new Map(),
  };
  bots.set(botId, entry);
  // The SSRF route gatekeeper (guard layer 1) must be registered
  // before ANY page is created in this context — Playwright only
  // enables its Fetch interception during a page's initialization
  // for contexts that already have a route, and that interception
  // is what decides a popup's first navigation before Chromium
  // connects. Fail closed: a context the gatekeeper cannot be
  // registered on is closed and the bot is not served from it.
  const routeStartedAt = TIMING ? performance.now() : 0;
  try {
    await context.route("**/*", (route, request) =>
      handleSsrfRoute(entry, route, request)
    );
    if (TIMING) tlog("ensure.route_register", routeStartedAt, `bot=${botId}`);
  } catch (e) {
    bots.delete(botId);
    shard.botIds.delete(botId);
    try {
      await context.close();
    } catch {}
    throw internal(
      `could not register SSRF route gatekeeper: ${String(e).slice(0, 300)}`
    );
  }
  // The SSRF guard installs per page (a CDP Fetch session — see
  // installSsrfGuard). Register for every page this context ever
  // creates, popups included; ensureBotPage additionally AWAITS the
  // install for the tracked page before any navigation is issued
  // on it, and the route gatekeeper awaits it before continuing a
  // popup's first navigation. A page whose guard cannot be
  // installed is closed rather than used unguarded (fail closed).
  context.on("page", (newPage) => {
    void (async () => {
      try {
        await installSsrfGuard(entry, newPage);
      } catch (e) {
        console.error(
          `browser: could not install SSRF navigation guard on a page of bot "${botId}": ${String(e).slice(0, 200)}; closing it`
        );
        try {
          void newPage.close();
        } catch {}
        return;
      }
      wirePage(botId, entry, newPage);
      await maybeAdoptPopup(botId, entry, newPage);
    })();
  });
  // Profile seeding, once the entry is fully wired (the migration's
  // seed navigations ride the guard layers registered above):
  //   * a bot upgrading from the storage-state era (snapshot exists,
  //     profile dir did NOT before this launch) is migrated from
  //     the snapshot and stamped, so it never re-seeds;
  //   * every other launch re-adds the snapshot's SESSION cookies,
  //     which Chromium dropped when the previous process closed.
  const seedStartedAt = TIMING ? performance.now() : 0;
  if (!profileExisted && fs.existsSync(stateFile(botId))) {
    await migrateLegacyState(botId, entry);
    if (TIMING) tlog("ensure.seed_migrate", seedStartedAt, `bot=${botId}`);
    try {
      writeProfileJson(botId, { bot_id: botId, persistent_migrated_ms: Date.now() });
    } catch {}
    // Land a fresh derived snapshot of the migrated state right
    // away, so the on-disk snapshot matches the profile even if the
    // sidecar dies before the first debounced save.
    await saveBotState(botId);
  } else {
    await restoreSessionCookies(botId, entry);
    if (TIMING) tlog("ensure.seed_restore_cookies", seedStartedAt, `bot=${botId}`);
  }
  return entry;
}

// Per-page wiring (W3): dialog interception + close bookkeeping,
// attached exactly once per page (tracked pages and popups alike).
// Downloads stay wired where they were (ensureBotPage for the
// tracked page, maybeAdoptPopup for adopted popups) because the
// download handler predates this wiring and its call sites differ.
function wirePage(botId, b, page) {
  if (wiredPages.has(page)) return;
  wiredPages.add(page);
  page.on("dialog", (dialog) => {
    // HOLD the dialog: do not accept or dismiss here. The action
    // that triggered it returns a dialog stub (see
    // awaitActionOrDialog / the takeSnapshot guard) and the model
    // resolves it explicitly via the `dialog` RPC.
    pendingDialogs.set(botId, {
      dialog,
      info: {
        type: dialog.type(),
        message: dialog.message(),
        default_value: dialog.defaultValue(),
      },
      page,
    });
    notifyWaiters(dialogWaiters, botId);
  });
  page.on("close", () => {
    const pend = pendingDialogs.get(botId);
    if (pend && pend.page === page) pendingDialogs.delete(botId);
    // The bot's working page closed (site closed its own popup, or
    // the user closed the tab in the live view): fall back to the
    // page it was adopted from, if any.
    if (b.page === page) {
      const stack = pageStack.get(botId) || [];
      if (stack.length) {
        b.page = stack.pop();
        bumpPerceptionGen(botId);
      }
    }
  });
}

// Popup adoption (W3): a page the site opened FROM the bot's
// working page (target=_blank, window.open) becomes the working
// page — before this, such pages were explicitly ignored and any
// flow continuing in the new tab was stranded. The previous page
// goes on pageStack; `tab_close` (or the popup closing itself)
// returns to it. Adoption is surfaced on the next snapshot
// (`new_tab`) — never silent.
// Adoption holds (phase 2, §4.6): while an `open` RPC is in
// flight, a script-opened popup must not hijack the working page
// mid-call — the open's own snapshot has to describe the page the
// open navigated to. Popups arriving during the hold are queued
// and adopted the moment the open finishes, so the bot's NEXT
// snapshot sees the new tab (with its `new_tab` note) exactly as
// before. Clicks never hold: the click path waits for adoption
// inside its own call.
const adoptionHolds = new Map(); // botId -> Page[] (queued popups)
function holdAdoption(botId) {
  if (!adoptionHolds.has(botId)) adoptionHolds.set(botId, []);
}
function releaseAdoptionHold(botId, b) {
  const queued = adoptionHolds.get(botId);
  if (!queued) return;
  adoptionHolds.delete(botId);
  for (const p of queued) {
    if (!p.isClosed()) void maybeAdoptPopup(botId, b, p);
  }
}

// Enforce MAX_PAGES_PER_BOT after an adoption grew the bot's page
// set: close the OLDEST stack pages (bottom of the return stack —
// the pages the bot left longest ago) until the bot is back at the
// cap. The working page is never closed, and neither is a page
// blocked on a held dialog (an OAuth/payment popup mid-flow) or
// the page the live view is streaming. If only protected pages
// remain over the cap, the cap yields for this adoption — losing a
// mid-flow popup is worse than one extra renderer until the next
// adoption or cool reclaims it.
async function enforcePageCap(botId, b) {
  const live = () => b.context.pages().filter((p) => !p.isClosed()).length;
  if (live() <= MAX_PAGES_PER_BOT) return;
  const stack = pageStack.get(botId) || [];
  const dialogPage = (pendingDialogs.get(botId) || {}).page || null;
  while (live() > MAX_PAGES_PER_BOT) {
    const idx = stack.findIndex(
      (p) => p && !p.isClosed() && p !== b.page && p !== b.cdpPage && p !== dialogPage
    );
    if (idx === -1) break;
    const [victim] = stack.splice(idx, 1);
    try {
      await withDeadline(victim.close(), OP_TIMEOUT_MS, "page.close()", "OP_TIMEOUT");
    } catch {}
  }
  if (stack.length) pageStack.set(botId, stack);
  else pageStack.delete(botId);
}

async function maybeAdoptPopup(botId, b, newPage) {
  if (!b.page || b.page === newPage || newPage.isClosed()) return;
  let opener = null;
  try {
    opener = await newPage.opener();
  } catch {
    return;
  }
  if (opener !== b.page) return;
  const hold = adoptionHolds.get(botId);
  if (hold) {
    if (!hold.includes(newPage)) hold.push(newPage);
    return;
  }
  // §4.6: a popup that has ALREADY landed on a browser error
  // document (its navigation was blocked by the SSRF guard before
  // this adoption ran) is not adopted at all — close it and keep
  // the opener as the working page.
  if (isErrorPageUrl(safeUrl(newPage) || "")) {
    try {
      await newPage.close();
    } catch {}
    return;
  }
  const stack = pageStack.get(botId) || [];
  stack.push(b.page);
  pageStack.set(botId, stack);
  b.page = newPage;
  const adoptedBotId = botId;
  newPage.on("download", (dl) => {
    void handleDownload(adoptedBotId, dl);
  });
  pendingTabNotes.set(botId, { url: safeUrl(newPage) || "" });
  bumpPerceptionGen(botId);
  notifyWaiters(popupWaiters, botId);
  watchAdoptedPopup(botId, b, newPage);
  await enforcePageCap(botId, b);
}

// §4.6 (phase 2): adoption happens at page creation, BEFORE the
// popup's first navigation commits — so a popup whose navigation
// is then blocked (SSRF guard) or fails lands on an error
// document AFTER being adopted, and the bot silently loses its
// working page (the phase-1 ssrf scenario-6 failure: snapshots
// of chrome-error://chromewebdata/ surfacing as `new_tab`). Watch
// the adopted page's main-frame commits until it reaches a real
// document: an error commit first means the popup never really
// opened — un-adopt it.
function watchAdoptedPopup(botId, b, newPage) {
  const onNav = (frame) => {
    if (frame !== newPage.mainFrame()) return;
    const url = frame.url() || "";
    if (/^https?:\/\//i.test(url)) {
      newPage.off("framenavigated", onNav);
      return;
    }
    if (isErrorPageUrl(url)) {
      newPage.off("framenavigated", onNav);
      unadoptErrorPopup(botId, b, newPage);
    }
  };
  newPage.on("framenavigated", onNav);
  // The error commit may have landed between adoption and this
  // listener attaching.
  if (isErrorPageUrl(safeUrl(newPage) || "")) {
    newPage.off("framenavigated", onNav);
    unadoptErrorPopup(botId, b, newPage);
  }
}

function unadoptErrorPopup(botId, b, errorPage) {
  if (b.page === errorPage) {
    // Restore the page the bot was on before this adoption (the
    // stack's live entries, newest first).
    const stack = pageStack.get(botId) || [];
    let prev = null;
    while (stack.length) {
      const cand = stack.pop();
      if (cand && !cand.isClosed()) {
        prev = cand;
        break;
      }
    }
    if (prev) b.page = prev;
    pendingTabNotes.delete(botId);
    bumpPerceptionGen(botId);
  } else {
    // A later popup superseded this one; the error page can only
    // be sitting in the return stack — drop it from there.
    const stack = pageStack.get(botId);
    if (stack) {
      const idx = stack.indexOf(errorPage);
      if (idx !== -1) stack.splice(idx, 1);
    }
  }
  // Close AFTER b.page no longer points at the error page, so
  // the page-close wiring does not read this as the working page
  // closing and pop the stack a second time.
  errorPage.close().catch(() => {});
}

// Dispatch a click with one bounded self-healing retry (W4). If
// the target node dies BEFORE any click is dispatched — Playwright
// raises "Element is not attached to the DOM" from its
// actionability/scroll stage, having sent nothing — re-ground the
// ref against the live DOM and dispatch once more. Any other
// failure (or a second failure) propagates: a click that may have
// been dispatched is NEVER retried (double-submit risk).
async function dispatchClick(botId, page, ref, firstEl) {
  let el = firstEl;
  let retried = false;
  for (let attempt = 0; attempt < 2; attempt++) {
    try {
      await el.scrollIntoViewIfNeeded({ timeout: 5000 });
      await el.click({ timeout: 10_000 });
      return { retried };
    } catch (e) {
      const detached = /not attached to the DOM/i.test(String(e));
      if (!detached || attempt === 1) throw e;
      const again = await resolveRef(botId, page, ref);
      el = again.el;
      retried = true;
    }
  }
  return { retried };
}

// Run a page action that may open a JS dialog. The action's own
// promise cannot settle while a dialog it triggered is unhandled
// (the page's JS is suspended), so poll for the pending-dialog
// state alongside it: dialog -> the caller returns the dialog
// stub and the action promise is left to complete quietly once
// the model resolves the dialog; settled -> propagate the outcome
// (but a dialog that arrived just as the action finished still
// wins — the page is blocked either way).
async function awaitActionOrDialog(botId, actionPromise) {
  actionPromise.catch(() => {});
  let settled = null;
  const tracked = actionPromise.then(
    () => {
      settled = "done";
    },
    (e) => {
      settled = { error: e };
    }
  );
  while (!settled) {
    const pend = pendingDialogs.get(botId);
    if (pend) return { dialog: pend.info };
    // Event-driven (phase 2, §4.2): the dialog wiring resolves
    // this waiter the moment a dialog is held — no 200ms poll
    // quantum on the action's completion. The waiter registration
    // and the pendingDialogs check above are in the same
    // synchronous stretch, so a dialog landing between them is
    // seen by the NEXT loop iteration's check after the race
    // resolves via `tracked` — and one landing after registration
    // notifies directly. The 1s backstop only guards a producer
    // path that ever forgets to notify.
    await Promise.race([
      tracked,
      new Promise((resolve) => {
        addWaiter(dialogWaiters, botId, resolve);
        setTimeout(() => {
          const set = dialogWaiters.get(botId);
          if (set) set.delete(resolve);
          resolve();
        }, 1_000).unref();
      }),
    ]);
  }
  if (settled !== "done") throw settled.error;
  const pend = pendingDialogs.get(botId);
  if (pend) return { dialog: pend.info };
  return { done: true };
}

function assertNoPendingDialog(botId) {
  const pend = pendingDialogs.get(botId);
  if (pend) {
    throw new RpcError(
      -32014,
      "DIALOG_PENDING",
      `DIALOG_PENDING: a ${pend.info.type} dialog is waiting on this page (${JSON.stringify(pend.info.message.slice(0, 120))}) — the page cannot do anything until it is answered; resolve it with browser_dialog (accept or dismiss)`
    );
  }
}

// After a click, give a popup the click may have opened a brief
// window to surface + be adopted, so the returned snapshot is of
// the NEW page rather than the opener the model just left.
// Event-driven (phase 2, §4.2): the wait resolves on the context
// "page" event / the adoption notification instead of polling —
// a click that opens no popup pays only the short grace window
// (POPUP_GRACE_MS) for the event to fire, not the old fixed
// 200ms floor; a popup that does appear extends the wait to the
// same 600ms total the poll used, until adoption lands.
const POPUP_GRACE_MS = 100;
const POPUP_ADOPTION_WINDOW_MS = 600;
async function waitForPopupAdoption(botId, context, pagesBefore) {
  if (pendingTabNotes.has(botId)) return;
  const started = Date.now();
  const appeared = await new Promise((resolve) => {
    let done = false;
    const finish = (v) => {
      if (done) return;
      done = true;
      context.off("page", onPage);
      resolve(v);
    };
    const onPage = () => finish(true);
    context.on("page", onPage);
    addWaiter(popupWaiters, botId, () => finish(true));
    setTimeout(
      () => finish(context.pages().length > pagesBefore),
      POPUP_GRACE_MS
    ).unref();
  });
  if (pendingTabNotes.has(botId)) return;
  if (!appeared && context.pages().length <= pagesBefore) return;
  const remaining = POPUP_ADOPTION_WINDOW_MS - (Date.now() - started);
  if (remaining <= 0) return;
  await new Promise((resolve) => {
    addWaiter(popupWaiters, botId, resolve);
    setTimeout(resolve, remaining).unref();
  });
}

async function ensureBotPage(botId) {
  const b = await ensureBot(botId);
  if (pageOpen(b)) {
    b.usedAt = Date.now();
    return b;
  }
  // Opening a page makes this bot hot: enforce the hot cap first by
  // cooling the LRU other hot bots to warm.
  while (countWhere((x) => pageOpen(x)) >= CAPS.hot) {
    const victim = lruVictim(botId, { hotOnly: true });
    if (!victim) break;
    await coolToWarm(victim);
  }
  // A persistent context is born with one page already open; on the
  // FIRST page request after a launch, adopt that initial page
  // instead of opening a second one. Later page requests create a
  // fresh page (any other live page in the context is a popup the
  // site opened, not the bot's tracked page).
  if (b.freshLaunch) {
    b.freshLaunch = false;
    b.page = b.context.pages().find((p) => !p.isClosed()) || null;
  }
  if (!b.page) {
    b.page = await b.context.newPage();
  }
  // Downloads belong to the page: intercept every one for this bot
  // (policy check + save + record). The handler is fire-and-forget —
  // a download problem must never break the pool or the request that
  // happened to trigger it.
  const pageBotId = botId;
  b.page.on("download", (dl) => {
    void handleDownload(pageBotId, dl);
  });
  wirePage(botId, b, b.page);
  // The SSRF navigation guard must be live on this page before any
  // navigation is issued on it (the context "page" listener in
  // ensureBot started the same install for popup coverage; this
  // await is what orders it ahead of the first goto). Fail closed:
  // a page the guard cannot be installed on is dropped, not used.
  const ssrfStartedAt = TIMING ? performance.now() : 0;
  try {
    await installSsrfGuard(b, b.page);
    if (TIMING) tlog("page.ssrf_guard_install", ssrfStartedAt, `bot=${botId}`);
  } catch (e) {
    const dead = b.page;
    b.page = null;
    try {
      await dead.close();
    } catch {}
    throw internal(
      `could not install SSRF navigation guard: ${String(e).slice(0, 300)}`
    );
  }
  b.cdp = null;
  b.cdpPage = null;
  b.viewing = false;
  b.usedAt = Date.now();
  return b;
}

function botHasHistory(botId) {
  return (
    bots.has(botId) ||
    lastUrls.has(botId) ||
    fs.existsSync(stateFile(botId)) ||
    // A persistent profile with no derived snapshot yet (the
    // sidecar was hard-killed before the first save landed) is
    // still this bot's history — its logins live in the profile.
    fs.existsSync(persistentProfileDir(botId)) ||
    persistedLastUrl(botId) !== null
  );
}

// The page for snapshot/click/type. A bot with history but no live
// page is rehydrated: context restored from its saved state, page
// reopened at its last URL. A bot that never opened anything is an
// honest NO_PAGE (the wave-4 semantics).
async function botPageForRead(botId) {
  const live = liveBot(botId);
  if (live && pageOpen(live)) return live;
  if (!botHasHistory(botId)) {
    throw new RpcError(
      -32004,
      "NO_PAGE",
      `bot "${botId}" has no page open — call browser_open first`
    );
  }
  const b = await ensureBotPage(botId);
  const url = lastUrls.get(botId);
  if (url) {
    try {
      // Through the SSRF-guarded goto like `open` (the rehydration
      // URL gets the same one-shot entry exemption); a block raised
      // here lands in the same catch-all as any other rehydration
      // failure and is swallowed by design — the snapshot will
      // honestly show wherever the fresh page actually is.
      await gotoWithSsrfGuard(b, url, { waitUntil: "domcontentloaded", timeout: NAV_TIMEOUT_MS });
    } catch (e) {
      // The last page may be gone; the snapshot will honestly show
      // wherever the fresh page actually is. A failed seed/restore
      // navigation is logged and swallowed — never fatal to the
      // read that triggered the rehydration.
      console.error(
        `browser: restore navigation for bot "${botId}" to ${url} failed (${String(e).slice(0, 200)}); continuing with the fresh page`
      );
    }
    await settle(botId, b.page);
  }
  b.usedAt = Date.now();
  return b;
}

function coldBotIds() {
  return scanColdBots().map((c) => c.bot_id);
}

// One disk scan of the cold (on-disk profile, not live) bots,
// shared by coldBotIds() and the status payload's cold_details.
// Each entry carries the bot's profile dir so detail readers do
// not re-derive the (possibly sanitized) path.
function scanColdBots() {
  const out = [];
  const seen = new Set();
  const checkDir = (baseDir, d) => {
    const dir = path.join(baseDir, d, "browser");
    // A bot is cold-with-a-profile when either artifact exists: the
    // persistent profile dir (the real state) or the derived
    // snapshot (covers pre-migration profiles not yet relaunched).
    if (
      !fs.existsSync(path.join(dir, "storage-state.json")) &&
      !fs.existsSync(path.join(dir, "profile"))
    ) {
      return;
    }
    let id = d;
    try {
      const meta = JSON.parse(fs.readFileSync(path.join(dir, "profile.json"), "utf8"));
      if (meta && typeof meta.bot_id === "string") id = meta.bot_id;
    } catch {}
    if (!bots.has(id) && !seen.has(id)) {
      // Dedupe by real bot id: a pre-namespace-migration orphan dir
      // and its .sanitized successor describe the same bot.
      seen.add(id);
      out.push({ bot_id: id, dir });
    }
  };
  let dirs = [];
  try {
    dirs = fs.readdirSync(path.join(diasHome(), "bots"));
  } catch {
    return out;
  }
  for (const d of dirs) {
    if (d === ".sanitized") continue;
    checkDir(path.join(diasHome(), "bots"), d);
  }
  // Sanitised ids live under bots/.sanitized/ (see botDir).
  try {
    const sub = fs.readdirSync(path.join(diasHome(), "bots", ".sanitized"));
    for (const d of sub) checkDir(path.join(diasHome(), "bots", ".sanitized"), d);
  } catch {}
  return out;
}

// Per-cold-bot detail for status: the persisted last URL (from
// profile.json, same record persistedLastUrl reads — http(s) only)
// and when the saved session was last written (storage-state.json
// mtime, falling back to the persistent profile dir's mtime when no
// snapshot exists yet; null when neither can be stat'ed). Pure disk
// reads; a bot whose profile.json is missing/malformed simply has
// no last_url.
function coldBotDetails() {
  return scanColdBots().map(({ bot_id, dir }) => {
    let last_url = null;
    try {
      const meta = JSON.parse(
        fs.readFileSync(path.join(dir, "profile.json"), "utf8")
      );
      if (
        meta &&
        typeof meta.last_url === "string" &&
        /^https?:\/\//i.test(meta.last_url)
      ) {
        last_url = meta.last_url;
      }
    } catch {}
    let last_active_ms = null;
    try {
      last_active_ms = fs.statSync(path.join(dir, "storage-state.json")).mtimeMs;
    } catch {
      try {
        last_active_ms = fs.statSync(path.join(dir, "profile")).mtimeMs;
      } catch {}
    }
    return { bot_id, last_url, last_active_ms };
  });
}

// ---------------------------------------------------------------------------
// Shard recycling (the watchdog's hands). A shard is PROTECTED while
// any of its bots is being driven by a human (control held) or
// watched (active view): recycling would yank the browser out from
// under them, so such shards are skipped entirely.
// ---------------------------------------------------------------------------
function shardProtection(shard) {
  for (const botId of shard.botIds) {
    if (controlHeld.get(botId)) return "control";
    const b = bots.get(botId);
    if (b && b.viewing) return "view";
  }
  return null;
}

async function recycleShard(shard, reason) {
  // Every bot on the shard is cooled to disk first (same state save
  // as cooling), so each reopens lazily on its next use with profile
  // + last URL intact: a recycle is invisible except a page reload.
  // (A shard now serves exactly one bot, but the loop keeps the
  // historical shape.)
  for (const botId of [...shard.botIds]) {
    const b = bots.get(botId);
    if (!b) {
      shard.botIds.delete(botId);
      continue;
    }
    try {
      await stopViewQuiet(b);
      if (pageOpen(b)) {
        const url = safeUrl(b.page);
        if (url && /^https?:\/\//i.test(url)) noteLastUrl(botId, url);
      }
      await saveBotState(botId);
    } catch {}
    const timer = saveTimers.get(botId);
    if (timer) {
      clearTimeout(timer);
      saveTimers.delete(botId);
    }
    bots.delete(botId);
    shard.botIds.delete(botId);
    dropContextBoundState(botId);
  }
  await destroyShard(shard);
  recycleStats.total += 1;
  recycleStats.last_at_ms = Date.now();
  recycleStats.last_reason = reason;
  console.error(
    `browser: recycled shard (pid ${shard.pid}) — ${reason}; pool recycles=${recycleStats.total}`
  );
}

// One watchdog pass: measure every shard's tree RSS from ONE
// process-table read, then recycle at most one shard per the pure
// planRecycle decision. No table (unsupported platform / read
// failure) -> inert, and status keeps reporting rss_mb: null.
async function runWatchdog() {
  if (!shards.length) return;
  const table = await readProcessTable();
  if (!table) return;
  const now = Date.now();
  let poolRss = 0;
  let measured = false;
  const infos = shards.map((s) => {
    if (!s.pid) {
      // The post-launch discovery may have missed (slow process
      // table under load); retry here so measurement can begin.
      const pid = findProfileRootPid(table, s.userDataDir);
      if (pid) {
        s.pid = pid;
        liveBrowserPids.add(pid);
      }
    }
    s.rssMb = s.pid ? subtreeRssMb(table, s.pid) : null;
    if (s.rssMb != null) {
      poolRss += s.rssMb;
      measured = true;
    }
    let hotCount = 0;
    for (const botId of s.botIds) {
      const b = bots.get(botId);
      if (b && pageOpen(b)) hotCount += 1;
    }
    return {
      shard: s,
      rssMb: s.rssMb,
      ageMs: now - s.startedAt,
      hotCount,
      botCount: s.botIds.size,
      botIds: [...s.botIds],
      allowanceMb: shardAllowanceMb(s.botIds, shardCapOverrides, SHARD_RSS_CAP_MB),
      protected: Boolean(shardProtection(s)),
    };
  });
  lastPoolRssMb = measured ? Math.round(poolRss * 10) / 10 : null;
  const plan = planRecycle(infos, {
    shardCapMb: SHARD_RSS_CAP_MB,
    poolBudgetMb: POOL_RSS_BUDGET_MB,
    maxAgeMs: SHARD_MAX_AGE_MS,
  });
  if (plan) await recycleShard(plan.info.shard, plan.reason);
}

async function teardownWedgedBot(botId) {
  const b = bots.get(botId);
  if (!b) return;
  const shard = b.shard;
  const timer = saveTimers.get(botId);
  if (timer) {
    clearTimeout(timer);
    saveTimers.delete(botId);
  }
  // Save BEFORE teardown, through the same saveBotState path as a
  // normal close: a wedged call must not cost the bot its latest
  // login state. Bounded by the same 3s deadline as the context
  // close below, and best-effort — a failed or timed-out save never
  // blocks the teardown.
  try {
    await withDeadline(saveBotState(botId), 3_000, "wedged saveBotState()", "OP_TIMEOUT");
  } catch {}
  // Synchronously (before any await) detach the bot from live state.
  bots.delete(botId);
  if (shard) shard.botIds.delete(botId);
  dropContextBoundState(botId);
  // The abandoned handler may still settle later; its result is
  // dropped by the answered flag in handleLine. Once this teardown
  // has closed the context, the handler's page handles are dead. An
  // operation that outlives even these deadlines can still land —
  // that residual is inherent to uncancellable promises and is
  // bounded by Playwright's own per-action timeouts.
  try {
    try {
      await withDeadline(b.context.close(), 3_000, "wedged context.close()", "OP_TIMEOUT");
    } catch {
      try {
        await withDeadline(destroyShard(shard), 3_000, "destroyShard()", "OP_TIMEOUT");
      } catch {}
      if (shard && shard.pid && processAlive(shard.pid)) {
        await killProcessTree(shard.pid);
      }
      return;
    }
    try {
      await maybeCloseShard(shard);
    } catch {}
  } catch {}
}

async function closeAll() {
  for (const botId of [...bots.keys()]) {
    try {
      await coolToCold(botId);
    } catch {}
  }
  for (const s of [...shards]) {
    try {
      await destroyShard(s);
    } catch {}
  }
  shards.length = 0;
  if (sharedRelay) {
    try {
      sharedRelay.close();
    } catch {}
    sharedRelay = null;
  }
}

// Periodic sweep: idle bots step down a tier. Both thresholds are
// measured from last use, so a long-idle hot bot can go straight to
// cold in one pass.
async function runSweep() {
  const now = Date.now();
  for (const [botId, b] of [...bots]) {
    // A bot being watched is in use, however old its last bot-side
    // action is: never cool it out from under a viewer. (This also
    // keeps the view fast lane safe during a sweep — see
    // FAST_LANE_SAFE_LABELS.)
    if (b.viewing) continue;
    const idle = now - b.usedAt;
    if (idle >= WARM_IDLE_MS) {
      await coolToCold(botId);
    } else if (idle >= HOT_IDLE_MS && pageOpen(b)) {
      await coolToWarm(botId);
    }
  }
  // Measurement + recycling run after tier transitions, so the
  // watchdog sees (and its totals reflect) the post-cooling pool.
  await runWatchdog();
}

// ---------------------------------------------------------------------------
// Snapshot: collect visible interactive elements with stable refs and
// stash the live handles page-side on window.__diasRefs.
// Runs inside the page (serialized by Playwright, which passes ONE
// argument — hence the single options object).
// ---------------------------------------------------------------------------
// In-page snapshot collector — runs inside ONE frame's window via
// frame.evaluate (self-contained: no closure over sidecar state).
// Walks the frame's document AND every open shadow root recursively
// (web-component UIs were invisible before: querySelectorAll does
// not pierce shadow trees; CLOSED shadow roots stay unreachable —
// el.shadowRoot is null for them — and are honestly skipped).
// Returns public element descriptors plus the internal fields
// takeSnapshot needs (name for the ref fingerprint, in_shadow);
// refs are assigned from refOffset so the merged cross-frame
// numbering stays sequential, and the frame's own nodes are stored
// in that frame's window.__diasRefs under their global ref.
function collectInPage({ maxText, maxElements, maxOptions, refOffset, wantText }) {
  const result = {
    title: "",
    url: location.href,
    text: "",
    elements: [],
    hit_cap: false,
  };
  if (wantText) result.title = document.title || "";
  const selector =
    'a, button, input, textarea, select, [role="button"], ' +
    '[contenteditable="true"], [contenteditable=""]';
  const refs = {};
  let n = 0;
  function* walk(root, inShadow) {
    const all = root.querySelectorAll("*");
    for (const el of all) {
      if (el.matches(selector)) yield { el, inShadow };
      if (el.shadowRoot) yield* walk(el.shadowRoot, true);
    }
  }
  for (const { el, inShadow } of walk(document, false)) {
    const rect = el.getBoundingClientRect();
    const cs = getComputedStyle(el);
    if (
      rect.width <= 0 ||
      rect.height <= 0 ||
      cs.visibility === "hidden" ||
      cs.display === "none"
    ) {
      continue;
    }
    n += 1;
    if (n > maxElements) {
      result.hit_cap = true;
      break;
    }
    const ref = "e" + (refOffset + n);
    refs[ref] = el;
    const tag = el.tagName.toLowerCase();
    const item = { ref, tag };
    const type = el.getAttribute("type");
    if (type) item.type = type;
    const role = el.getAttribute("role");
    if (role) item.role = role;
    const name = el.getAttribute("name");
    if (name) item.name = name;
    let label = "";
    if (tag === "input" || tag === "textarea" || tag === "select") {
      label =
        el.getAttribute("aria-label") ||
        el.getAttribute("placeholder") ||
        el.getAttribute("name") ||
        "";
      const v = el.value;
      // A password field's value is a credential (it may have been
      // filled from the vault by fill_login): it is NEVER surfaced in
      // a snapshot. Other fields keep their value — forms need it.
      // The password test is the canonical one — the same rule
      // fieldClassInPage applies: the node's LIVE `type` property,
      // lowercased. The attribute read above (`type`) is NOT a safe
      // test: it preserves the author's casing, so a field authored
      // type="PASSWORD" would compare !== "password" and leak its
      // filled value here in cleartext (Phase-5 review N1).
      const isPassword =
        tag === "input" && String(el.type || "").toLowerCase() === "password";
      if (typeof v === "string" && v && !isPassword) {
        item.value = v.slice(0, 200);
      }
      if (tag === "select") {
        // A select is useless to the caller without its options:
        // surface the labels (capped) and which one is selected, so
        // a `type` call can name the option it wants first try.
        const opts = Array.from(el.options || []);
        item.options = opts
          .slice(0, maxOptions)
          .map((o) => (o.textContent || "").trim());
        if (opts.length > maxOptions) item.options_truncated = true;
        const sel = el.selectedOptions && el.selectedOptions[0];
        if (sel) item.selected_label = (sel.textContent || "").trim();
      }
    } else {
      label = (el.innerText || el.textContent || "")
        .trim()
        .replace(/\s+/g, " ")
        .slice(0, 120);
      if (!label) label = el.getAttribute("aria-label") || "";
    }
    if (label) item.label = label;
    // aria-label that DIFFERS from the visible label is real
    // distinguishing data (three "Xoá" buttons whose aria-labels
    // name different rows): keep it as its own field so the ref
    // fingerprint can tell such elements apart. When it equals the
    // label (or is absent) it adds nothing and is omitted, so
    // snapshots do not grow for ordinary elements.
    const ariaLabel = el.getAttribute("aria-label") || "";
    if (ariaLabel && ariaLabel !== label) item.aria_label = ariaLabel.slice(0, 200);
    const href = el.getAttribute && el.getAttribute("href");
    if (href) item.href = href.slice(0, 300);
    if (el.disabled) item.disabled = true;
    // Checkbox/radio state is part of the page's visible state (a
    // toggle changes no label or text) — the model needs it, and
    // the change diff's strict key uses it.
    if (tag === "input" && (type === "checkbox" || type === "radio")) {
      item.checked = Boolean(el.checked);
    }
    if (inShadow) item.in_shadow = true;
    result.elements.push(item);
  }
  // Snapshot economy (W2): innerText repeats every interactive
  // element's label (nav lists are the extreme case — on a
  // link-heavy page they consumed most of the text cap and
  // truncated the actual prose behind them). The labels already
  // reach the model in `elements`, so drop text LINES that are
  // verbatim one collected label; prose lines (which never equal
  // a label exactly) are untouched.
  const labelSet = new Set();
  for (const item of result.elements) {
    if (item.label && item.label.length >= 3) labelSet.add(item.label);
  }
  const bodyText = (document.body && document.body.innerText) || "";
  // Head+tail cut (phase 2, §4.3): the old head-only cut hid the
  // END of the page entirely — footers, totals and submit rows
  // live there. Same character budget: ~3/4 head + ~1/4 tail with
  // an explicit elision marker between them, so the model can
  // see both ends and knows the middle is missing.
  const TRUNC_MARKER = "\n…[text truncated]…\n";
  function cutText(t) {
    if (t.length <= maxText) return t;
    const headLen = Math.floor(maxText * 0.75);
    const tailLen = maxText - headLen - TRUNC_MARKER.length;
    return t.slice(0, headLen) + TRUNC_MARKER + t.slice(t.length - tailLen);
  }
  result.text =
    labelSet.size === 0
      ? cutText(bodyText)
      : cutText(
          bodyText
            .split("\n")
            .filter((line) => !labelSet.has(line.trim()))
            .join("\n")
        );
  window.__diasRefs = refs;
  return result;
}

// In-page fingerprint search — the re-grounding half of W1. Runs in
// one frame's window; re-derives the SAME identity fields the
// collector captured (keep the two derivations in step — this is
// the fieldClassInPage/collectInPage label rule, applied to a
// candidate node) and returns how many live elements match the
// fingerprint EXACTLY. The caller fetches the node itself with a
// second evaluateHandle pass when the count is exactly one.
function countFingerprintMatchesInPage(fp) {
  const selector =
    'a, button, input, textarea, select, [role="button"], ' +
    '[contenteditable="true"], [contenteditable=""]';
  function fingerprintOf(el) {
    const tag = el.tagName.toLowerCase();
    const out = { tag };
    const type = el.getAttribute("type");
    if (type) out.type = type;
    const role = el.getAttribute("role");
    if (role) out.role = role;
    const name = el.getAttribute("name");
    if (name) out.name = name;
    let label = "";
    if (tag === "input" || tag === "textarea" || tag === "select") {
      label =
        el.getAttribute("aria-label") ||
        el.getAttribute("placeholder") ||
        el.getAttribute("name") ||
        "";
    } else {
      label = (el.innerText || el.textContent || "")
        .trim()
        .replace(/\s+/g, " ")
        .slice(0, 120);
      if (!label) label = el.getAttribute("aria-label") || "";
    }
    if (label) out.label = label;
    const ariaLabel = el.getAttribute("aria-label") || "";
    if (ariaLabel && ariaLabel !== label) out.aria_label = ariaLabel.slice(0, 200);
    const href = el.getAttribute && el.getAttribute("href");
    if (href) out.href = href.slice(0, 300);
    return out;
  }
  function same(a, b) {
    const keys = ["tag", "type", "role", "name", "label", "aria_label", "href"];
    return keys.every((k) => (a[k] || null) === (b[k] || null));
  }
  function* walk(root) {
    const all = root.querySelectorAll("*");
    for (const el of all) {
      if (el.matches(selector)) yield el;
      if (el.shadowRoot) yield* walk(el.shadowRoot);
    }
  }
  let count = 0;
  for (const el of walk(document)) {
    const rect = el.getBoundingClientRect();
    const cs = getComputedStyle(el);
    if (
      rect.width <= 0 ||
      rect.height <= 0 ||
      cs.visibility === "hidden" ||
      cs.display === "none"
    ) {
      continue;
    }
    if (same(fingerprintOf(el), fp)) count += 1;
  }
  return count;
}

// Companion to countFingerprintMatchesInPage: returns THE matching
// node (the caller guarantees the count was exactly one) and stores
// it page-side under the ref it is being re-grounded for.
function fetchFingerprintMatchInPage({ fp, ref }) {
  const selector =
    'a, button, input, textarea, select, [role="button"], ' +
    '[contenteditable="true"], [contenteditable=""]';
  function fingerprintOf(el) {
    const tag = el.tagName.toLowerCase();
    const out = { tag };
    const type = el.getAttribute("type");
    if (type) out.type = type;
    const role = el.getAttribute("role");
    if (role) out.role = role;
    const name = el.getAttribute("name");
    if (name) out.name = name;
    let label = "";
    if (tag === "input" || tag === "textarea" || tag === "select") {
      label =
        el.getAttribute("aria-label") ||
        el.getAttribute("placeholder") ||
        el.getAttribute("name") ||
        "";
    } else {
      label = (el.innerText || el.textContent || "")
        .trim()
        .replace(/\s+/g, " ")
        .slice(0, 120);
      if (!label) label = el.getAttribute("aria-label") || "";
    }
    if (label) out.label = label;
    const ariaLabel = el.getAttribute("aria-label") || "";
    if (ariaLabel && ariaLabel !== label) out.aria_label = ariaLabel.slice(0, 200);
    const href = el.getAttribute && el.getAttribute("href");
    if (href) out.href = href.slice(0, 300);
    return out;
  }
  function same(a, b) {
    const keys = ["tag", "type", "role", "name", "label", "aria_label", "href"];
    return keys.every((k) => (a[k] || null) === (b[k] || null));
  }
  function* walk(root) {
    const all = root.querySelectorAll("*");
    for (const el of all) {
      if (el.matches(selector)) yield el;
      if (el.shadowRoot) yield* walk(el.shadowRoot);
    }
  }
  for (const el of walk(document)) {
    const rect = el.getBoundingClientRect();
    const cs = getComputedStyle(el);
    if (
      rect.width <= 0 ||
      rect.height <= 0 ||
      cs.visibility === "hidden" ||
      cs.display === "none"
    ) {
      continue;
    }
    if (same(fingerprintOf(el), fp)) {
      if (!window.__diasRefs) window.__diasRefs = {};
      window.__diasRefs[ref] = el;
      return el;
    }
  }
  return null;
}

const MAX_SNAPSHOT_FRAMES = 20;

async function takeSnapshotInner(botId, page) {
  const snapStartedAt = TIMING ? performance.now() : 0;
  // A page blocked by a JS dialog cannot be evaluated — the honest
  // snapshot of it IS the dialog.
  if (pendingDialogs.has(botId)) return dialogStubSnapshot(botId, page);
  const frames = page.frames().slice(0, MAX_SNAPSHOT_FRAMES);
  const registry = new Map();
  const elements = [];
  let title = "";
  let url = page.url();
  let text = "";
  let offset = 0;
  let truncated = page.frames().length > frames.length;
  for (const frame of frames) {
    const isMain = frame === page.mainFrame();
    if (offset >= MAX_ELEMENTS) {
      truncated = true;
      break;
    }
    let part;
    try {
      part = await withDeadline(
        frame.evaluate(collectInPage, {
          maxText: MAX_TEXT_CHARS,
          maxElements: MAX_ELEMENTS - offset,
          maxOptions: MAX_SNAPSHOT_OPTIONS,
          refOffset: offset,
          wantText: isMain,
        }),
        OP_TIMEOUT_MS,
        "snapshot evaluate()",
        "OP_TIMEOUT"
      );
    } catch (e) {
      // The main frame failing is a real snapshot failure; a child
      // frame that detached (or refuses evaluation) mid-walk simply
      // contributes nothing this time.
      if (isMain) throw e;
      continue;
    }
    const frameLabel = isMain ? null : frame.name() || frame.url() || "frame";
    if (isMain) {
      title = part.title;
      text = part.text;
      if (part.url) url = part.url;
    } else if (part.text && part.text.trim()) {
      // A child frame's text is the only way the model can verify
      // outcomes inside the frame (its status lines never reach the
      // main document's innerText). Appended, labeled, tightly
      // capped; frames with no text add nothing.
      text += `\n[frame: ${String(frameLabel).slice(0, 120)}]\n${part.text.slice(0, 2000)}`;
    }
    for (const raw of part.elements) {
      const fingerprint = { tag: raw.tag };
      if (raw.type) fingerprint.type = raw.type;
      if (raw.role) fingerprint.role = raw.role;
      if (raw.name) fingerprint.name = raw.name;
      if (raw.label) fingerprint.label = raw.label;
      if (raw.aria_label) fingerprint.aria_label = raw.aria_label;
      if (raw.href) fingerprint.href = raw.href;
      registry.set(raw.ref, { frame, fingerprint });
      const item = { ...raw };
      delete item.name;
      if (raw.in_shadow) {
        item.shadow = true;
        delete item.in_shadow;
      }
      if (frameLabel) item.frame = String(frameLabel).slice(0, 120);
      elements.push(item);
    }
    offset += part.elements.length;
    if (part.hit_cap) truncated = true;
  }
  const snap = { title, url, text, elements };
  const tabNote = pendingTabNotes.get(botId);
  if (tabNote) {
    pendingTabNotes.delete(botId);
    snap.new_tab = {
      url: tabNote.url || url,
      note: "the last action opened a new tab; it is now the working page and this snapshot is of it — browser_close_tab returns to the previous page",
    };
  }
  const stack = pageStack.get(botId);
  if (stack && stack.length) snap.tabs_open = stack.length + 1;
  if (TIMING) tlog("nav.snapshot", snapStartedAt, `bot=${botId}`);
  // D3: this snapshot's refs are issued at the bot's current
  // perception epoch (see perceptionGen above).
  perceptionIssuedGen.set(botId, currentPerceptionGen(botId));
  refRegistry.set(botId, registry);
  snap.element_count = elements.length;
  if (truncated) snap.elements_truncated = true;
  snap.bot_id = botId;
  // Baseline for the next action's `change` summary (see W1 notes
  // at refRegistry): url/title/text + loose and strict element-key
  // multisets.
  snapBaseline.set(botId, {
    url,
    title,
    text,
    keys: keyMultiset(elements, elementKeyOf),
    strictKeys: keyMultiset(elements, elementStrictKeyOf),
  });
  if (url && /^https?:\/\//i.test(url)) noteLastUrl(botId, url);
  return snap;
}

// Q4: the per-frame 15s bound did not bound the WHOLE snapshot —
// 15s x up to 20 frames could still reach the 75s outer deadline
// for what the model experiences as "one look". The 30s snapshot
// watchdog bounds the entire walk. Residual (same class as the
// outer deadline): the losing inner walk is not cancelled, so if it
// finishes late it can still overwrite the baseline/registry with a
// stale snapshot — see the CALL_TIMEOUT note at withDeadline.
async function takeSnapshot(botId, page) {
  try {
    return await withDeadline(
      takeSnapshotInner(botId, page),
      SNAPSHOT_TIMEOUT_MS,
      "snapshot",
      "ACTION_TIMEOUT"
    );
  } catch (e) {
    if (e instanceof RpcError && e.dataCode === "ACTION_TIMEOUT") {
      throw new RpcError(
        -32021,
        "ACTION_TIMEOUT",
        `ACTION_TIMEOUT: taking the page snapshot timed out after ${SNAPSHOT_TIMEOUT_MS}ms — the page may still be loading; use browser_wait, then retry`
      );
    }
    throw e;
  }
}

// Structural page signature for the DOM-quiet settle: a cheap
// in-page read of what would change a snapshot's element list —
// URL, readyState, total element count, body child count. Text-only
// churn ( ticking clocks, counters) does not move it, so live pages
// are not waited on forever.
function structureSignatureInPage() {
  return [
    location.href,
    document.readyState,
    document.querySelectorAll("*").length,
    document.body ? document.body.childElementCount : 0,
  ].join("|");
}

const SETTLE_QUIET_MS = 500;
const SETTLE_CAP_MS = 4_000;
const SETTLE_POLL_MS = 150;
// Phase-2 adaptive settle: a page that is ALREADY fully loaded
// (readyState "complete") and whose structure stays identical
// across confirmation samples spanning SETTLE_FAST_WINDOW_MS has
// demonstrably finished rendering — charging it the full 500ms
// quiet window on top was a ~650ms floor on every action
// (phase-1 §4.1: ~67% of the standard task). The window is sized
// to catch the common async-render-after-action delay (the
// actions suite's fixture renders 400ms after a click): any
// movement inside the window drops the page back to the classic
// quiet rule below, unchanged.
const SETTLE_FAST_WINDOW_MS = 450;

// Wait until the page's STRUCTURE is quiet (no element-count /
// navigation change for SETTLE_QUIET_MS), capped at SETTLE_CAP_MS.
// Adaptive fast path (phase 2): a page already at
// readyState=complete whose signature is unchanged at the first
// confirmation poll settles immediately — the condition being
// waited on (structure stable on a finished document) is already
// proven, so the full quiet window would be a fixed tax, not a
// check.
// Replaces the old fixed 250ms pause: content that renders after
// load (SPA fetches, async results) is now IN the snapshot the
// action returns, instead of costing the model extra poll
// snapshots. Deliberately NOT networkidle: long-poll/analytics
// pages never go network-quiet (Stagehand's documented caution),
// while structural quiet is achievable by every page that has
// actually finished rendering.
async function waitForDomQuiet(page) {
  const deadline = Date.now() + SETTLE_CAP_MS;
  let last = null;
  try {
    // §4.5: each signature read carries its own sub-deadline — a
    // wedged evaluate must not freeze the loop past SETTLE_CAP_MS
    // (the catch below treats a timeout like any other read
    // failure: settle simply ends).
    last = await withDeadline(
      page.evaluate(structureSignatureInPage),
      SETTLE_EVAL_TIMEOUT_MS,
      "settle signature evaluate",
      "OP_TIMEOUT"
    );
  } catch {
    return; // mid-navigation or closed: nothing meaningful to await
  }
  let stableSince = Date.now();
  // Fast path: confirmation samples across the fast window. The
  // signature carries readyState as its second field; only a
  // "complete" page whose structure is identical at EVERY sample
  // in the window settles here. Any movement (or a still-loading
  // page) falls through to the classic loop below, whose samples
  // continue seamlessly from these.
  let fastElapsed = 0;
  let fastStable = true;
  while (fastElapsed < SETTLE_FAST_WINDOW_MS) {
    await sleepMs(SETTLE_POLL_MS);
    fastElapsed += SETTLE_POLL_MS;
    let sig = null;
    try {
      sig = await withDeadline(
        page.evaluate(structureSignatureInPage),
        SETTLE_EVAL_TIMEOUT_MS,
        "settle signature evaluate",
        "OP_TIMEOUT"
      );
    } catch {
      return;
    }
    if (sig !== last) {
      last = sig;
      stableSince = Date.now();
      fastStable = false;
      break;
    }
  }
  if (fastStable && last.split("|")[1] === "complete") {
    return;
  }
  while (Date.now() < deadline) {
    await sleepMs(SETTLE_POLL_MS);
    let sig = null;
    try {
      sig = await withDeadline(
        page.evaluate(structureSignatureInPage),
        SETTLE_EVAL_TIMEOUT_MS,
        "settle signature evaluate",
        "OP_TIMEOUT"
      );
    } catch {
      return;
    }
    if (sig !== last) {
      last = sig;
      stableSince = Date.now();
    } else if (Date.now() - stableSince >= SETTLE_QUIET_MS) {
      return;
    }
  }
}

async function settle(botId, p) {
  // Give navigations / client-side renders a moment to land after
  // an action before the snapshot is taken.
  const settleStartedAt = TIMING ? performance.now() : 0;
  try {
    await p.waitForLoadState("domcontentloaded", { timeout: 3000 });
  } catch {}
  // While a JS dialog is open the page's JS is suspended and
  // evaluate() would hang — the dialog flow owns the page until
  // the model resolves it.
  if (!pendingDialogs.has(botId)) {
    await waitForDomQuiet(p);
  }
  if (TIMING) tlog("nav.settle", settleStartedAt, "");
}

// Phase 5 — the field-class rules (DESIGN-SIGNAL §3), single source
// of truth. Runs INSIDE the page against the LIVE node a ref resolved
// to (passed by ElementHandle.evaluate, so it must stay
// self-contained — no closure over sidecar state):
//   class "password" <=> the node is an <input> whose LIVE `type`
//     property, lowercased, is "password" (this covers
//     autocomplete=current-password / new-password — both are
//     type=password in the DOM). Everything else — text/tel/number
//     (including autocomplete=one-time-code OTP fields), <select>,
//     <textarea>, contenteditable — is "other". A field toggled to
//     type="text" by a show-password control is "other" at fill
//     time: classification follows the live DOM type.
//   form_has_password <=> the node's owning <form> contains any
//     input whose live type is "password" (the unknown-case
//     tiebreaker for core's gate).
// Payments-only extension (2026-11-07): the same read also reports
// the facts core's payment-submit classification needs —
//   form_has_card_fields <=> the owning <form> contains a
//     payment-card input (autocomplete cc-* or a card-ish name/id);
//   label <=> the node's snapshot label (the same derivation
//     collectInPage uses: innerText for elements, aria-label /
//     placeholder / name / value for inputs);
//   is_submit_control <=> a <button> with no type or type=submit,
//     or an <input type=submit|image>.
function fieldClassInPage(node) {
  let formHasPassword = false;
  let formHasCardFields = false;
  try {
    const form = node && node.form ? node.form : null;
    if (form) {
      const inputs = form.querySelectorAll("input");
      for (const inp of inputs) {
        if (String(inp.type || "").toLowerCase() === "password") {
          formHasPassword = true;
        }
        const ac = String(inp.getAttribute("autocomplete") || "").toLowerCase();
        if (ac.startsWith("cc-")) {
          formHasCardFields = true;
        } else {
          const ident = `${inp.getAttribute("name") || ""} ${inp.getAttribute("id") || ""}`.toLowerCase();
          if (/cardnumber|creditcard|(^|[-_\s])(cc|card|credit)([-_\s]|$)/.test(ident)) {
            formHasCardFields = true;
          }
        }
        if (formHasPassword && formHasCardFields) break;
      }
    }
  } catch {}
  let cls = "other";
  try {
    if (
      node &&
      node.tagName &&
      node.tagName.toLowerCase() === "input" &&
      String(node.type || "").toLowerCase() === "password"
    ) {
      cls = "password";
    }
  } catch {}
  let label = null;
  let isSubmit = false;
  try {
    if (node && node.tagName) {
      const tag = node.tagName.toLowerCase();
      const typeAttr = String(node.getAttribute("type") || "").toLowerCase();
      if (tag === "button") {
        isSubmit = typeAttr === "" || typeAttr === "submit";
      } else if (tag === "input") {
        isSubmit = typeAttr === "submit" || typeAttr === "image";
      }
      if (tag === "input" || tag === "textarea" || tag === "select") {
        label =
          node.getAttribute("aria-label") ||
          node.getAttribute("placeholder") ||
          node.getAttribute("name") ||
          (isSubmit ? node.getAttribute("value") : null) ||
          null;
      } else {
        label =
          (node.innerText || node.textContent || "")
            .trim()
            .replace(/\s+/g, " ")
            .slice(0, 120) ||
          node.getAttribute("aria-label") ||
          null;
      }
      if (label !== null && label !== undefined) {
        label = String(label).slice(0, 200);
        if (label === "") label = null;
      }
    }
  } catch {}
  return {
    class: cls,
    form_has_password: formHasPassword,
    form_has_card_fields: formHasCardFields,
    label,
    is_submit_control: isSubmit,
  };
}

// Phase 5 — the `type` handler's dispatch re-check (DESIGN-SIGNAL
// §1b): re-read the target's LIVE class after resolveRef and refuse
// a password field that carries no valid classify record, BEFORE
// any input is dispatched to it. This closes the probe->fill race
// (a page script or show-password toggle flipping a field's type
// after core's probe classified it "other").
async function assertTypeConsent(botId, el, ref, page) {
  const info = await el.evaluate(fieldClassInPage);
  if (
    info &&
    info.class === "password" &&
    !hasValidPasswordRecord(botId, ref, safeUrl(page))
  ) {
    throw new RpcError(
      -32008,
      "PASSWORD_CONSENT_REQUIRED",
      `PASSWORD_CONSENT_REQUIRED: ref "${ref}" is a password field, and no ` +
        "consent probe has authorized typing into it — the fill was refused " +
        "and no input was dispatched to the field"
    );
  }
}

// A node's identity fingerprint is derived IN-PAGE in three
// self-contained copies that must stay field-for-field in step:
// collectInPage (snapshot), countFingerprintMatchesInPage /
// fetchFingerprintMatchInPage (re-grounding), and the fast-path
// evaluate inside resolveRefInner below. (There used to be a
// fourth copy here on the Node side, fingerprintOfNodeInPage; the
// fast path called it from inside an el.evaluate callback, where
// Playwright serializes only the callback's own source — the
// reference was a ReferenceError in the page, silently swallowed,
// so the fast path NEVER ran. The Node-side copy is deleted: the
// fast path now carries its derivation inline, below.)
function sameFingerprint(a, b) {
  const keys = ["tag", "type", "role", "name", "label", "aria_label", "href"];
  return keys.every((k) => (a[k] || null) === (b[k] || null));
}

// Fast-path evaluate failures: a detached / navigated-away node is
// a NORMAL outcome (the page re-rendered; re-grounding decides what
// happens next) and is only noted under DIAS_BROWSER_TIMING. A
// programming error (ReferenceError / TypeError from the in-page
// code itself) must never be silent again — it is exactly how the
// broken fast path hid for multiple rounds — so it always logs.
function logFastPathFailure(ref, e) {
  const msg = String((e && e.message) || e).split("\n")[0].slice(0, 200);
  if (/ReferenceError|TypeError|is not defined|is not a function/i.test(msg)) {
    console.error(`browser: resolveRef fast-path programming error for ref "${ref}": ${msg}`);
  } else if (TIMING) {
    console.error(`[timing] resolveRef.fastpath_miss ref=${ref} ${msg}`);
  }
}

// Resolve a snapshot ref to a live element. Fast path: the node
// the snapshot stored page-side, verified live (connected + same
// fingerprint — a node the page kept but repurposed is NOT the
// element the model picked). Slow path: RE-GROUNDING — the stored
// node is gone (the page re-rendered), so search the ref's own
// frame for a live element with the exact snapshot fingerprint.
// Unique match -> act on it, flagged. Zero -> ELEMENT_GONE,
// several -> ELEMENT_AMBIGUOUS: never a guess.
async function resolveRefInner(botId, page, ref) {
  if (typeof ref !== "string" || !/^e\d+$/.test(ref)) {
    throw invalidParams(`ref must be a snapshot ref like "e3", got ${JSON.stringify(ref)}`);
  }
  const entry = (refRegistry.get(botId) || new Map()).get(ref);
  if (!entry) {
    throw new RpcError(
      -32002,
      "BAD_REF",
      // Q4 (F4): lead with the code word like the other resolveRef
      // errors — core drops data.code on the way to the model, and
      // the repeat ladder's escalation text is appended to this
      // message, so the code must be readable in the text itself.
      `BAD_REF: ref "${ref}" is not on the current page — take a fresh browser_snapshot first ` +
        "(refs change on every snapshot and navigation)"
    );
  }
  const { frame, fingerprint } = entry;
  if (!page.frames().includes(frame)) {
    throw new RpcError(
      -32010,
      "ELEMENT_GONE",
      `ELEMENT_GONE: ref "${ref}" (${fingerprint.label || fingerprint.tag}) lived in a frame that has closed or navigated away — take a fresh browser_snapshot`
    );
  }
  try {
    const handle = await frame.evaluateHandle(
      (r) => (window.__diasRefs && window.__diasRefs[r]) || null,
      ref
    );
    const el = handle.asElement();
    if (el) {
      // SELF-CONTAINED fast-path check: Playwright serializes ONLY
      // this callback's source into the page, so the fingerprint
      // derivation is inlined here in full — it must stay
      // field-for-field identical to collectInPage /
      // countFingerprintMatchesInPage (tag, type, role, name,
      // label, aria_label, href). Calling any Node-side helper
      // from here is a ReferenceError in the page.
      const live = await el.evaluate((node) => {
        const tag = node.tagName.toLowerCase();
        const fp = { tag };
        const type = node.getAttribute("type");
        if (type) fp.type = type;
        const role = node.getAttribute("role");
        if (role) fp.role = role;
        const name = node.getAttribute("name");
        if (name) fp.name = name;
        let label = "";
        if (tag === "input" || tag === "textarea" || tag === "select") {
          label =
            node.getAttribute("aria-label") ||
            node.getAttribute("placeholder") ||
            node.getAttribute("name") ||
            "";
        } else {
          label = (node.innerText || node.textContent || "")
            .trim()
            .replace(/\s+/g, " ")
            .slice(0, 120);
          if (!label) label = node.getAttribute("aria-label") || "";
        }
        if (label) fp.label = label;
        const ariaLabel = node.getAttribute("aria-label") || "";
        if (ariaLabel && ariaLabel !== label) fp.aria_label = ariaLabel.slice(0, 200);
        const href = node.getAttribute && node.getAttribute("href");
        if (href) fp.href = href.slice(0, 300);
        return { connected: node.isConnected, fp };
      });
      if (live.connected && sameFingerprint(live.fp, fingerprint)) {
        return { el, regrounded: false };
      }
    }
  } catch (e) {
    // The stored node (or its frame context) is unusable — fall
    // through to re-grounding, but never silently: detached nodes
    // are noted under TIMING, programming errors always log.
    logFastPathFailure(ref, e);
  }
  let count = 0;
  try {
    count = await frame.evaluate(countFingerprintMatchesInPage, fingerprint);
  } catch (e) {
    // A failed count reads as "gone" below, but a programming
    // error in the in-page derivation must leave a trace (same
    // rule as the fast path above).
    logFastPathFailure(ref, e);
    count = 0;
  }
  if (count === 0) {
    throw new RpcError(
      -32010,
      "ELEMENT_GONE",
      `ELEMENT_GONE: the element for ref "${ref}" (${fingerprint.label || fingerprint.tag}) is no longer on the page — it was removed or replaced by different content. Take a fresh browser_snapshot and pick the element again`
    );
  }
  if (count > 1) {
    throw new RpcError(
      -32011,
      "ELEMENT_AMBIGUOUS",
      `ELEMENT_AMBIGUOUS: ref "${ref}" (${fingerprint.label || fingerprint.tag}) changed since the snapshot and now matches ${count} identical elements — take a fresh browser_snapshot and pick the element again`
    );
  }
  const handle = await frame.evaluateHandle(fetchFingerprintMatchInPage, {
    fp: fingerprint,
    ref,
  });
  const el = handle.asElement();
  if (!el) {
    throw new RpcError(
      -32010,
      "ELEMENT_GONE",
      `ELEMENT_GONE: the element for ref "${ref}" vanished while it was being re-located — take a fresh browser_snapshot`
    );
  }
  return { el, regrounded: true };
}

// Q4 (A-GAP-7): the lookup evaluates inside resolveRefInner had no
// deadline of their own — a wedged renderer could hold them until
// the 75s outer deadline. The 10s lookup watchdog bounds the whole
// resolution (fast path + re-grounding); a slow page that genuinely
// needs longer fails here with ACTION_TIMEOUT instead of hanging.
async function resolveRef(botId, page, ref) {
  try {
    return await withDeadline(
      resolveRefInner(botId, page, ref),
      RESOLVE_TIMEOUT_MS,
      `resolveRef(${ref})`,
      "ACTION_TIMEOUT"
    );
  } catch (e) {
    if (e instanceof RpcError && e.dataCode === "ACTION_TIMEOUT") {
      throw new RpcError(
        -32021,
        "ACTION_TIMEOUT",
        `ACTION_TIMEOUT: looking up ref "${ref}" timed out after ${RESOLVE_TIMEOUT_MS}ms — the page may still be loading; take a fresh browser_snapshot, then retry`
      );
    }
    throw e;
  }
}

// Fill ONE resolved element with `text` — the shared core of single
// and batch `type`. A <select> cannot be set with fill() at all (it
// silently no-ops / errors), so selects go through selectOption with
// flexible resolution of the caller's text: exact option label, then
// case-insensitive label, then option value, then a numeric index.
// A total mismatch is a NO_SUCH_OPTION error that LISTS the real
// options, so the caller can retry correctly in one step. Other
// fields use fill(), which dispatches the input events React / Vue
// forms listen for (input, textarea, contenteditable).
async function fillFieldValue(el, ref, text) {
  const meta = await withDeadline(
    el.evaluate((node) => {
      const tag = node.tagName.toLowerCase();
      return {
        tag,
        editable:
          tag === "input" ||
          tag === "textarea" ||
          tag === "select" ||
          node.isContentEditable === true,
      };
    }),
    EVAL_TIMEOUT_MS,
    "type field-meta evaluate",
    "ACTION_TIMEOUT"
  );
  if (!meta.editable) {
    throw new RpcError(
      -32005,
      "BAD_TARGET",
      `ref "${ref}" is a <${meta.tag}>, not an editable field — pick an input/textarea/select/contenteditable ref from the snapshot`
    );
  }
  await el.scrollIntoViewIfNeeded({ timeout: 5000 });
  if (meta.tag === "select") {
    const options = await withDeadline(
      el.evaluate((node) =>
        Array.from(node.options || []).map((o, i) => ({
          index: i,
          value: o.value,
          label: (o.textContent || "").trim(),
        }))
      ),
      EVAL_TIMEOUT_MS,
      "type select-options evaluate",
      "ACTION_TIMEOUT"
    );
    const want = text.trim();
    const hit =
      options.find((o) => o.label === want) ||
      options.find((o) => o.label.toLowerCase() === want.toLowerCase()) ||
      options.find((o) => o.value === text || o.value === want) ||
      (/^\d+$/.test(want) && Number(want) < options.length
        ? options[Number(want)]
        : undefined);
    if (!hit) {
      const list = options
        .map((o) => `${JSON.stringify(o.label)} (value ${JSON.stringify(o.value)})`)
        .join(", ");
      throw new RpcError(
        -32007,
        "NO_SUCH_OPTION",
        `select ref "${ref}" has no option matching ${JSON.stringify(text)} — available options: ${list}. Retry with one of these labels or values.`
      );
    }
    try {
      await el.selectOption({ index: hit.index }, { timeout: 10_000 });
    } catch (e) {
      // Q4 (A-GAP-4): route through actionError, not internal() — a
      // select that times out must reach the model as ACTION_TIMEOUT
      // with its next-step guidance, not as a bare INTERNAL.
      throw actionError("type", e);
    }
    return;
  }
  try {
    await el.fill(text, { timeout: 10_000 });
  } catch (e) {
    // Q4 (A-GAP-4): same as above — a fill timeout is an
    // ACTION_TIMEOUT, not an INTERNAL.
    throw actionError("type", e);
  }
}

// ---------------------------------------------------------------------------
// Meeting audio capture (wave/meeting-audio-a): the bot HEARS the
// meeting's remote audio in its own meeting tab and hands core
// short WAV chunks to transcribe. Processing-not-recording: a chunk
// exists only in the page buffer below until core drains it and
// transcribes it; nothing is written to disk here, nothing is kept
// after `audio_stop`. The bot's own mic/camera are never touched —
// only REMOTE tracks other participants send are captured.
//
// Four fixed-purpose RPCs, all internal (not model tools):
//   audio_arm   — install the passive RTCPeerConnection hook on the
//                 bot's context (idempotent per context). MUST run
//                 before the meeting page loads: an init script can
//                 only wrap constructors for pages created after it.
//   audio_start — build the WebAudio pipeline in the current page.
//   audio_poll  — drain buffered chunks + stats.
//   audio_stop  — stop the pipeline, flush the tail chunk, drain.
// ---------------------------------------------------------------------------

// Contexts that already carry the meeting-audio init script.
const meetingAudioArmed = new WeakSet();

// The init script. Passive until `start` is called: it only wraps
// the RTCPeerConnection constructor and records remote audio tracks
// in a per-page registry. Self-contained — Playwright serialises
// this function into the page, so it may not close over Node scope.
function diasMeetingAudioInit() {
  if (window.__diasMeetingAudio) return;

  function encodeWav16(samples, sampleRate) {
    const buffer = new ArrayBuffer(44 + samples.length * 2);
    const view = new DataView(buffer);
    const writeStr = (off, s) => {
      for (let i = 0; i < s.length; i++) view.setUint8(off + i, s.charCodeAt(i));
    };
    writeStr(0, "RIFF");
    view.setUint32(4, 36 + samples.length * 2, true);
    writeStr(8, "WAVE");
    writeStr(12, "fmt ");
    view.setUint32(16, 16, true);
    view.setUint16(20, 1, true); // PCM
    view.setUint16(22, 1, true); // mono
    view.setUint32(24, sampleRate, true);
    view.setUint32(28, sampleRate * 2, true);
    view.setUint16(32, 2, true);
    view.setUint16(34, 16, true);
    writeStr(36, "data");
    view.setUint32(40, samples.length * 2, true);
    for (let i = 0; i < samples.length; i++) {
      const s = Math.max(-1, Math.min(1, samples[i]));
      view.setInt16(44 + i * 2, s < 0 ? s * 0x8000 : s * 0x7fff, true);
    }
    return buffer;
  }

  const reg = {
    // A Set of track OBJECTS, not a map by track id: a receiver
    // track carries the sender's id (the SDP msid), so id-keyed
    // dedupe would collapse the RTC track object and a media
    // element's track object for the same logical stream into one
    // — and only one of those objects may actually carry media.
    tracks: new Set(), // remote audio MediaStreamTrack objects
    buffer: [], // {seq, start_ms, wav_b64}, capped at 24
    seq: 0,
    emitted: 0,
    dropped: 0,
    skippedSilence: 0,
    session: null,
    error: null,

    // Registry tracks plus the fallback source: media elements
    // whose srcObject carries an audio track the RTC hook has not
    // seen (some clients play remote audio through an element whose
    // stream never surfaces as a peer-connection track event here).
    collectTracks() {
      try {
        for (const el of document.querySelectorAll("audio,video")) {
          const stream = el.srcObject;
          if (stream && typeof stream.getAudioTracks === "function") {
            for (const t of stream.getAudioTracks()) {
              this.tracks.add(t);
            }
          }
        }
      } catch (e) {}
      for (const t of this.tracks) {
        if (t.readyState === "ended") this.tracks.delete(t);
      }
      return [...this.tracks].filter((t) => t.readyState !== "ended");
    },

    stats() {
      const s = this.session;
      const tracks = s ? s.sources.size : this.tracks.size;
      let state = "armed";
      if (s) {
        if (s.stopped) state = "stopped";
        else if (s.ctx.state === "running" && tracks > 0) state = "active";
        else if (s.resumeFailed) state = "failed";
        else state = "unavailable";
      }
      const out = {
        state,
        tracks,
        ctx_state: s ? s.ctx.state : null,
        emitted: this.emitted,
        dropped: this.dropped,
        buffered: this.buffer.length,
        skipped_silence: this.skippedSilence,
      };
      const err = (s && s.error) || this.error;
      if (err) out.error = err;
      return out;
    },

    emit(samples, startMs) {
      let sum = 0;
      for (let i = 0; i < samples.length; i++) sum += samples[i] * samples[i];
      const rms = Math.sqrt(sum / Math.max(1, samples.length));
      if (rms < 0.0005) {
        // Near-silence: advancing the timeline without emitting
        // keeps whisper from transcribing (and hallucinating on)
        // pure silence, and keeps the buffer for real speech.
        this.skippedSilence++;
        return;
      }
      const bytes = new Uint8Array(encodeWav16(samples, 16000));
      let bin = "";
      const STEP = 0x8000;
      for (let i = 0; i < bytes.length; i += STEP) {
        bin += String.fromCharCode.apply(null, bytes.subarray(i, i + STEP));
      }
      this.buffer.push({ seq: this.seq++, start_ms: startMs, wav_b64: btoa(bin) });
      this.emitted++;
      while (this.buffer.length > 24) {
        this.buffer.shift();
        this.dropped++;
      }
    },

    async start(chunkSecs) {
      if (this.session && !this.session.stopped) return this.stats();
      const AC = window.AudioContext || window.webkitAudioContext;
      if (!AC) {
        this.error = "AudioContext is not available in this page";
        return { ...this.stats(), state: "failed", error: this.error };
      }
      let ctx = null;
      try {
        ctx = new AC({ sampleRate: 16000 });
      } catch (e) {
        try {
          ctx = new AC();
        } catch (e2) {
          this.error =
            "could not create an AudioContext: " +
            String((e2 && e2.message) || e2).slice(0, 200);
          return { ...this.stats(), state: "failed", error: this.error };
        }
      }
      const targetRate = 16000;
      const proc = ctx.createScriptProcessor(4096, 1, 1);
      // The processor must reach the destination (through a zero
      // gain) or Chromium never pulls audio through it. Nothing is
      // audible: the only path to the destination is this 0-gain.
      const sink = ctx.createGain();
      sink.gain.value = 0;
      proc.connect(sink);
      sink.connect(ctx.destination);
      const session = {
        ctx,
        proc,
        sources: new Map(), // track object -> {src, gain, el}
        acc: [],
        accLen: 0,
        chunkSamples: Math.max(1, Math.round(chunkSecs * targetRate)),
        nextStartMs: 0,
        timer: null,
        stopped: false,
        error: null,
        resumeFailed: false,
      };
      this.session = session;
      const reg = this;
      const connect = (track) => {
        if (session.sources.has(track) || track.readyState === "ended") return;
        try {
          const src = ctx.createMediaStreamSource(new MediaStream([track]));
          const g = ctx.createGain();
          g.gain.value = 1;
          src.connect(g);
          g.connect(proc);
          // Chromium only pulls a remote WebRTC track's audio once
          // something plays it; a hidden element does that job. The
          // sidecar's Chromium is headless — this reaches no speaker.
          const el = document.createElement("audio");
          el.srcObject = new MediaStream([track]);
          el.autoplay = true;
          el.style.display = "none";
          document.documentElement.appendChild(el);
          const p = el.play();
          if (p && p.catch) p.catch(() => {});
          session.sources.set(track, { src, g, el });
        } catch (e) {}
      };
      this.collectTracks().forEach(connect);
      session.timer = setInterval(() => {
        if (!session.stopped) reg.collectTracks().forEach(connect);
      }, 1000);
      proc.onaudioprocess = (ev) => {
        if (session.stopped) return;
        const input = ev.inputBuffer.getChannelData(0);
        let samples;
        if (ctx.sampleRate !== targetRate) {
          // Downsample by block averaging.
          const ratio = ctx.sampleRate / targetRate;
          const outLen = Math.floor(input.length / ratio);
          samples = new Float32Array(outLen);
          for (let i = 0; i < outLen; i++) {
            const from = Math.floor(i * ratio);
            const to = Math.min(input.length, Math.floor((i + 1) * ratio));
            let s = 0;
            let n = 0;
            for (let j = from; j < to; j++) {
              s += input[j];
              n++;
            }
            samples[i] = n ? s / n : 0;
          }
        } else {
          samples = Float32Array.from(input);
        }
        session.acc.push(samples);
        session.accLen += samples.length;
        while (session.accLen >= session.chunkSamples) {
          const need = session.chunkSamples;
          const out = new Float32Array(need);
          let written = 0;
          while (written < need) {
            const head = session.acc[0];
            const take = Math.min(head.length, need - written);
            out.set(head.subarray(0, take), written);
            written += take;
            if (take === head.length) session.acc.shift();
            else session.acc[0] = head.subarray(take);
          }
          session.accLen -= need;
          const startMs = session.nextStartMs;
          session.nextStartMs += Math.round((need / targetRate) * 1000);
          reg.emit(out, startMs);
        }
      };
      // Settle honestly: give the context a chance to run and the
      // first remote tracks a chance to appear, then report what is
      // actually true. The pipeline stays up either way, so tracks
      // arriving later still connect via the 1s rescan.
      const deadline = Date.now() + 5000;
      while (Date.now() < deadline) {
        if (ctx.state === "suspended") {
          try {
            await ctx.resume();
          } catch (e) {}
        }
        if (ctx.state === "running" && session.sources.size > 0) break;
        await new Promise((r) => setTimeout(r, 250));
      }
      if (ctx.state !== "running") {
        session.resumeFailed = true;
        session.error =
          "AudioContext stayed '" +
          ctx.state +
          "' after resume attempts (autoplay policy or no usable audio device)";
      } else if (session.sources.size === 0) {
        session.error =
          "no remote audio tracks appeared within 5s of audio_start; the pipeline stays armed for late tracks";
      }
      return this.stats();
    },

    poll() {
      const chunks = this.buffer.splice(0);
      return { chunks, stats: this.stats() };
    },

    stop() {
      const s = this.session;
      if (!s) return { chunks: [], stats: this.stats() };
      s.stopped = true;
      if (s.timer) clearInterval(s.timer);
      try {
        s.proc.onaudioprocess = null;
        s.proc.disconnect();
      } catch (e) {}
      for (const part of s.sources.values()) {
        try {
          part.src.disconnect();
        } catch (e) {}
        try {
          part.g.disconnect();
        } catch (e) {}
        try {
          part.el.pause();
          part.el.remove();
        } catch (e) {}
      }
      s.sources.clear();
      // Flush the tail: at least half a second of captured audio is
      // still speech worth transcribing.
      if (s.accLen >= 8000) {
        const out = new Float32Array(s.accLen);
        let w = 0;
        for (const part of s.acc) {
          out.set(part, w);
          w += part.length;
        }
        this.emit(out, s.nextStartMs);
      }
      s.acc = [];
      s.accLen = 0;
      const chunks = this.buffer.splice(0);
      const stats = this.stats();
      try {
        s.ctx.close();
      } catch (e) {}
      return { chunks, stats };
    },
  };
  window.__diasMeetingAudio = reg;

  const wrap = (pc) => {
    try {
      pc.addEventListener("track", (ev) => {
        try {
          const t = ev && ev.track;
          if (t && t.kind === "audio") reg.tracks.add(t);
        } catch (e) {}
      });
    } catch (e) {}
    return pc;
  };
  const wrapCtor = (orig) => {
    function DiasWrappedRTCPeerConnection(...args) {
      return wrap(new orig(...args));
    }
    DiasWrappedRTCPeerConnection.prototype = orig.prototype;
    Object.setPrototypeOf(DiasWrappedRTCPeerConnection, orig);
    return DiasWrappedRTCPeerConnection;
  };
  if (typeof window.RTCPeerConnection === "function") {
    try {
      window.RTCPeerConnection = wrapCtor(window.RTCPeerConnection);
    } catch (e) {
      reg.error =
        "could not wrap RTCPeerConnection: " + String((e && e.message) || e).slice(0, 200);
    }
  } else {
    reg.error = "RTCPeerConnection is not available in this page";
  }
  if (
    typeof window.webkitRTCPeerConnection === "function" &&
    window.webkitRTCPeerConnection !== window.RTCPeerConnection
  ) {
    try {
      window.webkitRTCPeerConnection = wrapCtor(window.webkitRTCPeerConnection);
    } catch (e) {}
  }
}

// Thin page-side entry points for the audio_* RPCs. Self-contained
// (serialised into the page by Playwright): they only delegate to
// the registry the init script installed, and say so honestly when
// it is not there.
function meetingAudioStartInPage(chunkSecs) {
  const reg = window.__diasMeetingAudio;
  if (!reg || typeof reg.start !== "function") {
    return {
      state: "failed",
      tracks: 0,
      ctx_state: null,
      emitted: 0,
      dropped: 0,
      buffered: 0,
      error:
        "the meeting-audio hook is not installed in this page — audio_arm must run before the meeting page loads",
    };
  }
  return reg.start(chunkSecs);
}

function meetingAudioPollInPage() {
  const reg = window.__diasMeetingAudio;
  if (!reg || typeof reg.poll !== "function") {
    return {
      chunks: [],
      stats: {
        state: "unavailable",
        tracks: 0,
        ctx_state: null,
        emitted: 0,
        dropped: 0,
        buffered: 0,
        error:
          "the meeting-audio hook is not installed in this page (the page navigated, or audio_arm did not run)",
      },
    };
  }
  return reg.poll();
}

function meetingAudioStopInPage() {
  const reg = window.__diasMeetingAudio;
  if (!reg || typeof reg.stop !== "function") {
    return {
      chunks: [],
      stats: {
        state: "unavailable",
        tracks: 0,
        ctx_state: null,
        emitted: 0,
        dropped: 0,
        buffered: 0,
        error:
          "the meeting-audio hook is not installed in this page (the page navigated, or audio_arm did not run)",
      },
    };
  }
  return reg.stop();
}

// ---------------------------------------------------------------------------
// Method handlers
// ---------------------------------------------------------------------------
function botIdOf(params) {
  const id = params && params.bot_id;
  if (typeof id === "string" && id.trim() && id.length > MAX_BOT_ID_CHARS) {
    throw invalidParams(`bot_id is too long (${id.length} chars, max ${MAX_BOT_ID_CHARS})`);
  }
  return typeof id === "string" && id.trim() ? id : "default";
}

const handlers = {
  async open(params) {
    const botId = botIdOf(params);
    assertNotHeld(botId);
    assertNoPendingDialog(botId);
    const url = params && params.url;
    if (typeof url !== "string" || !/^https?:\/\//i.test(url)) {
      throw invalidParams(
        `open needs an http(s) url, got ${JSON.stringify(url)}`
      );
    }
    const b = await ensureBotPage(botId);
    // Q4 (B-G2/G3/G8): re-opening the same URL is a repeatable
    // action — keyed by the normalized URL, checked before the
    // navigation runs, and counted when the re-open changes nothing.
    const openKey = `open|${normalizeUrlForRepeat(url)}`;
    repeatCheck(botId, openKey);
    const openBefore = snapBaseline.get(botId) || null;
    const alreadyHere =
      normalizeUrlForRepeat(safeUrl(b.page) || "") === normalizeUrlForRepeat(url);
    let navNote = null;
    // §4.6: hold popup adoption until this open has returned its
    // snapshot — the snapshot must describe the page THIS call
    // navigated to, not a script popup that raced it. Released on
    // every exit path below (success, NAV_FAILED, SSRF_BLOCKED).
    holdAdoption(botId);
    try {
      await gotoWithSsrfGuard(b, url, { waitUntil: "domcontentloaded", timeout: NAV_TIMEOUT_MS });
    } catch (e) {
      // SSRF_BLOCKED is checked BEFORE the usable-DOM fallback
      // below (A3-N28): after a blocked hop the page may still show
      // the previous page's DOM, which must never be returned as if
      // this navigation succeeded.
      if (e instanceof RpcError && e.dataCode === "SSRF_BLOCKED") {
        releaseAdoptionHold(botId, b);
        throw e;
      }
      // Heavy pages (news sites with endless trackers and ads) often
      // never reach domcontentloaded inside the timeout even though
      // the article itself has rendered — measured live: vnexpress,
      // NDTV and Google Search all timed out through a slow proxy
      // while curl fetched them fine. If the page did navigate and
      // has a usable DOM, stop the load and snapshot what is there
      // (flagged as partial) instead of failing the whole open.
      let usable = false;
      try {
        const state = await withDeadline(
          b.page.evaluate(() => ({
            href: location.href,
            ready: document.readyState,
            hasBody: Boolean(document.body),
            textLen: document.body ? document.body.innerText.length : 0,
          })),
          EVAL_TIMEOUT_MS,
          "open fallback state evaluate",
          "OP_TIMEOUT"
        );
        usable =
          /^https?:\/\//i.test(state.href) &&
          state.hasBody &&
          (state.ready !== "loading" || state.textLen > 0);
      } catch {}
      if (!usable) {
        releaseAdoptionHold(botId, b);
        throw new RpcError(-32003, "NAV_FAILED", `navigation to ${url} failed: ${String(e).slice(0, 300)}`);
      }
      try {
        await withDeadline(
          b.page.evaluate(() => window.stop()),
          EVAL_TIMEOUT_MS,
          "open fallback window.stop()",
          "OP_TIMEOUT"
        );
      } catch {}
      navNote =
        `page did not finish loading within ${Math.round(NAV_TIMEOUT_MS / 1000)}s; ` +
        "this snapshot shows the partially loaded page (loading was stopped)";
    }
    await settle(botId, b.page);
    b.usedAt = Date.now();
    let snap;
    try {
      snap = await takeSnapshot(botId, b.page);
    } finally {
      releaseAdoptionHold(botId, b);
    }
    if (navNote) snap.navigation_note = navNote;
    const openChange = computeChange(openBefore, snap);
    if (openChange) {
      if (alreadyHere) {
        openChange.same_url = true;
        if (openChange.nothing_changed) {
          openChange.note =
            "already on this page — re-opening the same URL changed nothing; if the content you want is not here, try a different page or element instead of re-opening it";
        }
      }
      snap.change = applyChangeLadder(botId, openKey, openChange);
    }
    scheduleSave(botId);
    return snap;
  },

  async snapshot(params) {
    const botId = botIdOf(params);
    // snapshot can navigate (rehydration), so it is a state-changing read and obeys the same one-driver barrier as open/click/type.
    assertNotHeld(botId);
    const b = await botPageForRead(botId);
    const snap = await takeSnapshot(botId, b.page);
    // Takeover D2b: re-check the barrier immediately before
    // returning. The snapshot may have been in flight for seconds
    // (rehydration navigation, page evaluate) while the user took
    // control — control_set lands on the fast lane now, so the hold
    // can arrive mid-snapshot. A snapshot that started before the
    // take must not deliver page content after it: drop the result
    // and answer CONTROL_HELD, exactly as if the call had arrived
    // after the take. (Snapshot is the bot's only perception;
    // password-field values are already omitted as a second layer.)
    assertNotHeld(botId);
    // Q4 (B-G4): a fresh snapshot re-grounds perception, so an
    // ERROR streak (stale refs, element gone) is cleared — the
    // element may be back after a re-render. A NO-CHANGE streak is
    // deliberately NOT cleared: snapshotting does not make a no-op
    // action productive.
    repeatResetErrors(botId);
    b.usedAt = Date.now();
    return snap;
  },

  async screenshot(params) {
    const botId = botIdOf(params);
    // A screenshot is perception, like snapshot: it obeys the
    // one-driver barrier and never navigates or drives the page —
    // the caller navigates first (the `open` handler); this handler
    // only captures the page that is already there.
    assertNotHeld(botId);
    assertNoPendingDialog(botId);
    const b = await botPageForRead(botId);
    const fullPage = !params || params.full_page !== false;
    // Phase 2 (§4.4): callers that feed the capture to a file (the
    // scrape screenshot path) can ask for JPEG — same page, same
    // full-page extent, much faster to capture (~365ms vs ~950ms
    // on the phase-1 heavy fixture) and far smaller on
    // image-bearing pages; on flat text pages PNG can be smaller,
    // which is why this stays opt-in per call. The default stays
    // PNG for every caller that does not opt in.
    const format =
      params && params.format === "jpeg" ? "jpeg" : "png";
    // Measure the page BEFORE capturing: a full-page capture of a
    // very tall page has no natural bound (an infinite-scroll page
    // can be tens of thousands of pixels tall), and the resulting
    // base64 payload is a real memory spike on both sides of the
    // RPC. Full-page height is therefore capped at 16384px — the
    // Chromium texture limit — via a clip; the result says so with
    // `truncated: true` instead of silently returning a partial
    // image. Viewport captures are never clipped.
    let dims = null;
    try {
      dims = await withDeadline(
        b.page.evaluate(() => ({
          width: document.documentElement ? document.documentElement.scrollWidth : 0,
          height: document.documentElement ? document.documentElement.scrollHeight : 0,
          viewport_width: window.innerWidth || 0,
          viewport_height: window.innerHeight || 0,
          title: document.title || "",
        })),
        EVAL_TIMEOUT_MS,
        "screenshot dimensions evaluate",
        "OP_TIMEOUT"
      );
    } catch {}
    const MAX_FULLPAGE_HEIGHT_PX = 16384;
    const truncated =
      fullPage && dims && dims.height > MAX_FULLPAGE_HEIGHT_PX;
    const shotOpts =
      format === "jpeg"
        ? { type: "jpeg", quality: 80, fullPage }
        : { type: "png", fullPage };
    if (truncated) {
      shotOpts.clip = {
        x: 0,
        y: 0,
        width: dims.width || 1280,
        height: MAX_FULLPAGE_HEIGHT_PX,
      };
    }
    // Q4 (A-GAP-7): page.screenshot() had no deadline of its own —
    // a very large full-page capture on a wedged renderer waited
    // out the 75s outer deadline. 30s bounds the capture itself.
    const buf = await withDeadline(
      b.page.screenshot(shotOpts),
      SCREENSHOT_TIMEOUT_MS,
      "screenshot",
      "ACTION_TIMEOUT"
    );
    // Same mid-flight takeover re-check as snapshot: a capture
    // that started before the user took control must not deliver
    // page content after it.
    assertNotHeld(botId);
    // A screenshot is fresh perception of the page, so mark the
    // bot's current perception epoch and clear transient error streaks
    // (mirroring snapshot) so coordinate actions can follow it.
    perceptionIssuedGen.set(botId, currentPerceptionGen(botId));
    repeatResetErrors(botId);
    b.usedAt = Date.now();
    const outWidth = fullPage
      ? dims && dims.width
        ? dims.width
        : null
      : dims && dims.viewport_width
        ? dims.viewport_width
        : null;
    const outHeight = fullPage
      ? truncated
        ? MAX_FULLPAGE_HEIGHT_PX
        : dims && dims.height
          ? dims.height
          : null
      : dims && dims.viewport_height
        ? dims.viewport_height
        : null;
    return {
      image_base64: buf.toString("base64"),
      bytes: buf.length,
      format,
      width: outWidth,
      height: outHeight,
      viewport_width: dims && dims.viewport_width ? dims.viewport_width : null,
      viewport_height: dims && dims.viewport_height ? dims.viewport_height : null,
      title: dims && typeof dims.title === "string" ? dims.title : "",
      url: b.page.url(),
      full_page: fullPage,
      truncated: Boolean(truncated),
    };
  },

  async page_html(params) {
    const botId = botIdOf(params);
    assertNotHeld(botId);
    assertNoPendingDialog(botId);
    const b = await botPageForRead(botId);
    const maxBytes = Math.min(
      Math.max(Number(params && params.max_bytes) || 2_000_000, 16_384),
      4_000_000
    );
    const res = await withDeadline(
      b.page.evaluate((cap) => {
        const raw = document.documentElement ? document.documentElement.outerHTML : "";
        const truncated = raw.length > cap;
        return {
          html: truncated ? raw.slice(0, cap) : raw,
          truncated,
          title: document.title || "",
        };
      }, maxBytes),
      EVAL_TIMEOUT_MS,
      "page_html evaluate",
      "OP_TIMEOUT"
    );
    assertNotHeld(botId);
    b.usedAt = Date.now();
    return {
      html: res && typeof res.html === "string" ? res.html : "",
      truncated: Boolean(res && res.truncated),
      title: res && typeof res.title === "string" ? res.title : "",
      url: b.page.url(),
    };
  },

  async click(params) {
    const botId = botIdOf(params);
    assertNotHeld(botId);
    assertFreshPerception(botId);
    assertNoPendingDialog(botId);
    const b = await botPageForRead(botId);
    const before = snapBaseline.get(botId) || null;
    // Q4 (B-G1/G8): the repeat ladder, keyed by stable element
    // identity — checked BEFORE the action runs, so the 3rd
    // consecutive identical no-change/error action never touches
    // the page.
    const ref = params && params.ref;
    const key = actionKey(botId, "click", ref, safeUrl(b.page));
    repeatCheck(botId, key);
    let el;
    let regrounded = false;
    try {
      ({ el, regrounded } = await resolveRef(botId, b.page, ref));
    } catch (e) {
      throw repeatTrackError(botId, key, e);
    }
    const pagesBefore = b.context.pages().length;
    let retried = false;
    const action = (async () => {
      const r = await dispatchClick(botId, b.page, params && params.ref, el);
      retried = r.retried;
    })();
    let outcome;
    try {
      // Q4 (A-GAP-1): awaitActionOrDialog used to poll forever when
      // the action promise never settled and no dialog arrived — the
      // only cut was the 75s outer deadline. The 30s dispatch
      // watchdog bounds the click itself (dispatch + dialog wait);
      // settle + snapshot run after it under their own deadlines.
      outcome = await withDeadline(
        awaitActionOrDialog(botId, action),
        ACTION_TIMEOUT_MS,
        "click action",
        "ACTION_TIMEOUT"
      );
    } catch (e) {
      throw repeatTrackError(botId, key, actionError("click", e));
    }
    if (outcome.dialog) {
      // The click opened a JS dialog and the page is now blocked
      // on it; the click promise completes once the model resolves
      // the dialog via the `dialog` RPC.
      b.usedAt = Date.now();
      const stub = dialogStubSnapshot(botId, b.page);
      if (regrounded) stub.regrounded = [params && params.ref];
      const repeatNoteText = dialogRepeatNote(botId, b.page, outcome.dialog);
      if (repeatNoteText) stub.repeat_note = repeatNoteText;
      return stub;
    }
    await waitForPopupAdoption(botId, b.context, pagesBefore);
    await settle(botId, b.page);
    b.usedAt = Date.now();
    const snap = await takeSnapshot(botId, b.page);
    if (regrounded) snap.regrounded = [params && params.ref];
    if (retried) snap.retried = true;
    const change = computeChange(before, snap);
    if (change) snap.change = applyChangeLadder(botId, key, change);
    scheduleSave(botId);
    return snap;
  },

  // Coordinate-based click fallback for canvas, WebGL, cross-origin
  // iframes, and custom widgets absent from DOM snapshot refs.
  // Enforces the same one-driver barrier, perception freshness, dialog
  // guard, popup adoption, and repeat ladder as `click`.
  async click_at(params) {
    const botId = botIdOf(params);
    assertNotHeld(botId);
    assertFreshPerception(botId);
    assertNoPendingDialog(botId);
    const x = Number(params && params.x);
    const y = Number(params && params.y);
    if (!Number.isFinite(x) || !Number.isFinite(y) || x < 0 || y < 0 || x > 10000 || y > 10000) {
      throw invalidParams(
        `click_at needs finite viewport coordinates x, y in 0..10000, got (${JSON.stringify(params && params.x)}, ${JSON.stringify(params && params.y)})`
      );
    }
    const button =
      params && params.button !== undefined && params.button !== null
        ? String(params.button)
        : "left";
    if (!["left", "right", "middle"].includes(button)) {
      throw invalidParams(
        `click_at button must be "left", "right" or "middle", got ${JSON.stringify(button)}`
      );
    }
    const rawCount =
      params && params.click_count !== undefined && params.click_count !== null
        ? Number(params.click_count)
        : 1;
    if (!Number.isInteger(rawCount) || rawCount < 1 || rawCount > 2) {
      throw invalidParams(
        `click_at click_count must be 1 or 2, got ${JSON.stringify(params && params.click_count)}`
      );
    }
    const b = await botPageForRead(botId);
    const before = snapBaseline.get(botId) || null;
    const key = `click_at|${safeUrl(b.page) || ""}|${Math.round(x)},${Math.round(y)}|${button}|${rawCount}`;
    repeatCheck(botId, key);
    const pagesBefore = b.context.pages().length;
    let outcome;
    try {
      outcome = await withDeadline(
        awaitActionOrDialog(
          botId,
          b.page.mouse.click(x, y, { button, clickCount: rawCount })
        ),
        ACTION_TIMEOUT_MS,
        "click_at action",
        "ACTION_TIMEOUT"
      );
    } catch (e) {
      throw repeatTrackError(botId, key, actionError("click_at", e));
    }
    if (outcome.dialog) {
      b.usedAt = Date.now();
      const stub = dialogStubSnapshot(botId, b.page);
      stub.clicked_at = { x, y, button, click_count: rawCount };
      const repeatNoteText = dialogRepeatNote(botId, b.page, outcome.dialog);
      if (repeatNoteText) stub.repeat_note = repeatNoteText;
      return stub;
    }
    await waitForPopupAdoption(botId, b.context, pagesBefore);
    await settle(botId, b.page);
    b.usedAt = Date.now();
    const snap = await takeSnapshot(botId, b.page);
    snap.clicked_at = { x, y, button, click_count: rawCount };
    const change = computeChange(before, snap);
    if (change) snap.change = applyChangeLadder(botId, key, change);
    scheduleSave(botId);
    return snap;
  },

  // Coordinate-based pointer drag (sliders, kanban cards, canvas draw,
  // map pan) under the same safety barriers as `click_at`.
  async drag(params) {
    const botId = botIdOf(params);
    assertNotHeld(botId);
    assertFreshPerception(botId);
    assertNoPendingDialog(botId);
    const fromX = Number(params && params.from_x);
    const fromY = Number(params && params.from_y);
    const toX = Number(params && params.to_x);
    const toY = Number(params && params.to_y);
    const okCoord = (v) => Number.isFinite(v) && v >= 0 && v <= 10000;
    if (!okCoord(fromX) || !okCoord(fromY) || !okCoord(toX) || !okCoord(toY)) {
      throw invalidParams(
        "drag needs finite coordinates from_x, from_y, to_x, to_y in 0..10000"
      );
    }
    const rawSteps =
      params && params.steps !== undefined && params.steps !== null
        ? Number(params.steps)
        : 10;
    const steps = Number.isFinite(rawSteps)
      ? Math.min(50, Math.max(1, Math.round(rawSteps)))
      : 10;
    const b = await botPageForRead(botId);
    const before = snapBaseline.get(botId) || null;
    const key = `drag|${safeUrl(b.page) || ""}|${Math.round(fromX)},${Math.round(fromY)}->${Math.round(toX)},${Math.round(toY)}`;
    repeatCheck(botId, key);
    const pagesBefore = b.context.pages().length;
    let outcome;
    let pressed = false;
    try {
      const action = (async () => {
        await b.page.mouse.move(fromX, fromY);
        await b.page.mouse.down();
        pressed = true;
        await b.page.mouse.move(toX, toY, { steps });
        await b.page.mouse.up();
        pressed = false;
      })();
      outcome = await withDeadline(
        awaitActionOrDialog(botId, action),
        ACTION_TIMEOUT_MS,
        "drag action",
        "ACTION_TIMEOUT"
      );
    } catch (e) {
      if (pressed) {
        await b.page.mouse.up().catch(() => {});
      }
      throw repeatTrackError(botId, key, actionError("drag", e));
    }
    if (outcome.dialog) {
      if (pressed) {
        await b.page.mouse.up().catch(() => {});
      }
      b.usedAt = Date.now();
      const stub = dialogStubSnapshot(botId, b.page);
      stub.dragged = { from_x: fromX, from_y: fromY, to_x: toX, to_y: toY };
      const repeatNoteText = dialogRepeatNote(botId, b.page, outcome.dialog);
      if (repeatNoteText) stub.repeat_note = repeatNoteText;
      return stub;
    }
    await waitForPopupAdoption(botId, b.context, pagesBefore);
    await settle(botId, b.page);
    b.usedAt = Date.now();
    const snap = await takeSnapshot(botId, b.page);
    snap.dragged = { from_x: fromX, from_y: fromY, to_x: toX, to_y: toY };
    const change = computeChange(before, snap);
    if (change) snap.change = applyChangeLadder(botId, key, change);
    scheduleSave(botId);
    return snap;
  },

  async type(params) {
    const botId = botIdOf(params);
    assertNotHeld(botId);
    // One freshness gate for both the single-field and batch forms.
    assertFreshPerception(botId);
    assertNoPendingDialog(botId);
    const submit = Boolean(params && params.submit);
    // Batch form: `fields: [{ref, text}, …]` fills several fields in
    // order within ONE call. A field that fails is reported in the
    // per-field results (on the returned snapshot's `fields`) and
    // does NOT abort the rest — this is the path multi-field forms
    // take, since each single fill otherwise costs a full agent
    // step. `submit` still means one Enter, after the last field.
    if (params && params.fields !== undefined) {
      const fields = params.fields;
      if (!Array.isArray(fields) || fields.length === 0) {
        throw invalidParams(
          "type `fields` must be a non-empty array of {ref, text}"
        );
      }
      if (fields.length > MAX_BATCH_FIELDS) {
        throw invalidParams(
          `type \`fields\` is capped at ${MAX_BATCH_FIELDS} entries, got ${fields.length}`
        );
      }
      const b = await botPageForRead(botId);
      const before = snapBaseline.get(botId) || null;
      const results = [];
      const batchStartUrl = b.page.url();
      const batchStartedAt = Date.now();
      let batchDeadlineHit = false;
      // Q4 (B-G1/G8): the batch as one repeatable action — keyed by
      // every field's stable identity + text hash. Per-field errors
      // are reported per field and do not feed the ladder; the
      // batch-level outcome (change / no-change) does.
      const batchKey =
        `type-batch|${safeUrl(b.page) || ""}|` +
        fields
          .map((f) => {
            const r = f && typeof f.ref === "string" ? f.ref : "?";
            const fp = registryFingerprint(botId, r);
            const ident = fp ? fingerprintKey(fp) : `ref:${r}`;
            const t = f && typeof f.text === "string" ? f.text : "";
            const h = createHash("sha1").update(t).digest("hex").slice(0, 16);
            return `${ident}:${h}`;
          })
          .join(",");
      repeatCheck(botId, batchKey);
      for (let fi = 0; fi < fields.length; fi++) {
        // Q4 (A-GAP-8): total batch deadline. A 12-field batch at
        // 10s per field could otherwise run past the 75s outer
        // deadline and lose every field already filled. On expiry
        // the remaining fields are skipped and the filled ones are
        // returned as a partial result below — never lost.
        if (Date.now() - batchStartedAt > BATCH_TYPE_DEADLINE_MS) {
          batchDeadlineHit = true;
          results.push({
            skipped: fields.slice(fi).map((x) => x && x.ref),
            note: `batch stopped: the ${Math.round(BATCH_TYPE_DEADLINE_MS / 1000)}s batch deadline was reached; the fields above were filled — take a fresh snapshot before filling the rest`,
          });
          break;
        }
        const f = fields[fi];
        const ref = f && typeof f.ref === "string" ? f.ref : null;
        const text = f && typeof f.text === "string" ? f.text : null;
        if (ref === null || text === null) {
          results.push({
            ref,
            ok: false,
            error: "each field needs a string `ref` and a string `text`",
          });
          continue;
        }
        try {
          const { el, regrounded } = await resolveRef(botId, b.page, ref);
          // Phase 5 dispatch re-check, per field, before any input:
          // a PASSWORD_CONSENT_REQUIRED refusal lands in this field's
          // per-field error entry; the other fields still proceed.
          await assertTypeConsent(botId, el, ref, b.page);
          await fillFieldValue(el, ref, text);
          results.push(regrounded ? { ref, ok: true, regrounded: true } : { ref, ok: true });
        } catch (e) {
          results.push({
            ref,
            ok: false,
            error: String(actionError("type", e).message || e).slice(0, 300),
          });
        }
        // A field whose change handler navigates (wizard steps,
        // auto-advance forms) invalidates every later ref: stop
        // the batch here and let the model re-snapshot instead of
        // filling stale refs into the wrong page (batch actions
        // stop when the page changes).
        if (fi < fields.length - 1 && b.page.url() !== batchStartUrl) {
          results.push({
            skipped: fields.slice(fi + 1).map((x) => x && x.ref),
            note: "batch stopped: the page navigated after this field; take a fresh snapshot before filling the remaining fields",
          });
          break;
        }
      }
      if (submit && !batchDeadlineHit) {
        // Q4: the Enter keystroke had no timeout of its own (5s
        // watchdog), and the dialog wait is bounded by the 30s
        // dispatch watchdog like click's. A submit that fails (e.g.
        // keystroke watchdog) must NOT lose the fields already
        // filled: return them with the snapshot and the submit
        // error instead of throwing the batch away (A-GAP-8).
        try {
          const press = withDeadline(
            b.page.keyboard.press("Enter"),
            KEY_PRESS_TIMEOUT_MS,
            "keystroke Enter",
            "ACTION_TIMEOUT"
          );
          const outcome = await withDeadline(
            awaitActionOrDialog(botId, press),
            ACTION_TIMEOUT_MS,
            "type submit action",
            "ACTION_TIMEOUT"
          );
          if (outcome.dialog) {
            b.usedAt = Date.now();
            const stub = dialogStubSnapshot(botId, b.page);
            stub.fields = results;
            const repeatNoteText = dialogRepeatNote(botId, b.page, outcome.dialog);
            if (repeatNoteText) stub.repeat_note = repeatNoteText;
            return stub;
          }
          await settle(botId, b.page);
        } catch (e) {
          b.usedAt = Date.now();
          const snap = await takeSnapshot(botId, b.page);
          snap.fields = results;
          snap.submit_error = String((e && e.message) || e).slice(0, 300);
          const submitChange = computeChange(before, snap);
          if (submitChange) snap.change = applyChangeLadder(botId, batchKey, submitChange);
          scheduleSave(botId);
          return snap;
        }
      }
      b.usedAt = Date.now();
      if (batchDeadlineHit) {
        // No snapshot here: the batch already spent its budget and
        // a snapshot could push the call past the 75s outer
        // deadline, losing the partial result too.
        return {
          bot_id: botId,
          url: b.page.url(),
          partial: true,
          fields: results,
          note:
            `batch stopped at the ${Math.round(BATCH_TYPE_DEADLINE_MS / 1000)}s batch deadline; ` +
            "the listed fields were filled, the skipped ones were not" +
            (submit
              ? " — submit was skipped too; send it in a separate browser_type call after a fresh snapshot"
              : ""),
        };
      }
      const snap = await takeSnapshot(botId, b.page);
      snap.fields = results;
      const change = computeChange(before, snap);
      if (change) snap.change = applyChangeLadder(botId, batchKey, change);
      scheduleSave(botId);
      return snap;
    }
    const text = params && params.text;
    if (typeof text !== "string") {
      throw invalidParams("type needs a string `text`");
    }
    const b = await botPageForRead(botId);
    const before = snapBaseline.get(botId) || null;
    // Q4 (B-G1/G8): same ladder as click, keyed by the field's
    // stable identity + a hash of the typed text (never the text
    // itself — it may be a secret).
    const typeRef = params && params.ref;
    const typeTextHash = createHash("sha1").update(text).digest("hex").slice(0, 16);
    const typeKey = actionKey(botId, "type", typeRef, safeUrl(b.page), `text:${typeTextHash}`);
    repeatCheck(botId, typeKey);
    let el;
    let regrounded = false;
    try {
      ({ el, regrounded } = await resolveRef(botId, b.page, typeRef));
    } catch (e) {
      throw repeatTrackError(botId, typeKey, e);
    }
    // Phase 5 dispatch re-check (single-field form): refuses a live
    // password field with no valid classify record, dispatching
    // zero input to it.
    await assertTypeConsent(botId, el, params && params.ref, b.page);
    try {
      await fillFieldValue(el, params && params.ref, text);
    } catch (e) {
      throw repeatTrackError(botId, typeKey, actionError("type", e));
    }
    if (submit) {
      // Q4: same two watchdogs as the batch submit above. A submit
      // that fails must not hide the fill that already succeeded:
      // return the snapshot with the submit error attached.
      try {
        const press = withDeadline(
          b.page.keyboard.press("Enter"),
          KEY_PRESS_TIMEOUT_MS,
          "keystroke Enter",
          "ACTION_TIMEOUT"
        );
        const outcome = await withDeadline(
          awaitActionOrDialog(botId, press),
          ACTION_TIMEOUT_MS,
          "type submit action",
          "ACTION_TIMEOUT"
        );
        if (outcome.dialog) {
          b.usedAt = Date.now();
          const stub = dialogStubSnapshot(botId, b.page);
          const repeatNoteText = dialogRepeatNote(botId, b.page, outcome.dialog);
          if (repeatNoteText) stub.repeat_note = repeatNoteText;
          return stub;
        }
        await settle(botId, b.page);
      } catch (e) {
        b.usedAt = Date.now();
        const snap = await takeSnapshot(botId, b.page);
        snap.submit_error = String((e && e.message) || e).slice(0, 300);
        const submitChange = computeChange(before, snap);
        if (submitChange) snap.change = applyChangeLadder(botId, typeKey, submitChange);
        scheduleSave(botId);
        return snap;
      }
    }
    b.usedAt = Date.now();
    const snap = await takeSnapshot(botId, b.page);
    if (regrounded) snap.regrounded = [params && params.ref];
    const change = computeChange(before, snap);
    if (change) snap.change = applyChangeLadder(botId, typeKey, change);
    scheduleSave(botId);
    return snap;
  },

  // Phase 5 — typed-password consent probe (DESIGN-SIGNAL §1a).
  // Internal plumbing for core's approval gate (manager().call from
  // ApprovalGatePolicy::check) — NOT a registered bot tool. Takes
  // the normal QUEUED path (never the fast lane) so it serializes
  // with the bot's other page operations, and starts with
  // assertNotHeld like every bot page action. NEVER hydrates: with
  // no live page it answers from liveBot() state only — every ref
  // unknown/no_live_page (a cold bot has no refs at all, so no
  // keystroke can occur ungated). Password verdicts are recorded
  // for the `type` handler's dispatch re-check. Params carry refs
  // only — never text; results carry class facts + the page URL.
  async classify_refs(params) {
    const botId = botIdOf(params);
    assertNotHeld(botId);
    const refs = params && params.refs;
    if (!Array.isArray(refs) || refs.some((r) => typeof r !== "string")) {
      throw invalidParams("classify_refs needs `refs`: an array of snapshot ref strings");
    }
    const b = liveBot(botId);
    if (!b || !pageOpen(b)) {
      return {
        live_page: false,
        url: null,
        bot_id: botId,
        fields: refs.map((ref) => ({
          ref,
          class: "unknown",
          reason: "no_live_page",
          form_has_password: false,
          form_has_card_fields: false,
          label: null,
          is_submit_control: false,
        })),
      };
    }
    // The page URL at classify time: every PASSWORD record written
    // below is bound to it, and the `type` dispatch re-check only
    // honors a record whose URL still matches the live page (N2).
    const pageUrl = safeUrl(b.page);
    const fields = [];
    // §4.5: ONE total budget for the whole refs loop — a wedged
    // renderer on an early ref must not let every later ref add
    // its own unbounded wait inside a single RPC. Once the budget
    // is spent, remaining refs answer "unreadable" (the probe's
    // fail-closed class) instead of hanging.
    const classifyDeadline = Date.now() + CLASSIFY_REFS_TIMEOUT_MS;
    for (const ref of refs) {
      if (Date.now() >= classifyDeadline) {
        fields.push({ ref, class: "unknown", reason: "unreadable", form_has_password: false, form_has_card_fields: false, label: null, is_submit_control: false });
        continue;
      }
      let el;
      try {
        ({ el } = await resolveRef(botId, b.page, ref));
      } catch (e) {
        // BAD_REF, and (W1) ELEMENT_GONE / ELEMENT_AMBIGUOUS, all
        // mean the same to the gate: the ref does not resolve to a
        // live element, so the action provably cannot execute and
        // the ref is excused exactly like a bad ref. The precise
        // code still reaches the model on the click/type call
        // itself; the probe only needs the cannot-execute fact.
        if (e instanceof RpcError && (e.dataCode === "BAD_REF" || e.dataCode === "INVALID_PARAMS" || e.dataCode === "ELEMENT_GONE" || e.dataCode === "ELEMENT_AMBIGUOUS")) {
          fields.push({ ref, class: "unknown", reason: "bad_ref", form_has_password: false, form_has_card_fields: false, label: null, is_submit_control: false });
          continue;
        }
        throw e;
      }
      let info;
      try {
        const remaining = classifyDeadline - Date.now();
        if (remaining <= 0) throw new Error("classify_refs budget exhausted");
        info = await withDeadline(
          el.evaluate(fieldClassInPage),
          remaining,
          "classify_refs field-class evaluate",
          "OP_TIMEOUT"
        );
      } catch {
        // The node died between resolution and the class read: the
        // class is genuinely undeterminable (NOT a bad ref) — core
        // treats this reason as fail-closed Undetermined.
        fields.push({ ref, class: "unknown", reason: "unreadable", form_has_password: false, form_has_card_fields: false, label: null, is_submit_control: false });
        continue;
      }
      const cls = info && info.class === "password" ? "password" : "other";
      if (cls === "password") recordPasswordVerdict(botId, ref, pageUrl);
      fields.push({
        ref,
        class: cls,
        form_has_password: Boolean(info && info.form_has_password),
        form_has_card_fields: Boolean(info && info.form_has_card_fields),
        label: info && typeof info.label === "string" ? info.label : null,
        is_submit_control: Boolean(info && info.is_submit_control),
      });
    }
    return { live_page: true, url: pageUrl, bot_id: botId, fields };
  },

  // Automatic user location — internal plumbing for core's
  // get_current_location cascade (manager().call from
  // tools/browser.rs probe_geolocation) — NOT a registered bot
  // tool. Takes the normal QUEUED path and starts with
  // assertNotHeld like every bot page action. NEVER hydrates: with
  // no live page it answers {ok:false, code:"NO_PAGE"} from
  // liveBot() state only. With a live page it grants the geolocation
  // permission for the page's origin through the NORMAL browser
  // permission flow (CDP Browser.setPermission on the cached page
  // session; context.grantPermissions as fallback) and reads one
  // navigator.geolocation fix in-page. Results carry coordinates
  // only — labeling/storing happens in core.
  async geolocation(params) {
    const botId = botIdOf(params);
    assertNotHeld(botId);
    const b = liveBot(botId);
    if (!b || !pageOpen(b)) {
      return { ok: false, code: "NO_PAGE", bot_id: botId };
    }
    const page = b.page;
    let origin = null;
    try {
      const parsed = new URL(page.url());
      if (parsed.origin && parsed.origin !== "null") origin = parsed.origin;
    } catch {}
    // Grant the permission for this origin. Either path failing is
    // not fatal by itself: the in-page read below reports the real
    // outcome (PERMISSION_DENIED when no grant took effect).
    let granted = false;
    try {
      const session = await cdpSessionFor(botId, b);
      await withDeadline(
        session.send("Browser.setPermission", {
          permission: { name: "geolocation" },
          setting: "granted",
          ...(origin ? { origin } : {}),
        }),
        CDP_SEND_TIMEOUT_MS,
        "geolocation Browser.setPermission",
        "OP_TIMEOUT"
      );
      granted = true;
    } catch {}
    if (!granted) {
      try {
        await b.context.grantPermissions(
          ["geolocation"],
          origin ? { origin } : undefined,
        );
        granted = true;
      } catch {}
    }
    const result = await page
      .evaluate(
        () =>
          new Promise((resolve) => {
            if (!navigator.geolocation) {
              resolve({
                ok: false,
                code: "POSITION_UNAVAILABLE",
                message: "geolocation API unavailable on this page",
              });
              return;
            }
            navigator.geolocation.getCurrentPosition(
              (pos) =>
                resolve({
                  ok: true,
                  lat: pos.coords.latitude,
                  lon: pos.coords.longitude,
                  accuracy_m:
                    typeof pos.coords.accuracy === "number"
                      ? pos.coords.accuracy
                      : null,
                }),
              (err) => {
                const codes = {
                  1: "PERMISSION_DENIED",
                  2: "POSITION_UNAVAILABLE",
                  3: "TIMEOUT",
                };
                resolve({
                  ok: false,
                  code: codes[err.code] || "POSITION_UNAVAILABLE",
                  message: String(err.message || "").slice(0, 200),
                });
              },
              { timeout: 8000, maximumAge: 300000, enableHighAccuracy: false },
            );
          }),
      )
      .catch((e) => ({
        ok: false,
        code: "POSITION_UNAVAILABLE",
        message: String(e).slice(0, 200),
      }));
    return { ...result, bot_id: botId };
  },

  async close(params) {
    const botId = botIdOf(params);
    assertNotHeld(botId);
    // A page blocked on a dialog cannot be torn down cleanly;
    // dismiss it (the browser is going away anyway).
    const pend = pendingDialogs.get(botId);
    if (pend) {
      pendingDialogs.delete(botId);
      try {
        await pend.dialog.dismiss();
      } catch {}
    }
    const wasOpen = bots.has(botId);
    if (wasOpen) await coolToCold(botId);
    repeatTracker.delete(botId); // Q4: closing the computer clears its repeat streak
    return { closed: true, was_open: wasOpen };
  },

  // Resolve a JS dialog the page is blocked on (W3). accept=true
  // presses the dialog's affirmative button (for prompt dialogs,
  // `text` is the answer); accept=false dismisses (confirm ->
  // false, prompt -> null). Returns a fresh snapshot of the
  // unblocked page, flagged with what was handled.
  async dialog(params) {
    const botId = botIdOf(params);
    assertNotHeld(botId);
    const pend = pendingDialogs.get(botId);
    if (!pend) {
      throw new RpcError(
        -32015,
        "NO_DIALOG",
        "NO_DIALOG: no alert/confirm/prompt dialog is waiting on this bot's page"
      );
    }
    const accept = !params || params.accept !== false;
    const text = params && typeof params.text === "string" ? params.text : undefined;
    pendingDialogs.delete(botId);
    try {
      // Q4 (A-GAP-7): accept/dismiss are CDP sends with no deadline
      // of their own. 10s bounds them; on timeout the dialog is
      // re-registered as still pending (the page really is still
      // blocked on it), so the model can retry the resolve instead
      // of the dialog being orphaned.
      if (accept) {
        await withDeadline(pend.dialog.accept(text), DIALOG_OP_TIMEOUT_MS, "dialog accept", "OP_TIMEOUT");
      } else {
        await withDeadline(pend.dialog.dismiss(), DIALOG_OP_TIMEOUT_MS, "dialog dismiss", "OP_TIMEOUT");
      }
    } catch (e) {
      if (e instanceof RpcError && e.dataCode === "OP_TIMEOUT") {
        pendingDialogs.set(botId, pend);
      }
      throw internal(`dialog handling failed: ${String(e).slice(0, 300)}`);
    }
    const b = await botPageForRead(botId);
    const before = snapBaseline.get(botId) || null;
    await settle(botId, b.page);
    b.usedAt = Date.now();
    const snap = await takeSnapshot(botId, b.page);
    snap.dialog_handled = {
      type: pend.info.type,
      message: pend.info.message,
      action: accept ? "accepted" : "dismissed",
    };
    // Q4 (B-G2): resolving a dialog changes the page like any other
    // action — attach the change summary the other actions carry.
    const dialogChange = computeChange(before, snap);
    if (dialogChange) snap.change = dialogChange;
    scheduleSave(botId);
    return snap;
  },

  // Close the adopted popup tab and return to the page it was
  // opened from (W3).
  async tab_close(params) {
    const botId = botIdOf(params);
    assertNotHeld(botId);
    assertNoPendingDialog(botId);
    const b = liveBot(botId);
    if (!b || !pageOpen(b)) {
      throw new RpcError(-32004, "NO_PAGE", `bot "${botId}" has no page open — call browser_open first`);
    }
    const stack = pageStack.get(botId) || [];
    if (!stack.length) {
      throw new RpcError(
        -32016,
        "NO_TAB_TO_CLOSE",
        "NO_TAB_TO_CLOSE: the bot is on its original page — browser_close_tab only closes a tab that was opened from another page"
      );
    }
    const current = b.page;
    const back = stack.pop();
    if (!stack.length) pageStack.delete(botId);
    else pageStack.set(botId, stack);
    b.page = back;
    try {
      // Q4 (A-GAP-7): current.close() had no deadline of its own.
      // 10s bounds it; a failure stays swallowed as before (the
      // bot has already switched back to the previous page).
      await withDeadline(current.close(), TAB_CLOSE_TIMEOUT_MS, "tab close", "OP_TIMEOUT");
    } catch {}
    bumpPerceptionGen(botId);
    const tabBefore = snapBaseline.get(botId) || null;
    await settle(botId, b.page);
    b.usedAt = Date.now();
    const snap = await takeSnapshot(botId, b.page);
    snap.tab_closed = true;
    // Q4 (B-G2): closing a tab returns to the previous page — a
    // real change worth the same summary the other actions carry.
    const tabChange = computeChange(tabBefore, snap);
    if (tabChange) snap.change = tabChange;
    scheduleSave(botId);
    return snap;
  },

  // Upload a local file into an <input type=file> (W3). The path
  // policy (the file must live under the acting bot's own
  // directory, secret-shield scan of its bytes) is enforced by
  // core before this RPC is issued — the sidecar is the executor,
  // like fill_login is for vault credentials.
  async upload(params) {
    const botId = botIdOf(params);
    assertNotHeld(botId);
    assertFreshPerception(botId);
    assertNoPendingDialog(botId);
    const filePath = params && params.path;
    if (typeof filePath !== "string" || !filePath) {
      throw invalidParams("upload needs a string `path` to a local file");
    }
    const b = await botPageForRead(botId);
    const before = snapBaseline.get(botId) || null;
    // Q4 (B-G1/G8): same ladder as click, keyed by the file input's
    // stable identity + the uploaded file's base name.
    const uploadRef = params && params.ref;
    const uploadKey = actionKey(botId, "upload", uploadRef, safeUrl(b.page), `file:${filePath.split(/[\\/]/).pop()}`);
    repeatCheck(botId, uploadKey);
    let el;
    let regrounded = false;
    try {
      ({ el, regrounded } = await resolveRef(botId, b.page, uploadRef));
      const kind = await withDeadline(
        el.evaluate((n) => ({
          tag: n.tagName.toLowerCase(),
          type: String(n.getAttribute("type") || "").toLowerCase(),
        })),
        EVAL_TIMEOUT_MS,
        "upload kind evaluate",
        "ACTION_TIMEOUT"
      );
      if (!(kind.tag === "input" && kind.type === "file")) {
        throw new RpcError(
          -32005,
          "BAD_TARGET",
          `BAD_TARGET: ref "${params && params.ref}" is a <${kind.tag}${kind.type ? ` type=${kind.type}` : ""}>, not a file input — browser_upload only works on <input type="file"> elements`
        );
      }
      try {
        await el.setInputFiles(filePath, { timeout: 10_000 });
      } catch (e) {
        const msg = String(e);
        if (/does not exist|not found|ENOENT/i.test(msg)) {
          throw new RpcError(-32017, "FILE_NOT_FOUND", `FILE_NOT_FOUND: no file at ${JSON.stringify(filePath)} — create it first (e.g. with the file tools in the bot's own workspace)`);
        }
        throw internal(`upload failed: ${msg.slice(0, 300)}`);
      }
    } catch (e) {
      throw repeatTrackError(botId, uploadKey, e);
    }
    await settle(botId, b.page);
    b.usedAt = Date.now();
    const snap = await takeSnapshot(botId, b.page);
    if (regrounded) snap.regrounded = [params && params.ref];
    const change = computeChange(before, snap);
    if (change) snap.change = applyChangeLadder(botId, uploadKey, change);
    snap.uploaded = { file: filePath.split(/[\\/]/).pop() };
    scheduleSave(botId);
    return snap;
  },

  // Wait for a page condition instead of polling snapshots (W3):
  // `text` appearing anywhere in the main document's text, or a
  // `ref` resolving to a visible element. Bounded; the result is
  // a fresh snapshot flagged with whether the condition was met.
  async wait(params) {
    const botId = botIdOf(params);
    assertNotHeld(botId);
    const text = params && typeof params.text === "string" && params.text ? params.text : null;
    const ref = params && typeof params.ref === "string" && params.ref ? params.ref : null;
    if (!text && !ref) {
      throw invalidParams("wait needs a `text` to look for or a `ref` to watch");
    }
    const timeoutMs = Math.min(30_000, Math.max(500, Number(params && params.timeout_ms) || 10_000));
    const b = await botPageForRead(botId);
    const before = snapBaseline.get(botId) || null;
    // Q4 (B-G2/G8): waiting for the same unmet condition is a
    // repeatable action — keyed by the condition (text, capped, or
    // the watched element's stable identity). The 3rd consecutive
    // wait for the same unmet condition is refused.
    const waitRefFp = text ? null : registryFingerprint(botId, ref);
    const waitKey =
      `wait|${safeUrl(b.page) || ""}|` +
      (text
        ? `text:${text.slice(0, 80)}`
        : `ref:${waitRefFp ? fingerprintKey(waitRefFp) : `ref:${ref}`}`);
    repeatCheck(botId, waitKey);
    const started = Date.now();
    let found = false;
    while (Date.now() - started <= timeoutMs) {
      if (pendingDialogs.has(botId)) break;
      if (text) {
        // Q4 (audit §4, wait row): one hung poll evaluate used to
        // eat the whole wait timeout. Each poll is bounded at 5s;
        // a hung poll just counts as "not found this round".
        found = await withDeadline(
          b.page.evaluate((t) => ((document.body && document.body.innerText) || "").includes(t), text),
          5_000,
          "wait poll evaluate",
          "OP_TIMEOUT"
        ).catch(() => false);
      } else {
        try {
          const { el } = await resolveRef(botId, b.page, ref);
          found = await withDeadline(el.isVisible(), 5_000, "wait visibility check", "OP_TIMEOUT").catch(() => false);
        } catch {
          found = false;
        }
      }
      if (found) break;
      await sleepMs(300);
    }
    b.usedAt = Date.now();
    const snap = await takeSnapshot(botId, b.page);
    snap.wait = {
      condition: text ? { text } : { ref },
      found,
      waited_ms: Date.now() - started,
    };
    // Q4 (B-G2): a wait returns a snapshot like the other actions,
    // so it carries the same change summary; an unmet condition
    // feeds the ladder, a met one breaks the streak.
    const waitChange = computeChange(before, snap);
    if (waitChange) snap.change = waitChange;
    if (!found) {
      const count = repeatNote(botId, waitKey, "no_change", null);
      if (count >= 2 && snap.change && snap.change.nothing_changed) {
        snap.change.note =
          `waited for this condition ${count} times in a row without it appearing — ` +
          "stop waiting for it; check whether the page or the condition is wrong instead";
      }
    } else {
      repeatReset(botId);
    }
    return snap;
  },

  // Scroll the page viewport (Q4 follow-up, A-GAP-11): the bot had
  // no way to move through a long page — content below the fold was
  // only reachable by clicking something that scrolled for it. The
  // scroll is REAL: an in-page scrollBy/scrollTo on the live page
  // (fires scroll events and IntersectionObserver, so lazy-loaded
  // below-fold content actually loads), never a faked snapshot.
  // `behavior: "instant"` overrides a page's CSS smooth-scroll so
  // the landing position is deterministic when it is read back.
  // The result is a fresh snapshot like click's, plus `scroll`
  // metrics {before_y, after_y, viewport_h, page_h}.
  async scroll(params) {
    const botId = botIdOf(params);
    assertNotHeld(botId);
    assertNoPendingDialog(botId);
    const direction =
      params && params.direction !== undefined && params.direction !== null
        ? params.direction
        : "down";
    if (!["down", "up", "top", "bottom"].includes(direction)) {
      throw invalidParams(
        `scroll needs direction "down"|"up"|"top"|"bottom", got ${JSON.stringify(direction)}`
      );
    }
    let amount = null;
    if (params && params.amount !== undefined && params.amount !== null) {
      amount = Number(params.amount);
      if (!Number.isFinite(amount)) {
        throw invalidParams(`scroll amount must be a finite number of px, got ${JSON.stringify(params.amount)}`);
      }
      amount = Math.min(5000, Math.max(100, Math.round(amount)));
    }
    const b = await botPageForRead(botId);
    const before = snapBaseline.get(botId) || null;
    // Q4 ladder: keyed by method + page URL + direction — NEVER by
    // a ref (scroll has none) and not by amount, so inching down in
    // smaller steps does not evade the streak. Checked BEFORE the
    // scroll runs, like every other repeatable action.
    const scrollKey = `scroll|${safeUrl(b.page) || ""}|${direction}`;
    repeatCheck(botId, scrollKey);
    const metrics = () =>
      withDeadline(
        b.page.evaluate(() => ({
          y: Math.round(window.scrollY || document.documentElement.scrollTop || 0),
          viewport_h: window.innerHeight || 0,
          page_h: document.documentElement ? document.documentElement.scrollHeight : 0,
        })),
        SCROLL_TIMEOUT_MS,
        "scroll metrics",
        "OP_TIMEOUT"
      );
    const mBefore = await metrics();
    // top/bottom ignore `amount` (they are absolute); down/up move
    // by `amount`, defaulting to one viewport height.
    const step = amount !== null ? amount : mBefore.viewport_h || 900;
    await withDeadline(
      b.page.evaluate(
        ({ mode, delta }) => {
          const opts = { behavior: "instant" };
          if (mode === "top") window.scrollTo({ ...opts, top: 0 });
          else if (mode === "bottom") {
            window.scrollTo({
              ...opts,
              top: document.documentElement
                ? document.documentElement.scrollHeight
                : document.body
                  ? document.body.scrollHeight
                  : 0,
            });
          } else window.scrollBy({ ...opts, top: delta });
        },
        {
          mode: direction,
          delta: direction === "up" ? -step : step,
        }
      ),
      SCROLL_TIMEOUT_MS,
      "scroll",
      "ACTION_TIMEOUT"
    );
    await settle(botId, b.page);
    const mAfter = await metrics();
    b.usedAt = Date.now();
    const snap = await takeSnapshot(botId, b.page);
    snap.scroll = {
      before_y: mBefore.y,
      after_y: mAfter.y,
      viewport_h: mAfter.viewport_h,
      page_h: mAfter.page_h,
    };
    // `change` for a scroll is judged by the SCROLL's own outcome,
    // not only by the snapshot diff: on a static long page the DOM
    // is identical before and after a real scroll, so computeChange
    // alone would call a productive scroll "nothing_changed" and
    // feed the ladder a lie. Movement is a changed outcome (reset
    // the streak); no movement (already at the bottom/top) is the
    // no-change outcome the ladder counts, with the standard
    // escalation from applyChangeLadder.
    const moved = mAfter.y !== mBefore.y;
    let change = computeChange(before, snap);
    if (moved) {
      if (!change || change.nothing_changed) change = {};
      delete change.note;
      change.scrolled = { from_y: mBefore.y, to_y: mAfter.y };
    } else {
      if (!change) change = {};
      change.nothing_changed = true;
      change.note =
        direction === "down" || direction === "bottom"
          ? "scrolling produced no movement — the page is already at the bottom; if the content you want is not visible, try a different page or approach instead of scrolling again"
          : "scrolling produced no movement — the page is already at the top; if the content you want is not visible, try a different page or approach instead of scrolling again";
    }
    snap.change = applyChangeLadder(botId, scrollKey, change);
    scheduleSave(botId);
    return snap;
  },

  // Bot keyboard shortcut: press ONE key (a Playwright key name —
  // "c", "Enter", "Escape", "Tab", …) on the bot's own page and
  // return the fresh snapshot, like click/type/scroll do. Some web
  // apps expose a panel only through a keyboard shortcut because
  // their toolbar buttons do not accept synthetic clicks (measured
  // live on Jitsi: the chat toggle times out for both this sidecar
  // and a plain Playwright client, while pressing "c" opens the
  // chat panel). This is a BOT action under the same one-driver
  // barrier as every other bot action — it is NOT the human
  // takeover `input` RPC, which stays INPUT_NOT_HELD-gated and is
  // untouched here. No repeat ladder: a key press is judged by the
  // snapshot the caller reads next, and meeting flows press it at
  // most once per setup attempt.
  async key(params) {
    const botId = botIdOf(params);
    assertNotHeld(botId);
    assertNoPendingDialog(botId);
    const key = params && params.key;
    if (typeof key !== "string" || key.trim() === "" || key.length > 64) {
      throw invalidParams(
        `key needs a non-empty Playwright key name (max 64 chars), got ${JSON.stringify(key)}`
      );
    }
    const b = await botPageForRead(botId);
    try {
      // Same watchdog the `type` submit path uses for its Enter
      // keystroke: a key press either lands at once or the
      // renderer is wedged — it must not wait out the outer
      // deadline.
      await withDeadline(
        b.page.keyboard.press(key),
        KEY_PRESS_TIMEOUT_MS,
        "key press",
        "ACTION_TIMEOUT"
      );
    } catch (e) {
      throw actionError("key", e);
    }
    await settle(botId, b.page);
    b.usedAt = Date.now();
    const snap = await takeSnapshot(botId, b.page);
    snap.key_pressed = key;
    scheduleSave(botId);
    return snap;
  },

  // Meeting audio (see the capture block above `botIdOf`): install
  // the passive RTCPeerConnection hook on the bot's context.
  // Idempotent per context. Core calls this BEFORE opening the
  // meeting page — an init script only reaches pages created after
  // it is installed. Fixed-purpose and internal: no model tool maps
  // to it, and it never touches the bot's own mic/camera.
  async audio_arm(params) {
    const botId = botIdOf(params);
    assertNotHeld(botId);
    const entry = await ensureBot(botId);
    if (meetingAudioArmed.has(entry.context)) {
      return { state: "armed", already_armed: true };
    }
    await withDeadline(
      entry.context.addInitScript(diasMeetingAudioInit),
      OP_TIMEOUT_MS,
      "audio_arm addInitScript",
      "OP_TIMEOUT"
    );
    meetingAudioArmed.add(entry.context);
    return { state: "armed", already_armed: false };
  },

  // Build the capture pipeline in the bot's current (meeting) page
  // and report what is actually true about it: `active` only when
  // the AudioContext is running AND at least one remote audio track
  // is connected; `unavailable` when no track showed up in the
  // settle window; `failed` when the context cannot run at all.
  async audio_start(params) {
    const botId = botIdOf(params);
    assertNotHeld(botId);
    assertNoPendingDialog(botId);
    const raw = params && params.chunk_secs;
    const chunkSecs =
      typeof raw === "number" && Number.isFinite(raw)
        ? Math.min(60, Math.max(2, Math.round(raw)))
        : 15;
    const b = await botPageForRead(botId);
    let stats;
    try {
      // The settle window inside the page waits up to ~5s for the
      // context/tracks, so the deadline here is wider than the
      // standard op deadline.
      stats = await withDeadline(
        b.page.evaluate(meetingAudioStartInPage, chunkSecs),
        20_000,
        "audio_start evaluate",
        "OP_TIMEOUT"
      );
    } catch (e) {
      throw actionError("audio_start", e);
    }
    b.usedAt = Date.now();
    return stats;
  },

  // Drain the page buffer of WAV chunks. Read-only against the
  // meeting session, so a bot with no live page gets an honest
  // `unavailable` report instead of an error — the meeting watch
  // polls this on a timer and must not die on a closed tab.
  async audio_poll(params) {
    const botId = botIdOf(params);
    const b = liveBot(botId);
    if (!b || !pageOpen(b)) {
      return {
        chunks: [],
        stats: {
          state: "unavailable",
          tracks: 0,
          ctx_state: null,
          emitted: 0,
          dropped: 0,
          buffered: 0,
          error: "the bot has no live meeting page to poll",
        },
      };
    }
    const out = await withDeadline(
      b.page.evaluate(meetingAudioPollInPage),
      OP_TIMEOUT_MS,
      "audio_poll evaluate",
      "OP_TIMEOUT"
    );
    b.usedAt = Date.now();
    return out;
  },

  // Stop the pipeline, flush the tail chunk, and drain what is
  // left. Same honest-unavailable contract as audio_poll: stopping
  // a meeting whose tab is already gone is not an error.
  async audio_stop(params) {
    const botId = botIdOf(params);
    const b = liveBot(botId);
    if (!b || !pageOpen(b)) {
      return {
        chunks: [],
        stats: {
          state: "unavailable",
          tracks: 0,
          ctx_state: null,
          emitted: 0,
          dropped: 0,
          buffered: 0,
          error: "the bot has no live meeting page to stop",
        },
      };
    }
    const out = await withDeadline(
      b.page.evaluate(meetingAudioStopInPage),
      OP_TIMEOUT_MS,
      "audio_stop evaluate",
      "OP_TIMEOUT"
    );
    b.usedAt = Date.now();
    return out;
  },

  // PERMANENT removal of one bot's computer (bot deletion in core):
  // unlike `close`, nothing is saved and nothing is kept — the live
  // context is closed without a state save, every in-memory record
  // for the bot is dropped, and its on-disk browser profile dir
  // (profileDir: storage-state.json + profile.json) is deleted.
  // Downloads and any other files under bots/<id>/ are NOT touched
  // (they belong to other subsystems). Idempotent: purging a bot
  // that does not exist succeeds quietly.
  async purge(params) {
    const botId = botIdOf(params);
    const timer = saveTimers.get(botId);
    if (timer) {
      clearTimeout(timer);
      saveTimers.delete(botId);
    }
    const b = bots.get(botId) || null;
    const wasLive = Boolean(b);
    if (b) {
      const shard = b.shard;
      await stopViewQuiet(b);
      bots.delete(botId);
      if (shard) shard.botIds.delete(botId);
      try {
        await withDeadline(b.context.close(), OP_TIMEOUT_MS, "purge context.close()", "OP_TIMEOUT");
      } catch {}
      if (shard) {
        try {
          await maybeCloseShard(shard);
        } catch {}
      }
    }
    lastUrls.delete(botId);
    controlHeld.delete(botId);
    helpRequests.delete(botId);
    lastHelpResolutions.delete(botId);
    perceptionGen.delete(botId);
    perceptionIssuedGen.delete(botId);
    refRegistry.delete(botId);
    snapBaseline.delete(botId);
    repeatTracker.delete(botId); // Q4: a purged bot's repeat streak dies with it
    shardCapOverrides.delete(botId);
    const purgePend = pendingDialogs.get(botId);
    if (purgePend) {
      pendingDialogs.delete(botId);
      try {
        await purgePend.dialog.dismiss();
      } catch {}
    }
    pageStack.delete(botId);
    pendingTabNotes.delete(botId);
    passwordProbeRecords.delete(botId);
    for (let i = downloadRecords.length - 1; i >= 0; i--) {
      if (downloadRecords[i].bot_id === botId) downloadRecords.splice(i, 1);
    }
    // Truthful report: a profile counts as removed only if it
    // existed before the attempt AND is gone after it — the old
    // code reported the pre-delete existence, so a swallowed
    // rmSync failure still claimed success. An rmSync failure
    // remains non-throwing (purge stays idempotent); it just
    // reports false when the dir is in fact still there, and a
    // bot that never had a profile still reports false.
    let profileRemoved = false;
    try {
      const dir = profileDir(botId);
      const existedBefore = fs.existsSync(dir);
      try {
        fs.rmSync(dir, { recursive: true, force: true });
      } catch {}
      profileRemoved = existedBefore && !fs.existsSync(dir);
    } catch {}
    return { purged: true, bot_id: botId, was_live: wasLive, profile_removed: profileRemoved };
  },

  // --- live view + takeover (v2) -------------------------------------

  async view_start(params) {
    const botId = botIdOf(params);
    // Resolve the page WITHOUT navigating first: a cold/warm bot's
    // rehydration navigation used to run BEFORE the screencast
    // started, so the viewer stared at a spinner for the whole
    // re-navigation (measured: goto 0.7–5 s of the cold-view chain).
    // Now the screencast attaches to the fresh page first — the
    // first frame (blank / loading) lands in ~100 ms — and the
    // restore navigation streams live underneath it. The restore
    // itself is unchanged (SSRF-guarded goto, errors swallowed
    // exactly like botPageForRead's rehydration).
    let b = liveBot(botId);
    let restoreUrl = null;
    if (b && pageOpen(b)) {
      // Hot: nothing to restore.
    } else if (!botHasHistory(botId)) {
      // Nothing to reopen: viewing a fresh blank page is still a view.
      b = await ensureBotPage(botId);
    } else {
      b = await ensureBotPage(botId);
      restoreUrl = lastUrls.get(botId) || null;
    }
    await attachScreencast(botId, b);
    if (restoreUrl) {
      try {
        await gotoWithSsrfGuard(b, restoreUrl, { waitUntil: "domcontentloaded", timeout: NAV_TIMEOUT_MS });
        await settle(botId, b.page);
      } catch (e) {
        console.error(
          `browser: restore navigation for bot "${botId}" to ${restoreUrl} failed (${String(e).slice(0, 200)}); continuing with the fresh page`
        );
      }
    }
    b.usedAt = Date.now();
    return { viewing: true, bot_id: botId };
  },

  // Turn-start pre-warm (WS-A): launch the bot's persistent context
  // (warm tier — no page, no navigation) so a later browser_open /
  // view_start skips the Chromium launch. Fire-and-forget from
  // core's perspective; the context is a normal pool entry, reaped
  // by the usual idle sweep (warm -> cold after WARM_IDLE_MS) and
  // bounded by the warm cap. Deliberately does NOT refresh usedAt
  // for an already-live bot: a warmup must not keep a browser alive
  // indefinitely for a bot that never actually browses.
  async warmup(params) {
    const botId = botIdOf(params);
    const wasLive = Boolean(liveBot(botId));
    const b = await ensureBot(botId);
    return { warmed: true, bot_id: botId, tier: tierOf(b), already_live: wasLive };
  },

  async view_stop(params) {
    const botId = botIdOf(params);
    const b = liveBot(botId);
    if (b && b.viewing) {
      b.viewing = false;
      if (b.cdp) {
        try {
          await b.cdp.send("Page.stopScreencast");
        } catch {}
      }
    }
    return { viewing: false, bot_id: botId };
  },

  async input(params) {
    const botId = botIdOf(params);
    // Takeover D1: human input is only legitimate while the human
    // actually holds this bot's wheel. Until now only the desktop
    // UI gated this (its heldRef); any other local caller of this
    // RPC could inject mouse/keys into the bot's page at any time.
    // Refuse server-side, before any payload validation, so an
    // unheld input is INPUT_NOT_HELD whatever it carries. (The Rust
    // view route checks its own viewer bookkeeping too, as
    // defense-in-depth; this map is the authoritative gate.)
    if (!controlHeld.get(botId)) {
      throw new RpcError(
        -32001,
        "INPUT_NOT_HELD",
        "INPUT_NOT_HELD: human input is refused unless the user is holding " +
          "control of this bot's browser — take control first"
      );
    }
    const kind = params && params.kind;
    if (kind !== "mouse" && kind !== "key") {
      throw invalidParams(
        `input needs kind "mouse" or "key", got ${JSON.stringify(kind)}`
      );
    }
    const b = await botPageForRead(botId);
    const session = await cdpSessionFor(botId, b);
    if (kind === "mouse") {
      const types = {
        down: "mousePressed",
        up: "mouseReleased",
        move: "mouseMoved",
        wheel: "mouseWheel",
      };
      const type = types[params.action];
      if (!type) {
        throw invalidParams(
          `mouse input needs action down|up|move|wheel, got ${JSON.stringify(params.action)}`
        );
      }
      const x = Number(params.x);
      const y = Number(params.y);
      if (!Number.isFinite(x) || !Number.isFinite(y)) {
        throw invalidParams("mouse input needs finite numeric x and y");
      }
      const ev = { type, x, y, modifiers: 0 };
      if (params.action === "down" || params.action === "up") {
        ev.button =
          typeof params.button === "string" ? params.button : "left";
        if (params.action === "down") ev.clickCount = 1;
      } else if (params.action === "move") {
        ev.button = "none";
      } else if (params.action === "wheel") {
        ev.deltaX = Number(params.deltaX) || 0;
        ev.deltaY = Number(params.deltaY) || 0;
      }
      await withDeadline(
        session.send("Input.dispatchMouseEvent", ev),
        CDP_SEND_TIMEOUT_MS,
        "input dispatchMouseEvent",
        "OP_TIMEOUT"
      );
    } else {
      const key = params.key;
      if (typeof key !== "string" || !key) {
        throw invalidParams("key input needs a non-empty string `key`");
      }
      const down = { type: "keyDown", key, modifiers: 0 };
      // `text` is what makes a key press actually type a character
      // (and lets Enter inside a form submit it, Tab move focus...).
      if (typeof params.text === "string" && params.text) {
        down.text = params.text;
      }
      await withDeadline(
        session.send("Input.dispatchKeyEvent", down),
        CDP_SEND_TIMEOUT_MS,
        "input dispatchKeyEvent (down)",
        "OP_TIMEOUT"
      );
      await withDeadline(
        session.send("Input.dispatchKeyEvent", {
          type: "keyUp",
          key,
          modifiers: 0,
        }),
        CDP_SEND_TIMEOUT_MS,
        "input dispatchKeyEvent (up)",
        "OP_TIMEOUT"
      );
    }
    b.usedAt = Date.now();
    return { ok: true, bot_id: botId };
  },

  async control_set(params) {
    const botId = botIdOf(params);
    const held = Boolean(params && params.held);
    // Wave 6: an optional hand-back outcome on release. It is only
    // meaningful on a release (held=false); when present it must be
    // exactly "done" or "skipped" — anything else is a caller bug
    // and is refused rather than silently recorded as a lie.
    const helpOutcome = params ? params.help_outcome : undefined;
    if (helpOutcome !== undefined && helpOutcome !== null) {
      if (held || (helpOutcome !== "done" && helpOutcome !== "skipped")) {
        throw invalidParams(
          `control_set help_outcome must be "done" or "skipped" on a release, got ${JSON.stringify(helpOutcome)}`
        );
      }
    }
    const wasHeld = controlHeld.get(botId) === true;
    if (held) {
      controlHeld.set(botId, true);
    } else {
      controlHeld.delete(botId);
      // Wave 6: record HOW a pending help request ended, but only
      // when the release actually carries an outcome AND a request
      // is pending right now. An outcome with nothing pending
      // records nothing (there is no step to have done/skipped),
      // and an unmarked release records nothing either.
      const pending = helpRequests.get(botId);
      if (pending && helpOutcome) {
        lastHelpResolutions.set(botId, {
          outcome: helpOutcome,
          reason: pending.reason,
          at_ms: Date.now(),
        });
      }
      // Releasing control implies the help request (if any) is
      // resolved: the human came, drove, and handed the wheel back.
      helpRequests.delete(botId);
    }
    // Takeover D3: a hold transition in EITHER direction bumps the
    // bot's perception epoch, invalidating every ref issued before
    // it. (A redundant set/release that changes nothing is not a
    // transition and does not bump: nothing changed hands.)
    if (held !== wasHeld) bumpPerceptionGen(botId);
    return { bot_id: botId, held };
  },

  async help_set(params) {
    const botId = botIdOf(params);
    const reason = params ? params.reason : undefined;
    if (reason === null || reason === undefined) {
      helpRequests.delete(botId);
      return { bot_id: botId, help: null };
    }
    if (typeof reason !== "string" || !reason.trim()) {
      throw invalidParams(
        "help_set needs a non-empty string `reason`, or null to clear"
      );
    }
    const entry = { reason, since_ms: Date.now() };
    helpRequests.set(botId, entry);
    return { bot_id: botId, help: entry };
  },

  async fill_login(params) {
    const botId = botIdOf(params);
    assertNotHeld(botId);
    // fill_login carries no ref, but it acts on the page the bot
    // last perceived (and spends vault credentials there): the
    // same freshness rule applies — after a hold cycle the bot
    // must re-perceive the page with a fresh snapshot first.
    assertFreshPerception(botId);
    const username = params && params.username;
    const password = params && params.password;
    if (typeof username !== "string" || typeof password !== "string") {
      throw invalidParams("fill_login needs string `username` and `password`");
    }
    // SECRECY RULE: `username`/`password` are vault values in transit.
    // They are used only as fill() arguments below — never logged,
    // never written to disk, never included in any result, snapshot
    // or status field. (Error paths above and below interpolate only
    // bot ids and element tags, never these values; the snapshot
    // builder additionally omits password-field values by design.)
    const b = await botPageForRead(botId);
    // Q4 (B-G4): a login fill has no ref, so it is keyed by the page
    // URL alone; repeating it on a page with no login form is a
    // deterministic failure worth refusing after two tries.
    const fillLoginKey = `fill_login|${safeUrl(b.page) || ""}`;
    repeatCheck(botId, fillLoginKey);
    try {
      const found = await b.page.evaluateHandle(findLoginFieldsInPage);
      const userProp = await found.getProperty("username");
      const passProp = await found.getProperty("password");
      const userEl = userProp.asElement();
      const passEl = passProp.asElement();
      if (!passEl) {
        throw new RpcError(
          -32006,
          "NO_LOGIN_FORM",
          `bot "${botId}"'s page has no visible password field to fill — open the login page first`
        );
      }
      if (!userEl) {
        throw new RpcError(
          -32006,
          "NO_LOGIN_FORM",
          `bot "${botId}"'s page has a password field but no visible text/email field before it`
        );
      }
      try {
        // fill() dispatches the same input events as `type`, so
        // framework-controlled forms (React/Vue) register the values.
        await userEl.fill(username, { timeout: 10_000 });
        await passEl.fill(password, { timeout: 10_000 });
      } catch (e) {
        // Q4 (A-GAP-4): route through actionError, not internal() — a
        // fill that times out must reach the model as ACTION_TIMEOUT
        // with its next-step guidance, not as a bare INTERNAL.
        throw actionError("fill_login", e);
      }
    } catch (e) {
      throw repeatTrackError(botId, fillLoginKey, e);
    }
    // A successful fill breaks any streak.
    repeatReset(botId);
    b.usedAt = Date.now();
    return { filled: true, bot_id: botId, fields: ["username", "password"] };
  },

  // Internal plumbing (Part B): set or clear one bot's RSS cap
  // override used by the watchdog allowance. cap_mb null clears.
  // NOT a bot tool — core calls it when a bot enters/leaves a
  // meeting so a meeting shard gets a larger, explicit allowance.
  async shard_cap(params) {
    const botId = botIdOf(params);
    const cap = params ? params.cap_mb : undefined;
    if (cap === null || cap === undefined) {
      shardCapOverrides.delete(botId);
      return { bot_id: botId, cap_mb: null };
    }
    if (typeof cap !== "number" || !Number.isFinite(cap) || cap <= 0 || cap > 1_000_000) {
      throw invalidParams(`shard_cap needs cap_mb as a positive number or null, got ${JSON.stringify(cap)}`);
    }
    shardCapOverrides.set(botId, cap);
    return { bot_id: botId, cap_mb: cap };
  },

  async status() {
    const live = [];
    let hot = 0;
    let warm = 0;
    for (const [bot_id, b] of bots) {
      const hasPage = pageOpen(b);
      if (hasPage) hot += 1;
      else warm += 1;
      // Current page title (null when there is no page or the
      // title cannot be read) — a local call on an already-open
      // page; it never navigates.
      let title = null;
      if (hasPage) {
        try {
          title = await b.page.title();
        } catch {
          title = null;
        }
      }
      const item = {
        bot_id,
        tier: tierOf(b),
        has_page: hasPage,
        // Live pages in this bot's context (working page + popup
        // stack): the number MAX_PAGES_PER_BOT bounds, surfaced so
        // the cap's effect is measurable from outside.
        pages_open: b.context.pages().filter((p) => !p.isClosed()).length,
        title,
        used_at_ms: b.usedAt,
        control_held: controlHeld.get(bot_id) === true,
        help: helpRequests.get(bot_id) || null,
        last_help_resolution: lastHelpResolutions.get(bot_id) || null,
      };
      const url = (hasPage && safeUrl(b.page)) || lastUrls.get(bot_id);
      if (url) item.last_url = url;
      live.push(item);
    }
    const cold = coldBotIds();
    return {
      bots: live,
      cold_bots: cold,
      // Additive per-cold-bot detail (last persisted URL + saved
      // session mtime) so consumers can render an idle bot's
      // computer honestly; `cold_bots` above stays a plain id list.
      cold_details: coldBotDetails(),
      // Help/control state also exists for cold bots (it survives
      // cooling), so it is surfaced pool-wide, not only per live bot.
      help_requests: [...helpRequests].map(([bot_id, h]) => ({
        bot_id,
        reason: h.reason,
        since_ms: h.since_ms,
      })),
      control_held_bots: [...controlHeld.keys()],
      // Wave 6: hand-back resolutions pool-wide too (a cold bot has
      // no live entry above but its resolution still happened).
      last_help_resolutions: [...lastHelpResolutions].map(([bot_id, r]) => ({
        bot_id,
        outcome: r.outcome,
        reason: r.reason,
        at_ms: r.at_ms,
      })),
      downloads: downloadRecords.slice(),
      shards: shards.length,
      // Per-shard memory/identity detail (the top-level `shards`
      // stays a plain count for existing consumers). rss_mb is the
      // shard's process-tree RSS at the last measured sweep, or
      // null where measurement is unavailable.
      shard_details: shards.map((s) => ({
        pid: s.pid,
        rss_mb: s.rssMb != null ? s.rssMb : null,
        age_ms: Date.now() - s.startedAt,
        bots: [...s.botIds],
      })),
      pool_rss_mb: lastPoolRssMb,
      pool_rss_budget_mb: POOL_RSS_BUDGET_MB,
      recycles: {
        total: recycleStats.total,
        last_at_ms: recycleStats.last_at_ms,
        last_reason: recycleStats.last_reason,
        // Q4 (C-G5): the last CALL_TIMEOUT teardown — the
        // correlation id that joins the timeout trace to this
        // recycle trace. Null until the first wedged teardown.
        last_wedged_correlation_id: lastWedgedTeardown.correlation_id,
        last_wedged_bot_id: lastWedgedTeardown.bot_id,
        last_wedged_at_ms: lastWedgedTeardown.at_ms,
      },
      caps: { hot: CAPS.hot, warm: CAPS.warm },
      counts: { hot, warm, cold: cold.length, live: live.length },
    };
  },
};

// ---------------------------------------------------------------------------
// Main loop: line-delimited JSON-RPC on stdin/stdout. Everything —
// requests, the idle sweep, debounced state saves — is serialized on
// one promise queue: pool state is never mutated concurrently. The
// single exception is the fast lane above (status reads, screencast
// attach for an already-hot bot, and the map-only control_set /
// help_set mutations), which only touches per-entry view state and
// the hold/help maps under the guards documented in tryFastLane.
// ---------------------------------------------------------------------------
function send(obj) {
  if (stdoutGone) return;
  try {
    process.stdout.write(JSON.stringify(obj) + "\n");
  } catch {
    stdoutGone = true; // the async 'error' handler below does the shutdown
  }
}
let stdoutGone = false;

let queue = Promise.resolve();
// What the queue is executing right now (an RPC method name, or a
// background label: "sweep" / "save" / "teardown"). The view/status
// fast lane below consults it: a fast-lane attach is only safe
// while the running step cannot tear a page down.
let activeQueueLabel = null;
// Steps that are ENQUEUED but not yet running ({label, botId}), in
// queue order. The fast lane consults this too (Finding 2): a
// lifecycle step already queued behind the running step — a purge
// about to delete the bot, a close about to cool it — must veto
// optimistic answers for that bot, or view_start/status would
// report a live view the queued step is about to tear down (and a
// queued-path view_start after a purge would then "revive" the bot
// with a fresh empty profile).
const queuedSteps = [];
function enqueue(fn, label = "background", botId = null) {
  const step = { label, botId };
  queuedSteps.push(step);
  queue = queue.then(async () => {
    const idx = queuedSteps.indexOf(step);
    if (idx !== -1) queuedSteps.splice(idx, 1);
    const prev = activeQueueLabel;
    activeQueueLabel = label;
    try {
      await fn();
    } catch (e) {
      console.error(`browser: background step failed: ${String(e).slice(0, 300)}`);
    } finally {
      activeQueueLabel = prev;
    }
  });
  return queue;
}

// Labels whose QUEUED presence vetoes fast-lane optimism: lifecycle
// steps that tear a bot's page/context/profile down. view_start is
// vetoed per-bot (a queued view_stop for the same bot also vetoes:
// it would stop the view the fast lane just claimed to start);
// status is pool-wide, so any queued lifecycle step vetoes it.
const QUEUED_LIFECYCLE_LABELS = new Set(["close", "purge", "teardown"]);
function queuedLifecyclePending(botId) {
  return queuedSteps.some(
    (s) =>
      QUEUED_LIFECYCLE_LABELS.has(s.label) &&
      (botId == null || s.botId === botId || s.botId == null)
  );
}
function queuedViewVeto(botId) {
  return queuedSteps.some(
    (s) =>
      s.botId === botId &&
      (QUEUED_LIFECYCLE_LABELS.has(s.label) || s.label === "view_stop")
  );
}

// Queue labels under which a concurrent view attach is safe: page
// operations use the page but never close it or its context (the
// one destructive step inside them — LRU eviction of OTHER bots in
// ensureBot/ensureBotPage — runs before the caller's own page work
// and stops any view it kills via stopViewQuiet, and a failed
// attach falls back to the queued path). Everything else (close,
// purge, warmup's context creation, sweep/save/teardown) blocks
// the fast lane: the call simply takes the normal queued path.
const FAST_LANE_SAFE_LABELS = new Set([
  "open", "snapshot", "screenshot", "page_html", "click", "click_at", "drag", "type", "scroll", "key", "fill_login", "input",
  "view_start", "view_stop", "status", "control_set", "help_set",
  // "save" only snapshots storage state (no page/context teardown);
  // "sweep" never cools a bot that is being viewed (see runSweep),
  // and an attach racing another bot's cooling fails cleanly into
  // the queued fallback.
  "save", "sweep",
]);
function fastLaneClear() {
  return activeQueueLabel === null || FAST_LANE_SAFE_LABELS.has(activeQueueLabel);
}

// Fast lane for the calls on the user's wait path:
//   * status — read-only (page titles + disk scans); safe to run
//     concurrently with any queued step.
//   * control_set / help_set — map-only mutations (see the D2 note
//     in the body); a take must land the moment the user asks.
//   * view_start for a bot that is ALREADY hot (live entry, page
//     open): only attaches a CDP screencast — the exact work that
//     used to wait behind in-flight bot navigations (measured
//     queue_wait up to 71.9 s behind a 60 s-timeout open). Any
//     doubt (bot not hot, a lifecycle step running, attach error,
//     entry changed mid-attach) declines the lane and the caller
//     falls back to the queued handler, which owns the full
//     semantics (rehydration, NO_PAGE, lifecycle).
// Returns true when the request was answered here.
async function tryFastLane(req, sendRaw) {
  const method = req.method;
  const startedAt = TIMING ? performance.now() : 0;
  // Takeover D2: control_set / help_set are fast-lane too. A take
  // that had to wait in the serialized queue behind a long
  // in-flight bot call (a 60 s navigation) was a take that landed
  // far too late — the user asked for the wheel NOW. These two
  // handlers only touch their own per-bot maps (controlHeld /
  // helpRequests, plus the perception-generation counters), and
  // their bodies contain no awaits, so invoking one here mutates
  // that state atomically (JS run-to-completion) before any queued
  // step can interleave. An action already executing still
  // completes (physical limit); the barrier applies from the
  // moment the flag lands, so the NEXT action sees it. Errors from
  // these handlers are deterministic validation failures — final
  // answers, sent here in the queued path's exact shape.
  if (method === "control_set" || method === "help_set") {
    try {
      const result = await withDeadline(
        handlers[method](req.params || {}),
        CALL_TIMEOUT_MS,
        `method "${method}"`,
        "CALL_TIMEOUT"
      );
      sendRaw({ jsonrpc: "2.0", id: req.id, result });
      if (TIMING) tlog("rpc.fastlane", startedAt, `method=${method}`);
    } catch (e) {
      const err =
        e instanceof RpcError
          ? { code: e.rpcCode, message: e.message, data: { code: e.dataCode } }
          : { code: -32000, message: String(e).slice(0, 400), data: { code: "INTERNAL" } };
      sendRaw({ jsonrpc: "2.0", id: req.id, error: err });
      if (TIMING) tlog("rpc.fastlane_error", startedAt, `method=${method}`);
    }
    return true;
  }
  if (method !== "view_start" && method !== "status") return false;
  try {
    if (method === "status") {
      // Pool-wide payload: a lifecycle step queued for ANY bot
      // would make the optimistic answer stale on arrival (the bot
      // it reports live is about to be closed/purged/torn down).
      if (queuedLifecyclePending(null)) return false;
      const result = await withDeadline(handlers.status(req.params || {}), CALL_TIMEOUT_MS, `method "status"`, "CALL_TIMEOUT");
      sendRaw({ jsonrpc: "2.0", id: req.id, result });
      if (TIMING) tlog("rpc.fastlane", startedAt, "method=status");
      return true;
    }
    if (!fastLaneClear()) return false;
    const botId = botIdOf(req.params || {});
    // A lifecycle step (or view_stop) for THIS bot is already
    // queued behind the running step: do not claim a view that step
    // is about to tear down — take the queued path, which runs
    // after it and answers with the post-lifecycle truth.
    if (queuedViewVeto(botId)) return false;
    const b = liveBot(botId);
    if (!b || !pageOpen(b)) return false;
    await withDeadline(attachScreencast(botId, b), OP_TIMEOUT_MS, "fast-lane screencast attach", "OP_TIMEOUT");
    // The world may have moved during the attach (the running step
    // finished and a queued close/purge/sweep step started): if
    // this entry is no longer the live one, or its page is gone,
    // the attach did not take effect — undo and let the queued
    // handler answer truthfully instead of claiming a view that
    // is not streaming.
    if (liveBot(botId) !== b || !pageOpen(b) || !b.viewing) {
      await stopViewQuiet(b).catch(() => {});
      return false;
    }
    b.usedAt = Date.now();
    sendRaw({ jsonrpc: "2.0", id: req.id, result: { viewing: true, bot_id: botId } });
    if (TIMING) tlog("rpc.fastlane", startedAt, `method=view_start bot=${botId}`);
    return true;
  } catch (e) {
    // Attach failed (e.g. the page closed mid-attach): clean up a
    // possibly half-started view, then let the queued path answer.
    // Guard (Finding 3): if a CONCURRENT consumer's attach is live
    // (viewing) or still in flight (attachPromise) on the shared
    // session, this consumer's failure must NOT detach it — the
    // shared stream is not ours to tear down.
    try {
      const botId = botIdOf(req.params || {});
      const b = liveBot(botId);
      if (b && method === "view_start" && !b.viewing && !b.attachPromise) {
        await stopViewQuiet(b).catch(() => {});
      }
    } catch {}
    if (TIMING) tlog("rpc.fastlane_decline", startedAt, `method=${method} err=${String(e).slice(0, 120)}`);
    return false;
  }
}

function handleLine(line) {
  const trimmed = line.trim();
  if (!trimmed) return;
  let req;
  try {
    req = JSON.parse(trimmed);
  } catch {
    return; // not JSON — ignore, like the MCP client's reader does
  }
  const id = req.id;
  const method = req.method;
  const enqueuedAt = TIMING ? performance.now() : 0;
  // F2: wall-clock enqueue stamp for the queue-wait deadline below
  // (the TIMING stamp above is performance.now() and only exists
  // when timing is on; this one always exists).
  const enqueuedAtMs = Date.now();
  // Fast lane (view_start on a hot bot, status, control_set,
  // help_set): answered outside the queue when safe — see
  // tryFastLane. A decline falls through to the normal queued path
  // below, unchanged.
  if (
    id !== undefined &&
    (method === "view_start" ||
      method === "status" ||
      method === "control_set" ||
      method === "help_set")
  ) {
    void tryFastLane(req, send).then((handled) => {
      if (!handled) enqueueQueuedRequest(req, enqueuedAt, enqueuedAtMs);
    });
    return;
  }
  enqueueQueuedRequest(req, enqueuedAt, enqueuedAtMs);
}

// ---------------------------------------------------------------------------
// Q4 follow-up (A-GAP-5): disciplined retry for timeouts. The Q4
// watchdogs made a hung action FAIL FAST, but the model still had
// to spend a whole extra step re-issuing a read that a transient
// renderer stall had eaten. This wrapper retries the handler
// execution itself, inside the queued path, under strict rules:
//
//   * AT MOST ONE retry (RETRY_TIMEOUT_MAX), and only when the
//     failure is a timeout: dataCode ACTION_TIMEOUT / OP_TIMEOUT /
//     CALL_TIMEOUT. Any other error is final on the first attempt.
//   * WHITELIST ONLY: `snapshot` and `status` — pure reads that
//     change no page or pool state, so re-running them cannot
//     duplicate an effect. State-changing actions (click, type,
//     input, dialog, upload, fill_login, open, scroll, key, close,
//     purge, ...) are NEVER retried: after a timeout their state
//     is UNKNOWABLE — the action may already have landed before
//     the renderer wedged — and a blind repeat could double the
//     effect (a second click, a second submit). `open` is excluded
//     for a second reason too: its 75s navigation budget leaves no
//     room for 75s x 2 inside core's 90s RPC deadline.
//   * LADDER BOUNDARY (hard): a system retry is ONE logical call.
//     The repeat ladder must see only the final outcome, once. The
//     wrapper does no ladder accounting itself, and the whitelist
//     is exactly the set of handlers that perform no repeat-streak
//     counting (status: none at all; snapshot: only clearing an
//     error streak, and only on success) — so an internal attempt
//     can neither increment nor escalate a streak, and the final
//     attempt's outcome is accounted exactly once, by the handler,
//     as if no retry had happened.
//   * TRACEABILITY: every attempt runs under the SAME correlation
//     id (the queued caller's id is part of the deadline label and
//     of the result/error echo, unchanged). A success after a
//     timed-out attempt carries `retry_note` naming the first
//     attempt's timeout code; if the retry also times out, that
//     final error propagates exactly as an unretried one would.
//
// The FAST LANE is deliberately NOT covered: fast-lane status is
// the user's wait path and its only deadline is the full
// CALL_TIMEOUT — a retry there would double a 75s wait past core's
// own RPC budget. Retry applies to the queued path, where
// snapshot's own 30s watchdog bounds each attempt well below
// CALL_TIMEOUT.
// ---------------------------------------------------------------------------
const RETRY_TIMEOUT_MAX = envInt("DIAS_BROWSER_RETRY_TIMEOUT_MAX", 1);
const RETRYABLE_TIMEOUT_METHODS = new Set(["snapshot", "screenshot", "page_html", "status"]);
const RETRYABLE_TIMEOUT_CODES = new Set(["ACTION_TIMEOUT", "OP_TIMEOUT", "CALL_TIMEOUT"]);
function isRetryableTimeout(e) {
  return e instanceof RpcError && RETRYABLE_TIMEOUT_CODES.has(e.dataCode);
}
async function executeHandlerWithTimeoutRetry(method, handler, params, correlationId) {
  const label = `method "${method}"${correlationId ? ` (correlation_id=${correlationId})` : ""}`;
  let firstTimeout = null;
  for (let attempt = 0; ; attempt += 1) {
    try {
      const result = await withDeadline(handler(params), CALL_TIMEOUT_MS, label, "CALL_TIMEOUT");
      if (firstTimeout && result && typeof result === "object" && !Array.isArray(result)) {
        return {
          ...result,
          retry_note: `first attempt timed out (${firstTimeout.dataCode}); retried ${attempt === 1 ? "once" : `${attempt} times`} and succeeded`,
        };
      }
      return result;
    } catch (e) {
      if (attempt < RETRY_TIMEOUT_MAX && RETRYABLE_TIMEOUT_METHODS.has(method) && isRetryableTimeout(e)) {
        if (!firstTimeout) firstTimeout = e;
        continue;
      }
      throw e;
    }
  }
}

function enqueueQueuedRequest(req, enqueuedAt, enqueuedAtMs) {
  const id = req.id;
  const method = req.method;
  // Q4 (C-G5): the correlation id. The Rust client formats the
  // same id as `browser-rpc-<id>` in its own timeout message
  // (browser.rs rpc_timeout_message), so a timeout, its recycle
  // and its digest entry all carry one joinable id. It is echoed
  // on every queued-path result and error below, and recorded
  // when a CALL_TIMEOUT teardown is enqueued.
  const correlationId = id !== undefined ? `browser-rpc-${id}` : null;
  // The step's bot (for the fast lane's queued-step vetoes). Methods
  // without a bot_id resolve to "default" exactly like the handlers
  // do; an unresolvable id keeps null (the vetoes treat it as
  // unknown and stay conservative for status).
  let reqBotId = null;
  try {
    reqBotId = botIdOf(req.params || {});
  } catch {}
  enqueue(async () => {
    const runStartedAt = TIMING ? performance.now() : 0;
    if (TIMING) tlog("rpc.queue_wait", enqueuedAt, `method=${method}`);
    let answered = false;
    const sendOnce = (obj) => {
      if (answered) return;
      answered = true;
      if (id !== undefined) send(obj);
    };
    // Q4 (A-GAP-2): queue-wait deadline, checked at dequeue. A call
    // that waited too long is dropped BEFORE its handler runs: the
    // model was (or is about to be) told it timed out, so executing
    // it now would be a side effect behind the model's back. No
    // cancel channel is needed — the check at dequeue is enough,
    // because the queue is the only place a call can wait.
    const waitedMs = Date.now() - enqueuedAtMs;
    if (waitedMs > QUEUE_WAIT_TIMEOUT_MS) {
      sendOnce({
        jsonrpc: "2.0",
        id,
        error: {
          code: -32000,
          message:
            `QUEUE_TIMEOUT: method "${method}" waited ${waitedMs}ms in the queue ` +
            `(limit ${QUEUE_WAIT_TIMEOUT_MS}ms) and was dropped before running — ` +
            "the action did not execute; retry it",
          data: { code: "QUEUE_TIMEOUT", correlation_id: correlationId },
        },
      });
      return;
    }
    const handler = handlers[method];
    // Part B: heavy methods (snapshot/screenshot) pass a GLOBAL
    // semaphore (all bots share it) before their handler runs.
    // This is not a second queue: the call is already inside the
    // one serialized queue, the semaphore only bounds how many
    // heavy handlers may be in flight if the queue ever widens,
    // and the wait is charged against this call's queue-wait
    // budget (QUEUE_WAIT_TIMEOUT_MS measured from enqueue). A
    // wait that exhausts the budget is refused here with
    // HEAVY_OP_TIMEOUT instead of running late.
    let heavyHeld = false;
    if (handler && isHeavyMethod(method)) {
      const remaining = QUEUE_WAIT_TIMEOUT_MS - waitedMs;
      heavyHeld = await heavySemaphore.acquire(Math.max(0, remaining));
      if (!heavyHeld) {
        sendOnce({
          jsonrpc: "2.0",
          id,
          error: {
            code: -32000,
            message:
              `HEAVY_OP_TIMEOUT: method "${method}" waited for a heavy-operation slot ` +
              `past its queue budget (${QUEUE_WAIT_TIMEOUT_MS}ms) and was dropped before running — ` +
              "the action did not execute; retry it",
            data: { code: "HEAVY_OP_TIMEOUT", correlation_id: correlationId },
          },
        });
        return;
      }
    }
    if (!handler) {
      sendOnce({
        jsonrpc: "2.0",
        id,
        error: { code: -32601, message: `unknown method "${method}"`, data: { code: "METHOD_NOT_FOUND", correlation_id: correlationId } },
      });
      return;
    }
    try {
      // Q4 follow-up (A-GAP-5): handler execution goes through
      // the timeout-retry wrapper (see its block comment): pure
      // reads (snapshot/status) get at most one retry on a timeout
      // under this same correlation id; every other method runs
      // exactly once, bounded by the same per-attempt CALL_TIMEOUT
      // this call site used to apply directly.
      const result = await executeHandlerWithTimeoutRetry(
        method,
        handler,
        req.params || {},
        correlationId
      );
      // Q4 (C-G5): echo the correlation id on object results so
      // the digest can join an OK action to its trace. Non-object
      // results (none today — every handler returns an object)
      // pass through untouched.
      const resultWithId =
        result && typeof result === "object" && !Array.isArray(result)
          ? { ...result, correlation_id: correlationId }
          : result;
      sendOnce({ jsonrpc: "2.0", id, result: resultWithId });
      if (TIMING) tlog("rpc.run", runStartedAt, `method=${method}`);
    } catch (e) {
      if (TIMING) tlog("rpc.run_error", runStartedAt, `method=${method}`);
      const isCallTimeout = e instanceof RpcError && e.dataCode === "CALL_TIMEOUT";
      if (id !== undefined) {
        const err =
          e instanceof RpcError
            ? { code: e.rpcCode, message: e.message, data: { code: e.dataCode, correlation_id: correlationId } }
            : { code: -32000, message: String(e).slice(0, 400), data: { code: "INTERNAL", correlation_id: correlationId } };
        sendOnce({ jsonrpc: "2.0", id, error: err });
      } else {
        // No id to answer, but still mark answered semantics consistent.
        answered = true;
      }
      if (isCallTimeout) {
        // Recycle the wedged bot as the NEXT queue step, not
        // off-queue: teardown then cannot race the next call (pool
        // state is only ever mutated from inside the queue), and it
        // is keyed on the RESOLVED id, so a wedged "default" bot —
        // any call that carried no bot_id — is recycled too. A call
        // that wedged before its bot had a live entry has nothing to
        // recycle; if its handler later completes, it registers a
        // normal healthy entry.
        let resolved = null;
        try {
          resolved = botIdOf(req.params || {});
        } catch {}
        // Q4 (C-G5): record the wedge teardown with this call's
        // correlation id, so status joins the timeout trace to the
        // recycle trace.
        lastWedgedTeardown.correlation_id = correlationId;
        lastWedgedTeardown.bot_id = resolved;
        lastWedgedTeardown.at_ms = Date.now();
        if (resolved && bots.has(resolved)) {
          enqueue(() => teardownWedgedBot(resolved), "teardown", resolved);
        }
      }
    }
    if (heavyHeld) heavySemaphore.release();
  }, typeof method === "string" ? method : "background", reqBotId);
}

// Legacy pool scratch cleanup: pre-persistent-context sidecars ran
// their shard processes out of scratch user-data-dirs under
// $DIAS_HOME/browser-pool*/ (claimed per incarnation). Those dirs
// hold no bot state (identity always lived in the per-bot profiles),
// so a leftover from an older sidecar version is removed on sight.
// The per-bot profiles themselves are never touched here.
try {
  const home = diasHome();
  for (const name of fs.readdirSync(home)) {
    if (name === "browser-pool" || name.startsWith("browser-pool-")) {
      try {
        fs.rmSync(path.join(home, name), { recursive: true, force: true });
      } catch {}
    }
  }
} catch {}

// Abrupt-exit insurance: the graceful paths (stdin close, SIGTERM)
// cool every bot and destroy every bot process properly. On a hard
// exit, at least SIGKILL the discovered Chromium roots — a dying
// browser takes its process tree down with it — rather than
// orphaning Chromium. (Roots are discovered asynchronously after
// each launch; a root not yet discovered when the process dies is
// the accepted residual — Chromium also exits when its Playwright
// pipe closes.)
process.on("exit", () => {
  for (const pid of liveBrowserPids) {
    try {
      process.kill(pid, "SIGKILL");
    } catch {}
  }
});

let sweepQueued = false;
const sweepTimer = setInterval(() => {
  if (sweepQueued) return; // one pending sweep is enough; do not backlog
  sweepQueued = true;
  enqueue(async () => {
    sweepQueued = false;
    await runSweep();
  }, "sweep");
}, SWEEP_MS);
if (sweepTimer.unref) sweepTimer.unref();

const rl = readline.createInterface({ input: process.stdin });
rl.on("line", handleLine);
let shuttingDown = false;
async function shutdown() {
  if (shuttingDown) return;
  shuttingDown = true;
  clearInterval(sweepTimer);
  // NOT via enqueue: a wedged queued call must not be able to block
  // exit. closeAll is best-effort inside a hard deadline…
  await Promise.race([(async () => { try { await closeAll(); } catch {} })(), sleepMs(SHUTDOWN_TIMEOUT_MS)]);
  // …then no Chromium root survives, wedged or not. The PID
  // registry is authoritative here: a bot whose destroyShard is
  // still in flight has already left `shards`, but its discovered
  // root PID is still registered until its teardown completes.
  for (const pid of liveBrowserPids) {
    try { process.kill(pid, "SIGKILL"); } catch {}
  }
  process.exit(0);
}
rl.on("close", () => { void shutdown(); });
process.on("SIGTERM", () => { void shutdown(); });
// The reader (dias-core / a test harness) can go away WITHOUT closing
// our stdin: core aborts its stdout reader when it drops a sidecar
// generation, and a failing test process exits outright. Node ignores
// SIGPIPE, so the next send() then surfaces as an 'error' event on
// process.stdout — unhandled, that event throws and the sidecar dies
// mid-flight, skipping the graceful closeAll above. A broken stdout
// means nobody is left to answer: treat it exactly like stdin close.
process.stdout.on("error", (e) => {
  if (e && (e.code === "EPIPE" || e.code === "ERR_STREAM_PREMATURE_CLOSE")) {
    stdoutGone = true;
    void shutdown();
  }
});
