# MCP catalog — model and maintenance

`catalog.json` (next to this file) is Dias's MCP catalog **as data**:
a versioned JSON snapshot shipped with the app, parsed once by
`src/catalog.rs` and served by `GET /api/mcp/catalog` through
`catalog::served_catalog` (file templates verbatim; empty Community
templates filled from their `install` hint — see below).

## The model

- **Runtime NEVER queries the Official MCP Registry** (or Glama, or
  any other directory). No live feed, no cache to go stale, no
  network dependency and no third-party trust signal imported at
  runtime: what ships is what users see. The registry is still in
  "preview" with no uptime guarantee — a shipped snapshot is the
  only honest foundation.
- **Featured shelf** (`verified: true, featured: true`): a small
  hand-vetted shortlist. Every stdio template pins an **exact**
  version (`pkg@x.y.z`); remote entries declare their required
  secrets (`in: env | header`) and carry honest risk notes (closed
  backends, token budgets, license traps — e.g. Firecrawl's AGPL
  core). Featured entries are edited by hand, in review, only.
- **Community section** (`verified: false, featured: false`):
  snapshot of well-known registry entries — name, publisher,
  description, source URL, and **no runnable `config_template` in
  the file** (`{}`). Installability comes from an optional
  **`install` hint** (see below): at serve time
  `catalog::served_catalog` replaces an empty file template with
  the config derived from the hint, so a hinted Community entry
  installs through the exact same single install path as Featured
  (review modal → `POST /api/mcp/install` → install gate → hash
  approval). Hint-less entries stay metadata-only; the UI labels
  this section "Community — unvetted".

## Install hints (`install`)

```json
{"kind": "npm",    "package": "@scope/name", "version": "1.2.3"}
{"kind": "pypi",   "package": "mcp-server-x", "version": "1.2.3"}
{"kind": "remote", "url": "https://example.com/mcp"}
```

Derivation (`CatalogEntry::derived_config`, pure):

- `npm` → `{command: "npx", args: ["-y", "<package>@<version>"]}`
- `pypi` → `{command: "uvx", args: ["<package>@<version>"]}`
- `remote` → `{transport: "http", url: "<url>"}` (same shape as a
  Featured http template)

A hint derives **nothing** (entry stays non-installable) when:
npm/pypi lacks a package or an **exact** version (`latest`, empty,
or any string containing `^ ~ > < * |` or whitespace is rejected),
or a remote hint lacks an https URL.

**Invariant (enforced by contract tests in `src/catalog.rs`):**
Community file templates stay empty; a Community entry is
installable ⇔ it carries a valid hint; every derived config passes
`evaluate_hygiene` with zero blocked hits and no unpinned warning;
for npm/pypi the entry's top-level `version` equals the hint
version, and for remote entries `version` stays empty (hosted —
nothing to pin). An entry whose package/endpoint cannot be
verified from a primary source gets **no hint** — never a guessed
identifier (e.g. Cloudflare, which publishes several distinct MCP
servers with no single canonical endpoint).
- **Blocklist** (same file, `blocklist` section): package names
  (optionally version-scoped) and URL patterns the importer and the
  install route refuse outright — archived
  `@modelcontextprotocol/server-*` packages (2025-05-28, "no
  security guarantees"; the old Postgres server additionally has a
  known read-only-bypass SQL injection), the `postmark-mcp@1.0.16`
  supply-chain backdoor version, and dead hosted endpoints
  (Smithery, shutting down 2026-10-31).

## Sync procedure (maintainers)

`scripts/sync_catalog.py` (Python 3, standard library only) refreshes
the Community snapshot from the Official MCP Registry:

```sh
python3 scripts/sync_catalog.py            # dry-run: diff report only
python3 scripts/sync_catalog.py --write    # apply + bump registry_synced_at
```

What it does:

1. Fetches `GET https://registry.modelcontextprotocol.io/v0.1/servers`
   with cursor pagination and
   `updated_since=<catalog.registry_synced_at>`.
2. Maps results into Community metadata (name / publisher /
   description / source URL) plus an `install` hint: the first
   npm/pypi package with an exact version wins, else the first
   streamable-http remote (https) wins. `sse` remotes get **no**
   hint — catalog data stays honest; Dias only rewrites sse→http
   in the importer for user-pasted configs. Community entries
   never gain a `config_template` from the feed (the file template
   stays `{}`; the runnable config is derived at serve time).
