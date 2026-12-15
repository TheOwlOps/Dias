#!/usr/bin/env python3
"""Grow the DiasMarketplace Community catalog from the Official MCP
Registry (maintainer tool — Dias never queries the Registry at
runtime; see ../CATALOG.md).

Sibling of ``sync_catalog.py``. That script refreshes the EMBEDDED
catalog's Community snapshot; this one grows the FIRST-PARTY remote
catalog (``marketplace.json`` in the ``TheOwlOps/DiasMarketplace``
repo) with quality-filtered Community entries.

Hard rules (the file is user-facing data, so this tool is
deliberately conservative):

  * NEVER modifies, reorders or rewrites an existing entry. The
    tool is grow-only: every entry already in ``marketplace.json``
    (Featured and hand-curated Community alike) is preserved
    deep-equal, and re-running the tool on unchanged upstream data
    produces a ZERO diff (idempotent — including
    ``registry_synced_at``, which only moves, monotonically, when
    entries are actually added).
  * Every new entry is a Community entry in the exact existing
    schema: ``verified: false``, ``featured: false``,
    ``config_template: {}`` and an ``install`` hint
    (``npm``/``pypi``/``remote``) — installability is derived by
    the app at serve time from the hint, exactly like the existing
    Community entries.
  * Machine hygiene mirrors the app's own serve-time validation
    (``src/catalog_remote.rs`` + ``src/catalog.rs``): payload
    version 1 semantics, non-empty unique id/name, the effective
    blocklist (DiasMarketplace ``blocklist.json`` UNION the Dias
    embedded blocklist in ``../catalog.json``), and exact-pinned
    package specs only (no ``latest``, no ranges, no unpinned).
  * Server-name budget: Dias names tools ``mcp_<server>_<tool>``
    and truncates at 64 chars (``src/client.rs`` ``dias_tool_name``:
    sanitized, lowercased, non-alphanumerics -> ``_``). A harvested
    entry keeps a sanitized id of at most 40 chars, so the
    ``mcp_<id>_`` prefix is at most 45 chars and a real tool name
    keeps at least 19 chars of budget before any hash-truncation.
  * Quality layer (each criterion counted in the funnel report):
    publisher namespace ownership-verified by the Registry (the
    server name is ``<reverse-DNS namespace>/<server>`` — the
    Registry only lets a publisher publish under a namespace they
    proved control of, via GitHub OAuth for ``io.github.*`` or DNS
    for a domain namespace); a public repository URL; the pinned
    npm/PyPI package actually EXISTS at that exact version
    (registry.npmjs.org / pypi.org JSON APIs); remote endpoints
    actually respond to an HTTP probe and — for DNS-verified
    domain namespaces — sit on the publisher's own namespace /
    repository / website domain (vendor-documented, not a random
    host); placeholder / test / demo / hello-world entries,
    meaningless descriptions, and brand-imitation names under a
    namespace that does not own the brand are excluded. At most
    3 entries per publisher namespace, so no single vendor floods
    the shelf.

Ranking: deterministic score (vendor/domain namespace > GitHub
namespace; complete metadata — title, website, icons, long
description — scores higher; locally-installable package entries
score a bonus because their pin is existence-verified, a stronger
signal than a remote probe), ties broken by registry name
ascending. Dedupe (against the existing file AND within the
harvest) is by package identifier, remote URL and normalized
server name, applied in rank order so the best-ranked entry wins
a collision.

Verification results (npm/PyPI existence, remote probes) are
cached in a JSON file when ``--verify-cache`` is given, so a
re-run over unchanged upstream data does no new network checks
and yields a byte-identical file.

Python 3 standard library only.

Usage:
    python3 grow_marketplace.py --marketplace /path/to/marketplace.json \
        --blocklist /path/to/blocklist.json [--write] [--limit 210] \
        [--registry-snapshot raw.json] [--verify-cache cache.json] \
        [--report funnel.json]
"""

import argparse
import concurrent.futures
import datetime
import hashlib
import json
import os
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

REGISTRY_URL = "https://registry.modelcontextprotocol.io/v0/servers"
HERE = os.path.dirname(os.path.abspath(__file__))
EMBEDDED_CATALOG = os.path.join(HERE, "..", "catalog.json")
UA = {"User-Agent": "dias-marketplace-grow/1.0 (maintainer harvest)"}

