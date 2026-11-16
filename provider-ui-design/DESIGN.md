# Provider Settings UI — Rebuild Design Note

Scope: `boom-desktop/src/components/ProviderSettings.tsx` (919 lines, current UI). No production code in this note.
Companion: `CAPABILITY-PARITY.md` (52 capabilities, C01–C52). Backend contracts are **frozen**; everything below works
against the existing endpoints only. Sources: ProviderSettings.tsx, OAuthConnect.tsx, ProviderSwitcher.tsx,
ProviderLogo.tsx, `src/lib/api.ts` (providers block L404–466, wizard block L1204–1251, Ollama L1282–1303),
backend `braining/boom-core/src/server/routes/{providers,oauth}.rs`, `provider_defs.rs`, `file_providers.rs`.

**Settled data flow (do not change):** Settings configures providers/models/effort once; the chat composer
(ComposerMenu / HeaderModelPill / CommandPalette, via `getProvidersState` / `setProviderModel` / `setProviderEffort`
in lib/api.ts) only *selects* among already-configured providers. This redesign touches Settings only.

---

## 1. Enterprise patterns applied (short study)

Patterns common to Vercel / OpenAI Platform / Anthropic Console / Linear settings, filtered to what fits Boom:

- **List–detail (master–detail):** left list is a fleet summary, right pane is the only editing surface (Linear, Vercel team settings). One selection, one save target at a time.
- **Status-at-a-glance:** every list row carries a *text* status badge, not colour alone (Vercel deployment states, OpenAI key list). Colour is reinforcement, never the only channel.
- **Sectioned detail:** Connection → Models → Advanced, in that order; the thing you came to fix (credential) is first (Anthropic Console API-key page, OpenAI Platform).
- **Masked-secret convention:** stored secret shown as last-4 hint only, field starts empty, empty submit = keep existing (GitHub/Stripe key UX). Boom's backend already implements exactly this — keep it, surface it better.
- **Sticky action bar with dirty state:** Save/Test stay visible while the form scrolls; an explicit "Unsaved changes" state lives next to the actions, not only as a dot in a list (Linear/Vercel dirty-bar pattern).
- **Inline test, result next to the action:** test outcome (with the server's own message, untruncated) renders in the action bar / a result row directly under it — never only in a tooltip.
- **Secondary/destructive placement:** Disconnect / sign-out actions sit at the *end* of the Connection section, visually secondary; primary Save is bottom-right of the sticky bar. Nothing destructive shares the primary slot.
- **Search + status filter, stable ordering:** list order must not silently re-sort under the user; filtering (All / Configured / Not configured) is client-side over already-loaded data.
- **Honest empty / error / loading states:** skeleton-or-spinner on load, error panel *with Retry*, a real empty state when the registry returns zero providers.

## 2. Chosen layout — list–detail, responsive to both hosts

`<ProviderSettings/>` is mounted with **no props** in two shells with very different widths, and the design must work in both with internal state only:

| Host | Reality today | Width available |
|---|---|---|
| `SettingsModal.tsx` → PluginsPage → `<ProviderSettings/>` (L266, rendered directly, bypassing SettingsPage's cap) | modal `max-w-5xl`, minus 240px settings sidebar, minus padding | wide (~700px+) |
| `SettingsPage.tsx` section `"providers"` (L574) | content wrapper is `max-w-2xl` (672px) + its own 208px section nav | narrow (~460px for the console) |

Rules:

- **Container-driven breakpoints** (measure the component's own box, not the window): **≥900px** full list–detail; **560–899px** compact list–detail (list 208px, logo + name + badge only, caption dropped); **<560px** *drill-in*: step 1 = full-width vendor list, tap a vendor → step 2 = full-width detail with a Back row (`providers.backToList`). In drill-in mode do **not** auto-open the default vendor — the list is the landing step; tapping is the open action. (Today the fixed `h-[500px]` + fixed `w-60` list, ProviderSettings.tsx console block, ignores the host entirely — in SettingsPage the detail is squeezed to ~400px while two forms stack inside it.)
- **Height fills the host** (`flex min-h-0`, detail scrolls internally) instead of the hard-coded 500px. In the modal the console takes the Plugins tab's available height; in SettingsPage it takes the section height with a sensible min-height.
- **Host fix (shell, not API):** give the `providers` section in SettingsPage the same width exception PluginsPage already applies in the modal (its comment at SettingsModal.tsx L263–266 states the `max-w-2xl` cap "starves the master–detail provider console"). Without it, SettingsPage users permanently get the drill-in/compact variant.
- Header row above the console is kept but tightened: title + description left, fleet summary right — `"{configured} of {total} configured · Active: {name}"` (C04/C05, existing keys).

## 3. Vendor grouping — one vendor, access methods as a segmented control

Backend defs (provider_defs.rs) = 11 provider ids. The user thinks in **7 vendors**. Grouping is presentational only — provider ids, token stores, model lists, effort and saves stay per-id, exactly as today:

| Vendor row | Access methods (segmented control in detail) | Provider ids |
|---|---|---|
| OpenAI | API key · OAuth (Codex) | `openai` · `codex-oauth` |
| Anthropic | API key · OAuth (Claude) | `anthropic` · `claude-oauth` |
| Google | API key · Gemini OAuth · **Antigravity** | `google` · `gemini-oauth` · `antigravity` |
| xAI (Grok) | API key | `xai` |
| DeepSeek | API key | `deepseek` |
| Ollama (local) | (no credential) | `ollama` |
| Custom (OpenAI-compatible) | API key + endpoint | `custom` |

- **Segmented control** sits directly under the detail header, labelled `providers.accessMethod`. Each segment carries a mini status dot (configured or not) so a user can see *which* method is set up without opening it. Only the selected method's form is rendered — this replaces today's two full `MethodForm`s stacked in one scroll (each with its own Save/Test bar), the single biggest usability defect (§8, P2).
- Segment labels: `providers.apiKey` (existing) and `providers.methodOAuth` (new); Google's third segment is labelled **Antigravity**, with a one-line note (`providers.antigravityNote`, new) inside its form: a distinct Google product surface (own endpoint, own model list incl. Claude models, own token store) that lives under Google because it signs in with a Google account. This ends today's inconsistency where `gemini-oauth` is hidden inside Google but Antigravity is a separate top-level row named "Antigravity (Google OAuth)" (ProviderSettings.tsx `OAUTH_PAIR` + comment ~L495: "Antigravity stays its own vendor").
- Paired OAuth ids never appear as list rows (as today, C23); Antigravity joins them in that respect. Its transport is unchanged: `OAuthConnect` calls the generic `/api/oauth/antigravity/*` routes, which the backend delegates to the legacy `/api/providers/antigravity/*` handlers (routes/oauth.rs L68–71, L230–256) — no backend change.
- A vendor is **configured** if *any* method is configured; **active** if `active` equals *any* of its method ids (both semantics already exist in today's `isConfigured`/`pairOf` checks — extend from pair to method set).

## 4. Detail pane — sections and action placement

Detail header (sticky within the pane): logo tile (`ProviderLogo`, reused), vendor name, active-method provider id in mono as a subtitle, status badge + **Active** badge on the right (see §5 for badge semantics).

Sections, in order, for the *selected method only*:

1. **Connection** (`providers.authentication`, existing)
   - API-key methods (`needs_key`): key field exactly as today — password input, show/hide toggle, `key_hint` badge (`••••last4`), saved vs. enter placeholder, replace hint (C19–C22). Empty submit keeps the stored key; the field is never pre-filled and keys are never persisted client-side (security note at ProviderSettings.tsx L41–47 — preserve verbatim as a design invariant).
   - OAuth methods: **`<OAuthConnect/>` reused as-is** — its state machine (loading / disconnected / waiting+poll 2s×90 / timeout / error / connected, Cancel silent, disconnect-failure stays connected) is *not* redesigned. It renders inside this section; only its surrounding chrome (section title, spacing) comes from the new layout. Vendor-correct sign-in buttons (white Google button for `antigravity`/`gemini-oauth`, logo buttons for Claude/ChatGPT) stay inside it.
   - OAuth connected state additionally shows sign-in expiry when the status payload carries it: `providers.oauthExpires` (new, `{date}`) — `expires_at` is already returned by `/api/oauth/{id}/status` and already parsed by OAuthConnect but currently never rendered. If `expires_at` is absent, render nothing (no invented data).
   - Ollama method: no credential field (as today, `needs_key=false`); optionally a running/not-running line from the *existing* `GET /api/providers/ollama/status` (`getOllamaStatus` in lib/api.ts, currently unused by this UI) — keys `providers.ollamaRunning` / `providers.ollamaNotRunning` (new). Optional; dropping it loses no old capability.
2. **Models & reasoning** (`providers.modelSettings`, existing)
   - Model control (§6), live-list badge, effort select (§6).
3. **Endpoint** (`providers.endpoint`, existing) — only when the def's `show_base_url` is true. Per current defs that is **only `ollama` and `custom`**; all hosted vendors hide it (their `default_base_url` is fixed). Add a "reset" affordance that restores `default_base_url` into the field (client-side only — saving still goes through the same POST; an emptied field means "keep existing" on the backend, so an explicit reset must write the default value, not "").
   - For providers without an editable endpoint, show nothing (as today) — do not render a fake-disabled field.

**Sticky action bar** (bottom of detail pane, always visible, not scrolled away as today): left = status area (§7); right = **Test** (secondary, Plug icon) then **Save** (primary). Directly above or inside the bar, one caption line, always visible, fixing today's hidden side effect:
`providers.saveActivatesHint` (new): *"Saving switches chat to this provider."* — because the backend's `save_config` sets `data.active = provider_id` on **every** save (file_providers.rs, "Saving a config activates that provider"), and Test saves first (see §7). The Test button keeps its existing tooltip key `providers.testButtonHint` and gains the same disclosure in the result area after a test (§7).

## 5. List items and status-badge semantics

Row contents: logo tile (32px, `ProviderLogo colored`, letter fallback for unknown ids — ProviderLogo.tsx), vendor name (13px medium), caption = active method's saved model → first model → vendor id (today's precedence, C10), right-aligned **text badge** + dirty dot.

One badge vocabulary everywhere (list row, detail header, method segments) — replacing today's three inconsistent vocabularies (dot-only in list, 4-way text in header, pill from test state):

| Badge | Meaning (source of truth) | Style |
|---|---|---|
| **Active** | `active` == this vendor (any method) — the provider chat will actually use | filled, `--text` on `--surface-2`, plus name in header summary |
| **Connected** | OAuth method connected: `/api/oauth/{id}/status` says connected, or `has_key` for an OAuth id (backend `has_key` checks the token store) | `--success` dot + text |
| **Key saved** | API-key method `has_key=true` (stored key exists; `key_hint` present) | `--success` dot + text |
| **Configured** | method configured without a key/token distinction (e.g. Ollama saved, keyless) | `--warning` dot + text |
| **Not configured** | no method of the vendor is configured | `--border`-grey dot + muted text |

Keys: reuse `providers.active`, `providers.connected`, `providers.keySaved`, `providers.configured`, `providers.notConfigured`; add `providers.oauthConnected` only if a distinct OAuth wording is wanted in the detail header (optional).
**Ephemeral test state is NOT a badge:** a successful Test this session shows in the action-bar result area (§7), it does not repaint the list badge green. (Today `StatusDot`'s green means "a test passed since this component mounted" — reopening Settings turns a working provider amber. That conflation ends.)
Dirty: amber dot on the row *and* on the dirty method's segment, plus the text `providers.unsavedChanges` in the detail header/action bar (all exist today in pieces, C13/C17 — unify them).
Ordering: **stable alphabetical by vendor name, Active does not re-sort the list** — the Active badge carries that information. (Today's active→configured→alphabetical ranking re-orders rows after a save, §8 P7.) Search: input at list top filters by vendor name, provider id, **and model id** (model lists are already in the loaded payload — client-side only), placeholder `providers.searchPlaceholder`; filter chips All / Configured / Not configured (`providers.filterAll` new, others reuse existing keys) sit under search. No-match state reuses `providers.noMatches`.

## 6. Model management UX

- Model list display: single select as today when the def has models; the **Custom…** option (`providers.customOption`) reveals the free-text input *in place of* the select (not stacked under it, avoiding today's layout shift), with a Back-to-list affordance implicit in re-opening the select. Providers with an empty def list (`custom`) show the text input only, placeholder `providers.modelPlaceholder`. `allow_custom_model` is `true` for **all** current defs (provider_defs.rs hardcodes it in the `def` closure), so the custom path must be treated as universal, not an edge case.
- Live discovery preserved exactly (C37): on vendor select, for each *configured* method, one `GET /api/providers/{id}/models` per session; `source:"live"` replaces the list and shows `● providers.liveList`; failure silently keeps the static list. Add the honest counterpart label for the static case in the Models section header area: `providers.modelsStatic` (new, "Built-in list") — the list endpoint already returns `models_source`. No extra calls.
- **Active-model meaning, stated in the UI:** the model chosen here is the provider's saved model; saving makes this provider+model what chat uses (composer later only re-selects among configured providers/models). The saved model is preselected on load (`saved_model ?? models[0]`, as today).
- **Effort default lives in Models & reasoning**, one select per *method* (backend stores effort per provider id — paired methods genuinely have separate stored efforts), values Default/Low/Medium/High (`providers.effort*` keys exist), hint `providers.effortHint` kept. When a vendor has two methods, the second method's effort control is under its own segment — never two effort selects on screen at once (today both render simultaneously, §8 P6).

## 7. States

| State | Presentation |
|---|---|
| Loading list | Spinner + `providers.loading` panel (as today, C46), sized to the console, no layout jump when data lands |
| Load error | Panel with `providers.loadFailed` + server message **and a Retry button** (`common.retry`) re-running the load — today there is no retry (C47 gap, fixed client-side only) |
| Empty registry (`providers: []`) | Full-console empty state: icon, `providers.emptyTitle` (new) + `providers.emptyHint` (new); header summary reads 0 of 0 |
| No selection (drill-in landing / desktop before first pick) | Existing empty detail: `providers.selectProvider` + `providers.selectProviderHint` |
| Search no-match | `providers.noMatches` row in list (exists) |
| Dirty | Amber dots (row + segment) + `providers.unsavedChanges` text in sticky bar; drafts survive method/vendor switching and the post-save metadata reload-merge (C48, preserve today's merge logic) |
| Saving | Save button spinner, disabled; Test disabled (as today) |
| Saved | In-place check tick on Save (`useSavedTick`, `settings.saved`) + result line "Saved successfully ✓" (`providers.savedSuccess`) in the bar, auto-clears ~3s, dirty baseline resets, typed key dropped from state (C42) |
| Test running | Pill with spinner + `providers.testing`; note Test **saves first**, then POSTs `/api/providers/test` against the stored config |
| Test pass/fail | Pill (`providers.connected` / `providers.failed`) **plus the backend `message` on its own wrapping line** in the result area — never truncated to one line with the full text only in a `title` tooltip (today's defect). Fail also keeps the inline error box for HTTP-level errors (C44/C45) |
| Save/test error | Red-tinted box under the bar with the server's verbatim `error` / `HTTP {status}` (as today) |
| OAuth phases | Entirely OAuthConnect's existing rendering (loading card, waiting + Cancel, timeout + Retry, error reason + toast + Retry, connected email + Disconnect) — unchanged |

## 8. Top pain points in the current UI (evidence)

1. **Two complete forms stacked per paired vendor** — Anthropic/OpenAI/Google detail renders two `MethodForm`s, each with Authentication + Model & reasoning + its own Test/Save bar (ProviderSettings.tsx, detail block ~L895–915). Users cannot tell which Save saves what; saving one silently leaves the other dirty.
2. **Save secretly switches the chat provider.** Backend `save_config` activates the saved provider; Test also saves first (handleTest, ~L255). Neither is disclosed in the UI — editing a spare provider reroutes chat. Only a tooltip on Test hints at the save-first half.
3. **Status lies by omission.** List dot green = "test passed this session" (in-memory `rows[].conn`), amber = configured, grey = not. Reopen Settings and a healthy provider looks untested; the header meanwhile derives "Connected / Key saved / Configured / Not configured" from a different mix of the same ephemeral state + `has_key` (which for OAuth ids actually means *token-file connected*).
4. **Fixed geometry ignores the host:** `h-[500px]` console + `w-60` list (~L750s) inside SettingsPage's `max-w-2xl` wrapper leaves ~400px for two stacked forms; no responsive collapse at any width.
5. **Test result is unreadable:** backend message is `truncate`d to one line in the bar; the full text exists only as the pill's `title` tooltip. Save success reuses the connection pill (`conn:"ok"` + `savedSuccess`), so "saved" and "connected" are visually the same signal.
6. **Duplicated effort + section headings per method:** paired vendors show two Effort selects and two "Authentication"/"Model & reasoning" sections in one scroll, with no explanation that effort is stored per method.
7. **List re-sorts itself:** ranking active → configured → alphabetical (vendors sort, ~L640s) moves rows after a save; a vendor you were reading jumps position.
8. **Antigravity grouping is inconsistent:** Gemini OAuth is folded into Google, Antigravity — also Google OAuth — is a separate top-level row, so "Google" appears twice in two shapes.
9. **Dead ends:** load error has no Retry; there is no remove-key, no set-active-without-saving, and no get-a-key/docs link per vendor (see §10 — mostly API limits, but the UI doesn't even explain them). OAuth `expires_at` is fetched and discarded, so an expiring sign-in is invisible.
10. **Non-token styling leaks:** hard-coded `emerald-500 / amber-500 / red-400` dots/pills and OAuthConnect's hard-coded white Google button sit outside the token palette; status is colour-only in the list (`aria-hidden` dots), invisible to screen readers.
11. **Adjacent dead code:** `ProviderSwitcher.tsx` (261 lines, compact + pill dropdown, lists OAuth variants as separate providers, `has_key`-only dots) is **not imported anywhere** in the app today — the live chat-side switcher is ComposerMenu/HeaderModelPill. The rebuild must not "restore" it; its divergence is a trap for implementers.

## 9. Styling constraints

- Tokens only, from `boom-desktop/src/tokens/theme.css`: `--bg #000000`, `--surface #0e0e0e` (panels), `--surface-2 #1a1a1a` (raised), `--surface-3/4` for popovers, `--border` (white 9%), `--border-strong`, `--text #f5f5f5`, `--text-2/--text-3` or `--muted` for secondary text, `--accent #ffffff` (primary button = `--text` bg / `--bg` fg, as today). Semantic hues via tokens `--success #30d158`, `--warning #ff9f0a`, `--danger #ff453a` instead of Tailwind emerald/amber/red literals. Light theme must work purely through the same tokens (theme.css defines a light variant) — no colour literal that assumes black.
- The one sanctioned exception is inside OAuthConnect (reused as-is): the vendor-mandated white Google sign-in button.
- Reuse: `ProviderLogo`, `OAuthConnect`, `useSavedTick`, existing input/label/hint class recipes (`inputCls`/`labelCls`/`hintCls` in ProviderSettings.tsx), Lucide icons already in use (Search, KeyRound, Eye/EyeOff, Plug, Save, Check, Loader2).
- **No bouncing animations** (owner rule). Motion limited to `animate-spin` loaders and colour/opacity transitions; respect the existing reduced-motion setting.
- Radius/density consistent with the current console: `rounded-xl` shell, `rounded-lg` controls, 13–14px body text, 11px uppercase section titles.

## 10. API limitations flagged (design works around, never invents API)

1. **No credential removal.** `POST /api/providers/config` treats `api_key:""` as *keep existing*; there is no delete-key/disconnect endpoint for API-key providers. → No "Remove key" control in the design. (OAuth disconnect exists and is used.)
2. **No save-without-activating, no standalone set-active.** Activation is a side effect of `POST /config` (also how the composer switches). → Design discloses it (`saveActivatesHint`) instead of offering a fake toggle.
3. **No test-without-save.** `POST /api/providers/test` tests the *stored* config only. → Test keeps save-first semantics, disclosed.
4. **No per-vendor help data.** Defs carry no docs / "get an API key" URL, no key format hints, no model metadata (context, pricing). → No help links or model metadata in the design; model rows are ids only.
5. **One `custom` provider only.** Defs are a static registry; users cannot add/rename/remove provider definitions or have two custom endpoints. → Custom is a single vendor row, as today.
6. **OAuth status is minimal:** `{connected, email?, expires_at?}` — no plan tier, scopes, or quota. → Detail shows email + expiry only.
7. **Supported-but-unused today (not limitations):** `GET /api/providers/{id}/models` (`source` + static fallback + `error`), `models_source` on the list payload, `GET /api/providers/ollama/status`, and OAuth `expires_at` — the design uses the first three optionally/lightly and `expires_at` in the Connection section, all without backend change. Antigravity's generic-route delegation is likewise already in place.

## 11. i18n

Reuse all existing keys: `providers.*` (61 keys) and `oauth.*` (11 keys) — present and in parity in all 8 locales
(de, en, es, fr, ja, ko, vi, zh; nested JSON under `boom-desktop/public/locales/*.json`), plus `common.loading`,
`common.retry`, `common.cancel`, `settings.saved`.
**New keys (all under `providers.*`, nested JSON, must be added to all 8 locales):**

| Key | EN value (source for translations) |
|---|---|
| `providers.accessMethod` | Access method |
| `providers.methodOAuth` | OAuth |
| `providers.antigravityNote` | Antigravity is a separate Google product surface — its own models and sign-in, grouped here because it uses your Google account. |
| `providers.saveActivatesHint` | Saving switches chat to this provider. |
| `providers.backToList` | All providers |
| `providers.filterAll` | All |
| `providers.emptyTitle` | No providers available |
| `providers.emptyHint` | The backend returned no provider definitions. Restart Boom; if this persists, check the backend log. |
| `providers.modelsStatic` | Built-in list |
| `providers.oauthExpires` | Sign-in expires {date} |
| `providers.ollamaRunning` | Ollama is running on this device |
| `providers.ollamaNotRunning` | Ollama isn't responding on this device — connection tests will fail until it starts |

(12 new keys. `providers.oauthConnected` was considered and dropped — `providers.connected` suffices.)
No key is removed; "OAuth" stops being a hard-coded literal in `MethodForm`'s `methodLabel` and becomes `providers.methodOAuth`.