3. **Never overwrites Featured entries or their pins.** Feed entries
   colliding with a Featured entry are printed as a *featured drift*
   report — re-pin by hand after checking the upstream release.
   The same protection covers **vendored entries** (`install.kind`
   `"vendored"`, whose code ships inside Dias under `thirdparty/`):
   they are printed as a *vendored* report and never rewritten back
   into registry packages.
4. Re-checks every blocklist name against the feed and reports hits
   (the block stands regardless).
5. On `--write`, replaces the Community section and sets
   `registry_synced_at` to today (UTC).

After a sync, run `cargo test -p dias-mcp` — the catalog tests pin
the Featured shelf's shape (12 entries, exact-version pins,
blocklist seed) and fail if a sync broke the contract.

## Growing the remote catalog (DiasMarketplace)

`scripts/grow_marketplace.py` is the sibling tool for the
first-party remote catalog (`marketplace.json` in the
`TheOwlOps/DiasMarketplace` repo — NOT the embedded snapshot
above). It harvests the Official MCP Registry (latest active
version per server), applies this file's hygiene rules (exact
pins, union blocklist of the repo's canonical `blocklist.json`
plus the embedded one, the 64-char `mcp_<server>_<tool>` name
budget) and a documented quality layer (Registry-verified
publisher namespaces, public repository required, npm/PyPI pins
existence-checked, remote endpoints probed and domain-matched,
placeholder/brand-imitation/generic names excluded, max 3 entries
per namespace, stratified npm/pypi/remote selection). It is
grow-only and idempotent: existing entries are never modified,
and re-running it on an already-grown file (bounded by
`--max-total`) is a no-op.

## Transports, validation, OpenAPI import, skills (2026-11-02)

- **Transports**: installed servers may use `stdio`, Streamable HTTP
  (`transport: "http"`), or the legacy 2024-11-05 HTTP+SSE wire
  (`transport: "sse"` — GET stream announcing an `endpoint` event,
  POSTs to that endpoint, responses on the stream). The importer
  preserves `sse`; it no longer rewrites it to `http`.
- **Live validation**: `POST /api/mcp/validate {name, config}` runs
  the install gate first (blocked/`@latest` → `ok:false`, no
  connection attempted), then a real connect + initialize +
  tools/list + schema sanity via `dias_mcp::validate_config`. It
  writes nothing: no config, no approval baseline, no tool cache.
  The install review's "Test connection" button calls it.
- **OpenAPI import** (dialect `openapi`): pasting an OpenAPI/Swagger
  JSON document that carries `x-dias-spec-url` generates ONE
  installable stdio entry running the pinned generic bridge
  `@ivotoby/openapi-mcp-server@1.16.1` (`--openapi-spec <url>`,
  `--api-base-url <servers[0].url>`) through the same
  preview → review → install-gate path as any other server.
- **Skills**: the DiasMarketplace repo also carries `skills.json`;
  `GET /api/skills/marketplace` serves validated entries and the
  Marketplace Skills segment installs them through the existing
  skill pipeline (stage → scan → approve) — no second installer.
- **Verified keyless remote set**: remote entries labelled
  `keyless` must have been proven live (initialize + tools/list +
  one real tool call) — currently Context7 and DeepWiki
  (`plugins/dias-mcp/tests/live_remote.rs`, `#[ignore]`d live tests).

## Second tranche (2026-11-10, MCP POWER wave 2)

Community grew 20 → 41 entries (catalog 32 → 53), every addition
verified with the interop rig before landing:

- **Remotes** (12): verified to the endpoint's 401 auth shape at
  initialize (they are real MCP endpoints that need the user's
  account sign-in), except Cloudflare Docs, which answers
  anonymously (2 tools). HubSpot's endpoint is the host root,
  `https://mcp.hubspot.com` — the `/mcp` path 404s.
- **Locals** (9): started through Dias's own `McpManager`,
  tools/list counted, and a harmless live call where credentials
  allow (Wikipedia search, arXiv search, Qdrant embedded store).
  Tool counts live in each entry's `tool_count_estimate`.