MAX_ID_LEN = 40          # sanitized server-name budget (see docstring)
MIN_DESC_LEN = 30        # "meaningful description" floor, in chars
MAX_DESC_LEN = 300       # display cap, cut on a sentence boundary

# Words that mark a placeholder / toy entry when they appear as a
# token of the server's short name, or as a phrase in its
# description. Deliberately narrow: matching is token/phrase based,
# never substring based ("fastest" does not trip "test").
NAME_JUNK_TOKENS = {
    "test", "testing", "demo", "helloworld", "hello", "sample",
    "placeholder", "example", "dummy", "mock", "sandbox", "toy",
    "poc", "scratch", "temp", "tmp", "untitled", "myserver",
    "my", "foo", "bar", "baz", "lorem", "asdf", "xxx",
}
DESC_JUNK_PHRASES = [
    "hello world", "a test server", "test server for", "for testing",
    "example server", "sample server", "placeholder", "coming soon",
    "lorem ipsum", "todo:", "under construction", "just a test",
    "demo server",
]

# Brand tokens: a harvested server whose short name leans on one of
# these brands while its (Registry-verified) namespace does NOT
# belong to that brand is treated as a typosquat / unofficial
# duplicate of the bigger-name server and excluded. (Servers under
# the brand's own namespace, e.g. com.stripe/..., pass.)
BRAND_TOKENS = {
    "github", "gitlab", "slack", "notion", "stripe", "sentry",
    "linear", "atlassian", "jira", "confluence", "supabase",
    "cloudflare", "figma", "discord", "telegram", "whatsapp",
    "gmail", "gdrive", "openai", "chatgpt", "anthropic", "claude",
    "brave", "tavily", "firecrawl", "playwright", "postgres",
    "postgresql", "mysql", "mongodb", "redis", "docker",
    "kubernetes", "spotify", "youtube", "twitter", "airtable",
    "hubspot", "salesforce", "zoom", "dropbox", "evernote",
    "trello", "asana", "clickup", "monday", "shopify", "paypal",
    "coinbase", "binance",
}

# Deterministic category inference over the vocabulary the existing
# catalog already uses (first match wins, in this order).
CATEGORY_RULES = [
    ("browser", ["browser", "chrome", "web automation", "playwright", "puppeteer", "screenshot"]),
    ("search", ["search engine", "web search", "search api", "seo", "research data", "papers", "academic"]),
    ("database", ["database", "sql", "postgres", "mysql", "sqlite", "mongodb", "redis", "supabase", "data warehouse"]),
    ("code", ["git", "github", "code review", "developer", "coding", "repository", "ci/cd", "devops", "kubernetes", "docker", "codebase", "programming"]),
    ("files", ["filesystem", "file management", "files and", "local files", "document generation", "pdf", "convert"]),
    ("web", ["web scraping", "scrape", "crawl", "fetch url", "web content", "http requests", "website"]),
    ("docs", ["documentation", "docs", "knowledge base", "wiki"]),
    ("memory", ["memory", "knowledge graph", "remember", "context layer", "second brain"]),
    ("observability", ["monitoring", "observability", "error tracking", "analytics", "metrics", "logging", "security scan", "vulnerabilit", "uptime", "dns and email security"]),
    ("communication", ["email", "slack", "discord", "telegram", "whatsapp", "messaging", "sms", "chat", "social media", "phone call", "notification"]),
    ("payments", ["payment", "stripe", "billing", "invoice", "checkout", "finance", "financial", "banking", "accounting", "tax", "crypto", "trading", "stocks", "real estate", "property"]),
    ("productivity", ["task", "project management", "calendar", "notes", "productivity", "crm", "spreadsheet", "jobs", "hiring", "resume", "marketing", "lead", "sales", "design", "image generation", "video generation", "audio", "health", "fitness", "travel", "food", "recipe"]),
    ("infrastructure", ["cloud", "aws", "azure", "gcp", "infrastructure", "deployment", "hosting", "dns", "server management", "gateway"]),
    ("reasoning", ["reasoning", "thinking", "planning", "decision", "consensus"]),
]


# ------------------------------------------------------------------
# small helpers (pure)
# ------------------------------------------------------------------

