#!/usr/bin/env python3
"""Sync the Community section of Dias's MCP catalog from the Official
MCP Registry.

MAINTAINER TOOL ONLY. Dias never queries the Registry at runtime —
the app ships the snapshot in ``../catalog.json`` and serves exactly
that. Run this script by hand when refreshing the snapshot.

Rules (see ../CATALOG.md):
  * Fetches GET https://registry.modelcontextprotocol.io/v0.1/servers
    with cursor pagination and ``updated_since`` set to the current
    catalog's ``registry_synced_at``.
  * Maps feed results into Community metadata (name / publisher /
    description / source_url) plus an ``install`` hint derived from
    the registry ``packages[]`` / ``remotes[]`` — Community entries
    never carry a runnable ``config_template`` in the file; Dias
    derives the runnable config from the hint at serve time.
    Hint rules: first npm/pypi package with an EXACT version wins;
    else the first streamable-http remote with an https URL wins;
    ``sse`` remotes get NO hint (catalog data stays honest — Dias
    only rewrites sse->http in the importer for user-pasted
    configs, not for catalog data).
  * NEVER overwrites Featured entries or their version pins. If a
    feed entry collides with a Featured id/name, the drift is only
    REPORTED (printed), never applied.
  * Re-checks every blocklist package name against the feed and
    reports any that are (back) in the registry.
  * Dry-run by default: prints a diff report and writes nothing.
    ``--write`` applies the Community updates and bumps
    ``registry_synced_at`` to today (UTC).

Python 3 standard library only.
"""

import argparse
import datetime
import json
import os
import sys
import urllib.parse
import urllib.request

REGISTRY_URL = "https://registry.modelcontextprotocol.io/v0.1/servers"
CATALOG_PATH = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "catalog.json")


def fetch_feed(updated_since, limit_pages=20):
    """Yield server objects from the registry feed (cursor pages)."""
    params = {}
    if updated_since:
        # The feed requires an RFC3339 timestamp; the catalog stores
        # a plain date — expand it to the start of that day (UTC).
        if "T" not in updated_since:
            updated_since = updated_since + "T00:00:00Z"
        params["updated_since"] = updated_since
    cursor = None
    for _ in range(limit_pages):
        q = dict(params)
        if cursor:
            q["cursor"] = cursor
        url = REGISTRY_URL + "?" + urllib.parse.urlencode(q)
        req = urllib.request.Request(url, headers={"Accept": "application/json"})
        with urllib.request.urlopen(req, timeout=30) as resp:
            page = json.load(resp)
        servers = page.get("servers", [])
        for srv in servers:
            yield srv
        cursor = (page.get("metadata") or {}).get("next_cursor")
        if not cursor:
            break


def feed_metadata(srv):
    """Map one registry server object onto Community metadata."""
    server = srv.get("server", srv)
    name = server.get("name", "")
    title = server.get("title") or name.rsplit("/", 1)[-1]
    publisher = name.split("/", 1)[0] if "/" in name else ""
    repo = (server.get("repository") or {}).get("url", "")
    return {
        "id": title.lower().replace(" ", "-"),
        "name": title,
        "publisher": publisher,
        "description": server.get("description", ""),
        "source_url": repo,
    }


def _is_exact_version(v):
    return bool(v) and v != "latest" and not any(c in v for c in "^~><*|") and not any(c.isspace() for c in v)


def feed_install_hint(server):
    """Derive an install hint from a registry server object.

    Returns a dict like {"kind": "npm", "package": ..., "version": ...},
    {"kind": "pypi", ...} or {"kind": "remote", "url": ...}, or None.
    SSE remotes deliberately yield None (see module docstring).
    """
    for pkg in server.get("packages", []) or []:
        kind = pkg.get("registryType") or pkg.get("registry_type") or pkg.get("type") or ""
        ident = pkg.get("identifier") or ""
        ver = pkg.get("version") or ""
        if kind in ("npm", "pypi") and ident and _is_exact_version(ver):
            return {"kind": kind, "package": ident, "version": ver}
    for rem in server.get("remotes", []) or []:
        rtype = rem.get("type") or ""
        url = rem.get("url") or ""
        if rtype in ("streamable-http", "http") and url.startswith("https://"):
            return {"kind": "remote", "url": url}
        # sse (and any other type): no hint — documented above.
    return None


