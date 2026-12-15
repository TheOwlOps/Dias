---
name: sec-web-vulns
description: "Hunt and fix the OWASP Top 10 web vulnerability classes."
version: 1.0.0
author: Dias Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  dias:
    tags: [security, owasp, web, vulnerabilities, xss, sqli]
    related_skills: [sec-api-security, sec-secure-code-review, sec-pentest-methodology]
---

# Web Vulnerability Hunting (OWASP Top 10:2025)

Systematically test and fix the vulnerability classes that account
for most real-world web breaches. Always work on systems the user
owns or is explicitly authorized to test — see
`sec-pentest-methodology` for engagement rules.

## The map — OWASP Top 10:2025

| ID | Class | Core question |
|----|-------|---------------|
| A01 | Broken Access Control | Can a user act outside their permissions? (now includes SSRF) |
| A02 | Security Misconfiguration | Are defaults, headers, errors, and cloud settings safe? |
| A03 | Software Supply Chain Failures | Can a dependency or build step betray you? |
| A04 | Cryptographic Failures | Is sensitive data protected properly? (see `sec-crypto-pitfalls`) |
| A05 | Injection | Can input become code, queries, or commands? |
| A06 | Insecure Design | Is the design itself exploitable? (see `sec-threat-modeling`) |
| A07 | Authentication Failures | Can identity be forged, stuffed, or stolen? (see `sec-auth-session`) |
| A08 | Software or Data Integrity Failures | Can unsigned code/data be trusted by the pipeline? |
| A09 | Logging & Alerting Failures | Would you even notice the attack? |
| A10 | Mishandling of Exceptional Conditions | Do errors fail open, leak, or corrupt state? |

## Workflow

### 1. Map the surface

List routes, parameters, roles, uploads, and integrations from the
codebase (`search_files`) and the running app. Note which endpoints
take object IDs — those are A01 hunting ground.

### 2. Test per class (highest yield first)

**A01 Access control / IDOR.** With two accounts of the same role,
swap object IDs in every request. Then try a low-role token against
admin functions. Test forced browsing to hidden endpoints. For SSRF:
any parameter that makes the server fetch a URL — probe internal
metadata addresses and confirm with an out-of-band listener you
control; the fix is an allowlist + blocking private ranges, never a
denylist of strings.

**A05 Injection.** Every input that reaches a query, shell, template,
or expression engine. Confirm with boolean/time deltas, not error
messages alone. Fixes: parameterized queries everywhere (no string
building), allowlist validation, least-privilege DB accounts. XSS is
injection into HTML/JS: hunt reflected/stored/DOM sinks; fix by
contextual output encoding + a strict Content-Security-Policy, never
by stripping `<script>` strings.

**A02 Misconfiguration.** Debug modes off, verbose errors off,
directory listing off, default credentials gone, security headers
present (CSP, HSTS, X-Content-Type-Options, frame-ancestors),
cloud storage private, unused services/ports closed.

**A10 Exceptional conditions.** Send the inputs nobody tests:
oversized bodies, wrong types, negative/zero/huge numbers, duplicate
parameters, truncated JSON, race the same request twice. The bug is
when the error path skips a check the happy path enforced — fail
closed, and never let a stack trace reach the user.

**A08 Integrity.** Insecure deserialization (never unpickle/unserialize
untrusted data), unsigned updates, CI tokens with write access to
production. See `sec-secrets-supply-chain`.

### 3. Confirm, don't speculate

A finding exists when you can show the effect: data read that should
be forbidden, a state change by the wrong role, a measurable timing
difference. Record request/response evidence, minimal and redacted.

### 4. Report with the fix

Each finding: class + CWE id, affected endpoint, evidence, business
impact, and the precise fix (code pattern, not "sanitize input").
Severity via CVSS v4.0 thinking: exploitability × impact.

## Pitfalls

- Scanner output is a lead list, not findings — every automated hit
  needs manual confirmation; scanners are blind to A01/A06 almost
  by definition.
- Testing only while authenticated as admin hides access-control bugs.
- Reporting "possible SQL injection" without a confirmation probe
  wastes everyone's time — prove it or drop it.

## References

- OWASP Top 10:2025; OWASP Web Security Testing Guide (WSTG)
- OWASP Cheat Sheet Series (per-class prevention); CWE database
