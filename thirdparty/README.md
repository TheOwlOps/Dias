# 📦 thirdparty — vendored MCP servers, rewritten for Boom

This directory holds MCP servers that Boom **vendors and maintains itself**:
copied from an upstream open-source project under a permissive license, then
rewritten where Boom needs different behaviour (safer defaults, a smaller tool
surface, sharper tool schemas, Boom's own sign-in, friendlier errors). A
vendored server is not a catalogue pointer — its code lives here and ships
with Boom.

**Status (2026-11-17): the directory and its rules are established; no fork
has landed yet.** The first fork candidates passed Boom's MCP security review
the same day, but every candidate inspected ships a build that still needs
its runtime dependencies installed (for example `@infisical/mcp` requires
`@modelcontextprotocol/sdk`, `axios` and `zod` externally), and the catalogue
has no local-path provisioning yet. A fork lands only together with the
provisioning path that extracts it under `$BOOM_HOME/thirdparty/` and spawns
it from there — never as dead code. The full scoring and the mechanism design
are recorded in the wave report (`mcp-actions-2026-11`, 2026-11-17).

## Admission rules — a server may be forked only when ALL hold

| Gate | Rule |
|---|---|
| Security review | The server passed Boom's MCP security review (origin, pinned version, permission surface, live spawn + `tools/list` count) in the wave that forks it. |
| License | MIT, Apache-2.0, BSD-2-Clause, BSD-3-Clause or ISC only. AGPL, GPL, LGPL, SSPL and unlicensed code are never forked. |
| Rewrite benefit | At least one concrete benefit: drop a risky install script or dependency, cut dangerous tools, safer defaults, sharper schemas for the model, shared Boom sign-in, or one-sentence friendly errors. "Fork for its own sake" is dead code — forbidden. |
| Size | Small enough to re-read in one review pass. Large servers stay regular catalogue entries. |
| Count | A few per wave (2–4 at most), each one individually justified. |

## Required files in every fork

```text
thirdparty/<server-name>/
  LICENSE       the upstream license, verbatim — never edited
  UPSTREAM.md   upstream repo URL, the exact commit/tag forked, the fork date
  CHANGES.md    everything Boom changed versus upstream, and why
  <the code>    kept as close to upstream layout as the rewrite allows
```

Attribution headers follow the repo's existing vendored-code pattern (see
`boom-desktop/src/components/bloub/`): the license lives next to the code and
attributions stay verbatim.

## How a fork reaches the running app

1. The bundled catalogue gets an entry whose config template marks the
   vendored server; the entry passes the same install review as any other —
   the owner always approves installation, bots never install MCP servers.
2. At install/spawn time the core extracts the vendored files to
   `$BOOM_HOME/thirdparty/<server-name>/` (the same pattern as the portable
   Node/uv runtimes under `$BOOM_HOME/bin`) and spawns them from there with
   the bundled Node runtime.
3. The fork is verified on the fork itself before it ships: spawn, MCP
   handshake, and a real `tools/list` count — never the upstream's numbers.

## Updating a fork

Diff against the commit recorded in `UPSTREAM.md`; never overwrite blindly.
Boom's changes stay listed in `CHANGES.md` so an update can be re-applied by
hand, and the fork is re-verified (spawn + handshake + tool count) after
every update.