- **Deliberately NOT added**: servers whose startup needs CLI
  args the `install` hint cannot express (`@azure/mcp` needs
  `server start`, `@salesforce/mcp` needs `--orgs`,
  `mcp-server-motherduck` needs `--db-path`/`--read-write`,
  `chroma-mcp` needs `--client-type`/`--data-dir`). Users can
  still add those by hand with the in-app form, which takes args.
  Also skipped: packages whose identity could not be verified
  from a primary source (the PyPI `mcp-server-redis` is an
  unrelated placeholder, not Redis's server).
- Sandbox caveat for future rig runs on this VM: Python servers
  built on httpx crash at import when `NO_PROXY` contains
  bracketed IPv6 literals (`[::1]` → httpx `Invalid port: ':1]'`).
  Unset the proxy family for local stdio verification; it is an
  httpx quirk of the sandbox env, not a server defect.

## Blender addition (2026-11-11)

Community 41 → 42 entries (catalog 53 → 54): `blender`
(ahujasid's MCP for Blender, MIT) — `uvx mcp-for-blender@2.2.7`,
**9 tools** rig-measured live (initialize + tools/list + a
harmless `get_addon_status` call, which answered with the
expected "Could not connect to Blender" error). Notes for future
editors:

- The PyPI package was renamed `blender-mcp` → `mcp-for-blender`;
  `blender-mcp@2.0.0` resolves to the identical server (same 9
  tools, verified the same way). The catalog carries the current
  name per upstream's own install instructions.
- The 2.x server exposes a small high-level surface
  (scene info, arbitrary Blender Python, look/render, asset
  search/import, 3D generation) — not the dozens of granular
  tools the 1.x series had. 9 is the honest count.
- Every tool needs Blender running with the free addon enabled
  and its socket server started; that prerequisite is spelled
  out in the entry's description and risk notes, since the
  server itself starts (and lists tools) without Blender.

## GitHub unlock (2026-11-10, MCP POWER wave 3)

The featured GitHub entry now points at the all-toolsets endpoint
(`https://api.githubcopilot.com/mcp/x/all`, 91 tools measured on
github-mcp-server v2.1.0). The old default-toolset narrowing
protected a pre-ToolDeck prompt budget; with ToolDeck the full
set costs ~1.2k extra index tokens per turn. The entry's risk
note carries the measurements, and
`github_entry_uses_all_toolsets_with_deck_rationale` pins them.
Supabase and Sentry were checked for similar narrowings: neither
entry restricts feature groups/toolsets today.

## More-tools tranche (2026-11-15)

Catalog 54 → 77 entries (featured 12 → 14, community 42 → 63),
every addition verified live in this environment before landing:
stdio servers were spawned at the pinned version and completed
the MCP handshake with tools/list counted; hosted remotes were
classified by RFC 9728/8414 metadata probes, with a live
RFC 7591 registration where noted.

- **Featured** (2): `azure` (`@azure/mcp@4.0.0-beta.7`, 73 tools)
  and `motherduck` (`mcp-server-motherduck@1.1.1`, 4 tools).
  Both were deferred in wave 2 because their startup args cannot
  be expressed by an install hint; as featured entries their
  full templates carry the args (`server start`;
  `--db-path :memory: --read-write`).
- **Community stdio** (15): netlify (10), airtable (16),
  browserbase (9), deepl (13), brightdata (30), elasticsearch
  (4), circleci (13), heroku (33), digitalocean (469 — prefer a
  scoped token), confluent (6 unconfigured; Kafka tools unlock
  with connections), markitdown (1), neo4j-cypher (3), obsidian
  (15), docker (19, measured against a Podman socket),
  prometheus (6).
- **Hosted remotes** (6): apify and monday passed live dynamic
  client registration (HTTP 201, client_id issued) → one-click
  OAuth class; clickup, paypal and square expose a registration
  endpoint in their authorization-server metadata (probe-level,
  the same evidence class the OAuth wave used); render has no
  registration endpoint → API-key header entry.
- **Dropped after vetting**: `@benborla29/mcp-server-mysql`
  answered a queued-stdio handshake but exits after initialize
  under interactive clients — reproduced through Dias's own
  `POST /api/mcp/validate` ("server closed stdout
  unexpectedly"), so it is NOT listed. Also rejected:
  `@e2b/mcp-server` (vendor-deprecated), `postgres-mcp`
  0.3.0/0.2.1 (depends on the nonexistent `pglast==7.2.0`),
  `@twilio-alpha/mcp` (validates credentials against the live
  API at startup — no handshake without a real account), Canva
  hosted (all probes timed out from this VM), Redis (no clean
  primary-source distribution), HashiCorp's terraform server
  (Docker/binary only), `mcp-server-milvus` (dev build from a
  personal repo).