def is_exact_version(v):
    """Same rule as catalog.rs `is_exact_version`."""
    return bool(v) and v != "latest" and not any(
        c in v for c in "^~><*|") and not any(c.isspace() for c in v)


def sanitize(name):
    """client.rs dias_tool_name sanitization for one component."""
    return re.sub(r"[^a-z0-9]", "_", name.lower())


def slugify(text):
    s = re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-")
    s = re.sub(r"-{2,}", "-", s)
    return s


def norm_url(url):
    p = urllib.parse.urlsplit(url.strip())
    return urllib.parse.urlunsplit(
        (p.scheme.lower(), p.netloc.lower(), p.path.rstrip("/"), "", "")).rstrip("/")


def tokens(text):
    return [t for t in re.split(r"[^a-z0-9]+", text.lower()) if t]


def deep_sorted(obj):
    return json.dumps(obj, sort_keys=True, ensure_ascii=False)


# ------------------------------------------------------------------
# registry feed
# ------------------------------------------------------------------

def fetch_registry(snapshot_path=None, snapshot_out=None):
    if snapshot_path:
        with open(snapshot_path, encoding="utf-8") as fh:
            return json.load(fh)
    servers, cursor = [], None
    while True:
        # version=latest: one record per server name (its latest
        # version); latest_active() still re-checks the
        # isLatest/status flags client-side, defensively.
        q = {"limit": 100, "version": "latest"}
        if cursor:
            q["cursor"] = cursor
        url = REGISTRY_URL + "?" + urllib.parse.urlencode(q)
        req = urllib.request.Request(url, headers={"Accept": "application/json", **UA})
        with urllib.request.urlopen(req, timeout=60) as resp:
            page = json.load(resp)
        servers.extend(page.get("servers", []))
        cursor = (page.get("metadata") or {}).get("nextCursor")
        if not cursor:
            break
        time.sleep(0.15)  # be polite to a preview API
    if snapshot_out:
        with open(snapshot_out, "w", encoding="utf-8") as fh:
            json.dump(servers, fh)
    return servers


def latest_active(servers):
    """One record per registry name: status active + isLatest.

    Falls back to the newest ``updatedAt`` when a name has no
    record flagged isLatest (kept only if that record is active).
    """
    by_name, fallback = {}, {}
    for rec in servers:
        srv = rec.get("server", rec)
        name = srv.get("name", "")
        meta = (rec.get("_meta") or {}).get(
            "io.modelcontextprotocol.registry/official", {})
        if not name:
            continue
        updated = meta.get("updatedAt", "")
        if name not in fallback or updated > fallback[name][0]:
            fallback[name] = (updated, rec)
        if meta.get("status") == "active" and meta.get("isLatest"):
            by_name[name] = rec
    for name, (_, rec) in fallback.items():
        if name in by_name:
            continue
        meta = (rec.get("_meta") or {}).get(
            "io.modelcontextprotocol.registry/official", {})
        if meta.get("status") == "active":
            by_name[name] = rec
    return by_name


# ------------------------------------------------------------------
# hygiene: install-hint derivation (mirrors sync_catalog.py)
# ------------------------------------------------------------------

def derive_hint(server):
    for pkg in server.get("packages", []) or []:
        kind = pkg.get("registryType") or pkg.get("registry_type") or ""
        ident = pkg.get("identifier") or ""
        ver = pkg.get("version") or ""
        if kind in ("npm", "pypi") and ident and is_exact_version(ver):
            return {"kind": kind, "package": ident, "version": ver}
    for rem in server.get("remotes", []) or []:
        if rem.get("type") in ("streamable-http", "http"):
            url = rem.get("url") or ""
            if url.startswith("https://"):
                return {"kind": "remote", "url": url}
    return None


def blocklist_hit(hint, all_packages, packages_rules, url_patterns):
    """App rule (import.rs evaluate_hygiene): a version-scoped rule
    blocks only its listed versions; an unscoped rule blocks all.
    Additionally (grow-tool conservatism) any OTHER package the
    record lists that is blocked at ALL versions also disqualifies
    the record."""
    def rule_blocks(name, version):
        for rule in packages_rules:
            if rule.get("name") != name:
                continue
            versions = rule.get("versions")
            if versions is None:
                return rule
            if version is not None and version in versions:
                return rule
        return None

    if hint["kind"] in ("npm", "pypi"):
        if rule_blocks(hint["package"], hint["version"]):
            return hint["package"]
        for ident in all_packages:
            r = rule_blocks(ident, None)
            if r is not None and r.get("versions") is None:
                return ident
    if hint["kind"] == "remote":
        for pat in url_patterns:
            if pat.get("pattern") and pat["pattern"] in hint["url"]:
                return hint["url"]
    return None


