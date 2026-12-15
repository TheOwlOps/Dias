---
name: sec-secure-code-review
description: "Review code for exploitable flaws, not just style issues."
version: 1.0.0
author: Dias Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  dias:
    tags: [security, code-review, sast, vulnerabilities]
    related_skills: [security-audit, sec-web-vulns, sec-crypto-pitfalls]
---

# Secure Code Review

A manual, security-first review method for any language Dias touches
(Rust, TypeScript, Python, Kotlin). Automated scanning
(`security-audit` skill, linters, SAST) finds patterns; this review
finds *logic* — the flaws scanners structurally miss.

## Method

### 1. Frame before reading

Answer first: What does this code protect? Where does untrusted data
enter? What can this component do if fully compromised (which keys,
which network, which users)? Read the threat model if one exists
(`sec-threat-modeling`); skim git history for security-relevant churn.

### 2. Follow the data (source → sink)

Trace untrusted inputs to dangerous sinks. The sinks per ecosystem:

- **Execution**: shell/process spawn with string-built commands,
  `eval`-family, template engines rendering user strings, dynamic
  imports, deserialization of untrusted bytes (pickle, Java
  serialization, `yaml.load` unsafe, prototype pollution in JS).
- **Queries**: SQL/NoSQL/LDAP built by concatenation; ORM escape
  hatches (`raw`, `unsafe` blocks, string `where` clauses).
- **Filesystem**: paths joined from user input without normalization
  (traversal), symlink following, zip/tar extraction without entry
  checks (Zip Slip), world-writable outputs.
- **Network**: outbound requests to user-chosen URLs (SSRF),
  TLS verification disabled, redirects followed into private ranges.
- **Output**: values rendered into HTML/JS/SQL/shell/logs without
  the encoding that context requires; error objects leaking stacks,
  SQL, or internal paths to the client.
- **Crypto/secrets**: anything flagged by `sec-crypto-pitfalls`;
  secrets in code, logs, or error messages.

### 3. Interrogate the checks

For each sensitive operation ask, in order:

1. **Authentication** — is the caller proven to be who they claim,
   on *this* path, not just at the front door?
2. **Authorization** — is *this object* checked against *this user*
   server-side (BOLA lives here), on reads and writes?
3. **Validation** — allowlist or denylist? Denylist loses.
4. **Failure mode** — when the check throws or the dependency times
   out, does the code fail *closed*? (OWASP A10:2025 exists because
   error paths skip checks.)
5. **Race** — check-then-act pairs (balance, stock, one-time codes)
   without transactions/locks are TOCTOU findings.

### 4. Diff-focused pass

For a change under review: what new entry points, permissions, or
data flows did this diff add? Review the *delta against the frame
from step 1*, and re-check callers of any function whose contract
changed ("now expects pre-validated input" is a vulnerability
announcement).

### 5. Output

Findings in the `security-audit` shape — severity, file, line,
category, the concrete attack ("an attacker who controls X reaches
Y because Z"), and the fix as a code pattern. Separate *proven*
findings from *suspicions* and say what would prove each suspicion.
End with what you did **not** review (scope honesty).

## Pitfalls

- Reviewing style while authz burns. Spend attention proportional
  to blast radius.
- "Framework handles it" — frameworks handle the default path;
  findings live in the overrides, raw queries, and custom middleware.
- Approving crypto or auth code on vibes. Route it through
  `sec-auth-session` / `sec-crypto-pitfalls` checklists line by line.

## References

- OWASP Code Review Guide; OWASP ASVS (control checklist)
- CWE Top 25; language-specific cheat sheets (OWASP Cheat Sheet Series)