def main(argv=None):
    global REGISTRY_URL
    ap = argparse.ArgumentParser(
        description="Sync Dias's MCP catalog Community snapshot from the Official MCP Registry (dry-run by default)."
    )
    ap.add_argument("--write", action="store_true",
                    help="apply Community updates and bump registry_synced_at (default: dry-run report only)")
    ap.add_argument("--catalog", default=CATALOG_PATH,
                    help="path to catalog.json (default: ../catalog.json next to this script)")
    ap.add_argument("--registry-url", default=REGISTRY_URL,
                    help="registry feed base URL (for testing against a fixture server)")
    args = ap.parse_args(argv)

    REGISTRY_URL = args.registry_url

    with open(args.catalog, encoding="utf-8") as fh:
        catalog = json.load(fh)

    featured = [e for e in catalog["entries"] if e.get("featured")]
    community = [e for e in catalog["entries"] if not e.get("featured")]
    featured_names = {e["name"].lower() for e in featured} | {e["id"] for e in featured}
    blocked_names = {p["name"] for p in catalog.get("blocklist", {}).get("packages", [])}

    print(f"catalog: {len(featured)} featured, {len(community)} community, "
          f"synced_at={catalog.get('registry_synced_at')}")
    print(f"fetching registry feed (updated_since={catalog.get('registry_synced_at')}) ...")

    try:
        feed = list(fetch_feed(catalog.get("registry_synced_at")))
    except Exception as exc:  # network / proxy / feed-format failure
        print(f"error: registry fetch failed: {exc}", file=sys.stderr)
        return 1
    print(f"feed: {len(feed)} server(s) changed since the snapshot")

    drift = []
    vendored_drift = []
    blocked_in_feed = []
    new_community = {e["id"]: e for e in community}
    # Vendored entries (install.kind == "vendored") point at code that
    # ships inside Dias under thirdparty/ — the feed must never
    # rewrite them back into registry packages. Report-only, exactly
    # like Featured entries.
    vendored_ids = {e["id"] for e in community
                    if (e.get("install") or {}).get("kind") == "vendored"}
    added = updated = 0
    for srv in feed:
        meta = feed_metadata(srv)
        server = srv.get("server", srv)
        raw_name = server.get("name", "")
        pkg_names = set()
        for pkg in server.get("packages", []) or []:
            if pkg.get("identifier"):
                pkg_names.add(pkg["identifier"])
        if pkg_names & blocked_names or raw_name in blocked_names:
            blocked_in_feed.append(raw_name or sorted(pkg_names))
            continue
        if meta["id"] in featured_names or meta["name"].lower() in featured_names:
            drift.append(meta)
            continue
        if meta["id"] in vendored_ids:
            vendored_drift.append(meta)
            continue
        existing = new_community.get(meta["id"])
        hint = feed_install_hint(server)
        if hint is None and existing is not None:
            hint = existing.get("install")  # preserve a curated hint the feed window lacks
        transport = (existing or {}).get("transport", "stdio")
        version = ""
        if hint is not None:
            if hint.get("kind") == "remote":
                transport = "http"
            elif hint.get("kind") in ("npm", "pypi"):
                transport = "stdio"
                version = hint.get("version", "")
        entry = {
            "id": meta["id"],
            "name": meta["name"],
            "publisher": meta["publisher"],
            "verified": False,
            "featured": False,
            "category": (existing or {}).get("category", "community"),
            "description": meta["description"],
            "license": (existing or {}).get("license", ""),
            "key_badge": (existing or {}).get("key_badge", "keyless"),
            "transport": transport,
            "version": version,
            "config_template": {},
            "required_secrets": [],
            "risk_notes": [],
        }
        if hint is not None:
            entry["install"] = hint
        if meta["source_url"]:
            entry["source_url"] = meta["source_url"]
        if existing is None:
            added += 1
        elif existing.get("description") != entry["description"] or \
                existing.get("publisher") != entry["publisher"] or \
                existing.get("install") != entry.get("install"):
            updated += 1
        new_community[meta["id"]] = entry

    print(f"community: +{added} new, {updated} updated, {len(new_community)} total")
    if drift:
        print(f"FEATURED DRIFT (report only — featured entries are never overwritten):")
        for d in drift:
            print(f"  - {d['name']} ({d['id']}): feed description/publisher differ; "
                  f"check the pin by hand before touching the entry")
    if vendored_drift:
        print(f"VENDORED (report only — vendored entries ship inside Dias and are never overwritten):")
        for d in vendored_drift:
            print(f"  - {d['name']} ({d['id']}): upstream changed; review the fork "
                  f"under thirdparty/ by hand if the change matters")
    if blocked_in_feed:
        print("BLOCKLIST names present in the feed (expected — the block stands):")
        for b in blocked_in_feed:
            print(f"  - {b}")
    else:
        print("blocklist: no blocked package names found in the changed feed window")

    if not args.write:
        print("dry-run: nothing written (pass --write to apply)")
        return 0

    catalog["entries"] = featured + sorted(new_community.values(), key=lambda e: e["id"])
    catalog["registry_synced_at"] = datetime.datetime.now(datetime.timezone.utc).date().isoformat()
    with open(args.catalog, "w", encoding="utf-8") as fh:
        json.dump(catalog, fh, indent=2, sort_keys=True, ensure_ascii=False)
        fh.write("\n")
    print(f"wrote {args.catalog} (registry_synced_at={catalog['registry_synced_at']})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