# ------------------------------------------------------------------
# network verification (cached)
# ------------------------------------------------------------------

class Verifier:
    def __init__(self, cache_path=None):
        self.cache_path = cache_path
        self.cache = {}
        if cache_path and os.path.exists(cache_path):
            with open(cache_path, encoding="utf-8") as fh:
                self.cache = json.load(fh)

    def save(self):
        if self.cache_path:
            with open(self.cache_path, "w", encoding="utf-8") as fh:
                json.dump(self.cache, fh, indent=1, sort_keys=True)

    def _get(self, url, timeout=15):
        req = urllib.request.Request(url, headers=UA)
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                return resp.status, resp.read(1 << 20)
        except urllib.error.HTTPError as e:
            return e.code, b""
        except Exception:
            return None, b""

    def package_exists(self, kind, package, version):
        key = f"pkg:{kind}:{package}@{version}"
        if key in self.cache:
            return self.cache[key]
        ok = False
        if kind == "npm":
            url = "https://registry.npmjs.org/" + urllib.parse.quote(package, safe="@/")
            status, body = self._get(url)
            if status == 200:
                try:
                    ok = version in (json.loads(body).get("versions") or {})
                except Exception:
                    ok = False
        else:
            url = f"https://pypi.org/pypi/{urllib.parse.quote(package, safe='')}/json"
            status, body = self._get(url)
            if status == 200:
                try:
                    data = json.loads(body)
                    ok = version in (data.get("releases") or {}) or \
                        (data.get("info") or {}).get("version") == version
                except Exception:
                    ok = False
        self.cache[key] = ok
        return ok

    def remote_responds(self, url):
        key = f"url:{url}"
        if key in self.cache:
            return self.cache[key]
        status, _ = self._get(url, timeout=10)
        # Any real HTTP response counts EXCEPT 404/410 (dead path).
        ok = status is not None and status not in (404, 410)
        self.cache[key] = ok
        return ok


# ------------------------------------------------------------------
# quality + ranking
# ------------------------------------------------------------------

def infer_category(name, description):
    hay = f"{name} {description}".lower()
    for cat, keys in CATEGORY_RULES:
        if any(k in hay for k in keys):
            return cat
    return "community"


def required_env_present(server, hint):
    def envs(obj):
        out = []
        for k in ("environmentVariables", "environment_variables"):
            out.extend(obj.get(k) or [])
        return out
    pools = []
    if hint["kind"] in ("npm", "pypi"):
        for pkg in server.get("packages", []) or []:
            if (pkg.get("identifier") or "") == hint["package"]:
                pools.extend(envs(pkg))
    else:
        for rem in server.get("remotes", []) or []:
            pools.extend(envs(rem))
    return any(e.get("isRequired") or e.get("required") for e in pools if isinstance(e, dict))


def cap_description(desc):
    desc = " ".join(desc.split())
    if len(desc) <= MAX_DESC_LEN:
        return desc
    cut = desc.rfind(". ", 0, MAX_DESC_LEN)
    if cut >= 100:
        return desc[:cut + 1]
    return desc[:MAX_DESC_LEN - 3].rstrip() + "..."


def rank_score(server, hint):
    name = server.get("name", "")
    namespace = name.split("/", 1)[0] if "/" in name else ""
    score = 0
    if namespace and not namespace.startswith("io.github."):
        score += 30      # DNS-verified vendor/domain namespace
    elif namespace.startswith("io.github."):
        score += 20      # GitHub-OAuth-verified namespace
    if server.get("title"):
        score += 5
    if server.get("websiteUrl"):
        score += 10
    if server.get("icons"):
        score += 5
    desc = server.get("description", "")
    if len(desc) >= 120:
        score += 10
    elif len(desc) >= 80:
        score += 6
    if (server.get("repository") or {}).get("url", "").startswith("https://github.com/"):
        score += 5
    if hint["kind"] in ("npm", "pypi"):
        # Locally installable and existence-verified at the exact
        # pin — a stronger verification than a remote probe.
        score += 12
    return score


