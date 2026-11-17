# Upstream — @infisical/mcp

| | |
|---|---|
| Upstream project | Infisical MCP server (official) |
| Upstream repo | https://github.com/Infisical/infisical-mcp-server |
| Forked from | npm package `@infisical/mcp@0.1.0` (the exact tarball Boom's MCP security review vetted and live-verified: spawn + handshake + `tools/list` = 11 tools) |
| License | Apache-2.0 — see `LICENSE` in this directory, verbatim from the upstream package |
| Fork date | 2026-11-17 |

Provenance hashes of the upstream tarball files, before any Boom change:

- `dist/index.js` — sha256 `4b822d3172fced040decc7d21d261b9f04c16cb13c15bb84e5989b5e8245d1b1`
- `package.json` — sha256 `0c25bf391d6caa6a0c13b38259f5d6b3c92193081ca513193b3b56f5098e9d95`

The vendored copy is the package's published build (`dist/index.js`, a
single bundled CommonJS file) plus its `package.json` and
`npm-shrinkwrap.json`, so the runtime dependencies
(`@modelcontextprotocol/sdk`, `axios`, `zod`) install at provision time
at exactly the versions the shrinkwrap pins. The upstream `README.md`
and `sbom.cdx.json` are not vendored; they live in the upstream repo /
package.

This is a fork maintained by Boom, not an Infisical product. Behaviour
differences from upstream are listed in `CHANGES.md`.
