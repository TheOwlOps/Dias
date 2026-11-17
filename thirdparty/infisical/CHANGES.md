# Boom changes vs upstream @infisical/mcp@0.1.0

## 1. Secret masking is ON by default

Upstream reads `INFISICAL_MASK_SECRET_VALUES` with a default of
`false`: unless the operator sets the variable, secret values are
returned to the model in plain text. Boom's security review flagged
this as the server's highest risk and required every manual install
to set the variable after the fact.

The fork flips that one default in `dist/index.js` (the env schema:
`INFISICAL_MASK_SECRET_VALUES: stringBoolean(false)` →
`stringBoolean(true)`), so a Boom install masks secret values out of
the box. Setting `INFISICAL_MASK_SECRET_VALUES=false` in the server's
env still turns masking off — the owner's explicit choice wins, it is
just no longer the silent default.

That is the only code change in this fork. Everything else is the
upstream 0.1.0 build, byte for byte (see `UPSTREAM.md` for the
pre-change hashes).

## 2. Files not vendored

`README.md` and `sbom.cdx.json` from the upstream package are omitted
(documentation and a generated bill of materials; both remain
available upstream). `UPSTREAM.md` and this file are Boom's own
additions, as required by `thirdparty/README.md`.