GENERIC_IDS = {
    "mcp", "server", "mcp-server", "tools", "sdk", "cli", "all",
    "local", "context", "registry", "hub", "kit", "serve", "app",
    "api", "main", "core", "base", "data", "cloud", "web", "ai",
    "agent", "agents", "default", "official", "service", "platform",
    "mail", "email",
}

def publisher_display(namespace):
    if namespace.startswith("io.github."):
        return namespace[len("io.github."):]
    parts = namespace.split(".")
    # Reverse-DNS: the brand label follows the TLD label — and for
    # co/com/org-style second levels (au.com.ato, uk.co.postio) it
    # is the third label.
    idx = 1
    if len(parts) > 2 and parts[1] in ("com", "co", "org", "net", "gov", "edu", "ac"):
        idx = 2
    label = parts[idx] if len(parts) > idx else parts[-1]
    return label[:1].upper() + label[1:] if label else namespace


# ------------------------------------------------------------------
# main pipeline
# ------------------------------------------------------------------

def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--marketplace", required=True, help="path to DiasMarketplace marketplace.json")
    ap.add_argument("--blocklist", required=True, help="path to DiasMarketplace blocklist.json (canonical)")
    ap.add_argument("--embedded-catalog", default=EMBEDDED_CATALOG,
                    help="Dias catalog.json supplying the embedded blocklist (union partner)")
    ap.add_argument("--limit", type=int, default=210, help="max NEW entries to add in one run (default 210)")
    ap.add_argument("--max-total", type=int, default=234,
                    help="never grow the file past this many entries in total (default 234 = 24 curated + 210 harvested); "
                         "the room left under this cap bounds the run, so re-running on an already-grown file is a no-op")
    ap.add_argument("--registry-snapshot", help="read raw registry records from this JSON file instead of fetching")
    ap.add_argument("--snapshot-out", help="also save the fetched raw registry records here")
    ap.add_argument("--verify-cache", help="JSON cache of npm/PyPI/remote verification results")
    ap.add_argument("--report", help="write the funnel report (JSON) here")
    ap.add_argument("--write", action="store_true", help="apply (default: dry-run)")
    args = ap.parse_args(argv)

    with open(args.marketplace, encoding="utf-8") as fh:
        marketplace = json.load(fh)
    with open(args.blocklist, encoding="utf-8") as fh:
        repo_blocklist = json.load(fh)
    with open(args.embedded_catalog, encoding="utf-8") as fh:
        embedded = json.load(fh)

    if marketplace.get("version") != 1:
        print("error: marketplace payload version is not 1", file=sys.stderr)
        return 1

    existing = marketplace["entries"]
    existing_before = deep_sorted(existing)

    # Room under the total cap bounds this run; an already-grown
    # file leaves zero room and the run is an idempotent no-op.
    room = max(0, args.max_total - len(existing)) if args.max_total else args.limit
    effective_limit = min(args.limit, room)

    # Effective blocklist = repo (canonical) ∪ embedded (union,
    # add-only, mirroring catalog.rs union_blocklist semantics for
    # our purposes: a rule from either side applies).
    pkg_rules, url_patterns, seen_rule = [], [], set()
    for src in (repo_blocklist, embedded.get("blocklist", {})):
        for r in src.get("packages", []):
            key = (r.get("name"), tuple(r.get("versions") or []))
            if key not in seen_rule:
                seen_rule.add(key)
                pkg_rules.append(r)
        for p in src.get("url_patterns", []):
            if p.get("pattern") not in {x.get("pattern") for x in url_patterns}:
                url_patterns.append(p)

    # Dedupe keys of everything already shipped.
    used_ids = {e["id"] for e in existing}
    used_pkg, used_url, used_sname = set(), set(), set()
    for e in existing:
        hint = e.get("install") or {}
        if hint.get("package"):
            used_pkg.add(hint["package"].lower())
        if hint.get("url"):
            used_url.add(norm_url(hint["url"]))
        used_sname.add(sanitize(e["id"]))
        tmpl = e.get("config_template") or {}
        for a in tmpl.get("args") or []:
            if isinstance(a, str) and "@" in a and not a.startswith("-"):
                used_pkg.add(a.rsplit("@", 1)[0].lower())
        if tmpl.get("url"):
            used_url.add(norm_url(tmpl["url"]))

    funnel = {"registry_records_total": 0, "latest_active_servers": 0}
    reasons = {}

    def bump(stage, reason, n=1):
        funnel[stage] = funnel.get(stage, 0) + n
        if reason:
            reasons[f"{stage}:{reason}"] = reasons.get(f"{stage}:{reason}", 0) + n

    raw = fetch_registry(args.registry_snapshot, args.snapshot_out)
    funnel["registry_records_total"] = len(raw)
    latest = latest_active(raw)
    funnel["latest_active_servers"] = len(latest)

    # ---- stage 1: machine hygiene --------------------------------
    candidates = []  # (server, hint, entry_id, meta_updated)
    for name in sorted(latest):
        rec = latest[name]
        server = rec.get("server", rec)
        meta = (rec.get("_meta") or {}).get(
            "io.modelcontextprotocol.registry/official", {})
        hint = derive_hint(server)
        if hint is None:
            bump("hygiene_dropped", "no derivable install (no exact-pinned npm/pypi, no https streamable-http remote)")
            continue
        all_pkgs = [p.get("identifier") for p in server.get("packages", []) or [] if p.get("identifier")]
        hit = blocklist_hit(hint, all_pkgs, pkg_rules, url_patterns)
        if hit:
            bump("hygiene_dropped", f"blocklist hit ({hit})")
            continue
        short = name.rsplit("/", 1)[-1]
        entry_id = slugify(short)
        if not entry_id or not server.get("name"):
            bump("hygiene_dropped", "empty id/name")
            continue
        if len(sanitize(entry_id)) > MAX_ID_LEN:
            bump("hygiene_dropped", f"server name over budget (sanitized id > {MAX_ID_LEN} chars)")
            continue
        # dedupe vs existing file (package / url / server name / id)
        if entry_id in used_ids or sanitize(entry_id) in used_sname:
            bump("hygiene_dropped", "already in catalog (id/server name)")
            continue
        if hint["kind"] in ("npm", "pypi") and hint["package"].lower() in used_pkg:
            bump("hygiene_dropped", "already in catalog (package)")
            continue
        if hint["kind"] == "remote" and norm_url(hint["url"]) in used_url:
            bump("hygiene_dropped", "already in catalog (remote URL)")
            continue
        candidates.append({
            "registry_name": name, "server": server, "hint": hint,
            "id": entry_id, "updated": meta.get("updatedAt", ""),
        })
    funnel["after_hygiene"] = len(candidates)

    # ---- stage 2: quality (static criteria) ----------------------
    survivors = []
    for c in candidates:
        server, hint = c["server"], c["hint"]
        name = c["registry_name"]
        namespace = name.split("/", 1)[0] if "/" in name else ""
        if "/" not in name or "." not in namespace:
            bump("quality_dropped", "namespace not a Registry-verified reverse-DNS/GitHub namespace")
            continue
        repo = (server.get("repository") or {}).get("url", "")
        if not repo.startswith(("https://", "http://")):
            bump("quality_dropped", "no public repository URL")
            continue
        desc = " ".join((server.get("description") or "").split())
        if len(desc) < MIN_DESC_LEN:
            bump("quality_dropped", f"description missing/too short (< {MIN_DESC_LEN} chars)")
            continue
        short = name.rsplit("/", 1)[-1]
        toks = set(tokens(short))
        if toks & NAME_JUNK_TOKENS:
            bump("quality_dropped", "placeholder/test/demo-style name")
            continue
        if any(re.fullmatch(r"v\d+", t) for t in toks):
            bump("quality_dropped", "version-suffixed duplicate listing (e.g. -v2 of the same server)")
            continue
        if slugify(short) in GENERIC_IDS:
            bump("quality_dropped", "ultra-generic server name (mcp/server/tools/...) — not a distinguishable catalog entry")
            continue
        low = desc.lower()
        if any(p in low for p in DESC_JUNK_PHRASES):
            bump("quality_dropped", "placeholder/test/demo-style description")
            continue
        brands = ({t for t in toks if t in BRAND_TOKENS} |
                  {t for t in BRAND_TOKENS if t in short.lower().replace("-", "")})
        ns_low = namespace.lower()
        if any(b not in ns_low and f"io.github.{b}" not in ns_low for b in brands):
            bump("quality_dropped", "brand name under a namespace that does not own the brand (typosquat/duplicate)")
            continue
        if hint["kind"] == "remote" and not namespace.startswith("io.github."):
            # Vendor-documented endpoint: for a DNS-verified domain
            # namespace, the endpoint must live on the publisher's
            # own domain (the reversed namespace), or on the
            # repository / website host named in the same record.
            host = urllib.parse.urlsplit(hint["url"]).netloc.lower()
            ns_domain = ".".join(reversed(namespace.split("."))).lower()
            allowed = {ns_domain}
            for u in (repo, server.get("websiteUrl") or ""):
                h = urllib.parse.urlsplit(u).netloc.lower()
                if h:
                    allowed.add(h[4:] if h.startswith("www.") else h)
            if not any(host == a or host.endswith("." + a) for a in allowed):
                bump("quality_dropped", "remote endpoint not on the publisher's namespace/repository/website domain")
                continue
        c["repo"] = repo
        c["desc"] = desc
        c["namespace"] = namespace
        c["score"] = rank_score(server, hint)
        survivors.append(c)
    funnel["after_quality_static"] = len(survivors)

    # Rank, then dedupe within the harvest in rank order.
    survivors.sort(key=lambda c: (-c["score"], c["registry_name"]))
    ranked, seen_pkg, seen_url, seen_sname, seen_id = [], set(), set(), set(), set()
    seen_desc = {" ".join((e.get("description") or "").lower().split()) for e in existing}
    ns_counts = {}
    for c in survivors:
        hint = c["hint"]
        pkg_key = hint["package"].lower() if hint["kind"] in ("npm", "pypi") else None
        url_key = norm_url(hint["url"]) if hint["kind"] == "remote" else None
        if pkg_key and pkg_key in seen_pkg:
            bump("quality_dropped", "duplicate package within harvest")
            continue
        if url_key and url_key in seen_url:
            bump("quality_dropped", "duplicate remote URL within harvest")
            continue
        if sanitize(c["id"]) in seen_sname:
            bump("quality_dropped", "duplicate normalized server name within harvest")
            continue
        if c["id"] in seen_id:
            bump("quality_dropped", "duplicate id within harvest")
            continue
        desc_key = " ".join(c["desc"].lower().split())
        if desc_key in seen_desc:
            bump("quality_dropped", "duplicate description within harvest (same server listed twice)")
            continue
        if ns_counts.get(c["namespace"], 0) >= 3:
            bump("quality_dropped", "namespace cap (max 3 entries per publisher namespace)")
            continue
        if pkg_key:
            seen_pkg.add(pkg_key)
        if url_key:
            seen_url.add(url_key)
        seen_sname.add(sanitize(c["id"]))
        seen_id.add(c["id"])
        seen_desc.add(" ".join(c["desc"].lower().split()))
        ns_counts[c["namespace"]] = ns_counts.get(c["namespace"], 0) + 1
        ranked.append(c)
    funnel["after_dedupe"] = len(ranked)

    funnel["effective_limit"] = effective_limit
    # ---- stage 3: network verification + stratified selection ----
    # Selection is stratified by kind so the shelf stays balanced
    # between locally-installable packages and hosted remotes
    # (targets for the default limit of 210: npm 110, pypi 40,
    # remote 60; scaled proportionally for other limits). A kind
    # that underfills its target backfills from the other kinds in
    # global rank order. Verification covers each kind's window
    # (2x its target) plus the global top-`limit`, so failures are
    # backfilled by next-best survivors of the same kind first.
    targets = {}
    raw_targets = {"npm": 110, "pypi": 40, "remote": 60}
    scale = effective_limit / float(sum(raw_targets.values()))
    for k, v in raw_targets.items():
        targets[k] = max(1, int(round(v * scale)))
    by_kind = {"npm": [], "pypi": [], "remote": []}
    for c in ranked:
        by_kind[c["hint"]["kind"]].append(c)
    pool, pool_ids = [], set()
    for kind, lst in by_kind.items():
        for c in lst[: targets[kind] * 2]:
            if id(c) not in pool_ids:
                pool_ids.add(id(c)); pool.append(c)
    for c in ranked[: effective_limit]:
        if id(c) not in pool_ids:
            pool_ids.add(id(c)); pool.append(c)

    verifier = Verifier(args.verify_cache)

    def run_check(c):
        hint = c["hint"]
        if hint["kind"] in ("npm", "pypi"):
            return c, verifier.package_exists(hint["kind"], hint["package"], hint["version"])
        return c, verifier.remote_responds(hint["url"])

    results = {}
    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as ex:
        for c, ok in ex.map(run_check, pool):
            results[id(c)] = ok
    verifier.save()
    for c in pool:
        if not results.get(id(c)):
            hint = c["hint"]
            what = f"{hint['package']}@{hint['version']}" if hint["kind"] != "remote" else hint["url"]
            bump("verify_dropped", f"package missing at pinned version or remote not responding ({what})")

    shipped, shipped_ids = [], set()
    for kind, lst in by_kind.items():
        taken = 0
        for c in lst:
            if taken >= targets[kind] or len(shipped) >= effective_limit:
                break
            if id(c) in results and results[id(c)] and id(c) not in shipped_ids:
                shipped.append(c); shipped_ids.add(id(c)); taken += 1
    if len(shipped) < effective_limit:  # backfill in global rank order
        for c in ranked:
            if len(shipped) >= effective_limit:
                break
            if id(c) in results and results[id(c)] and id(c) not in shipped_ids:
                shipped.append(c); shipped_ids.add(id(c))
    funnel["shipped_new"] = len(shipped)
    funnel["kind_targets"] = targets
    funnel["reasons"] = reasons

    # ---- emit entries ---------------------------------------------
    new_entries = []
    for c in shipped:
        server, hint = c["server"], c["hint"]
        title = (server.get("title") or "").strip()
        display = title if title else c["id"].replace("-", " ").title()
        version = hint["version"] if hint["kind"] in ("npm", "pypi") else ""
        transport = "http" if hint["kind"] == "remote" else "stdio"
        key_badge = "free_key" if hint["kind"] == "remote" or required_env_present(server, hint) else "keyless"
        entry = {
            "category": infer_category(display, c["desc"]),
            "config_template": {},
            "description": cap_description(c["desc"]),
            "featured": False,
            "id": c["id"],
            "install": hint,
            "key_badge": key_badge,
            "license": "",
            "name": display,
            "publisher": publisher_display(c["namespace"]),
            "required_secrets": [],
            "risk_notes": [],
            "source_url": c["repo"],
            "transport": transport,
            "verified": False,
            "version": version,
        }
        new_entries.append(entry)
    new_entries.sort(key=lambda e: e["id"])

    kinds = {}
    for e in new_entries:
        kinds[e["install"]["kind"]] = kinds.get(e["install"]["kind"], 0) + 1
    funnel["new_by_kind"] = kinds
    funnel["total_entries_after"] = len(existing) + len(new_entries)

    print(json.dumps(funnel, indent=2, sort_keys=True))
    if args.report:
        with open(args.report, "w", encoding="utf-8") as fh:
            json.dump({"funnel": funnel,
                       "shipped": [c["registry_name"] for c in shipped]},
                      fh, indent=2, sort_keys=True)

    if not new_entries:
        print("no new entries — file untouched (idempotent no-op)")
        return 0
    if not args.write:
        print(f"dry-run: {len(new_entries)} new entries would be added (pass --write)")
        return 0

    marketplace["entries"] = existing + new_entries
    assert deep_sorted(marketplace["entries"][:len(existing)]) == existing_before, \
        "existing entries must be preserved deep-equal"
    newest = max((c["updated"][:10] for c in shipped if c["updated"]), default="")
    if newest and newest > (marketplace.get("registry_synced_at") or ""):
        marketplace["registry_synced_at"] = newest
    out = json.dumps(marketplace, indent=2, sort_keys=True, ensure_ascii=False) + "\n"
    with open(args.marketplace, "w", encoding="utf-8") as fh:
        fh.write(out)
    print(f"wrote {args.marketplace}: {len(existing)} existing + {len(new_entries)} new "
          f"= {len(marketplace['entries'])} entries, {len(out.encode())} bytes")
    return 0


if __name__ == "__main__":
    sys.exit(main())
