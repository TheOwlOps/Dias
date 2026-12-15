---
name: sec-api-security
description: "Audit REST and GraphQL APIs against the OWASP API Top 10."
version: 1.0.0
author: Dias Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  dias:
    tags: [security, api, owasp, bola, graphql]
    related_skills: [sec-web-vulns, sec-auth-session, sec-pentest-methodology]
---

# API Security (OWASP API Security Top 10, 2023)

APIs fail differently from web pages: the attacker has a documented
machine interface and mostly attacks *authorization*, not syntax.
Test only APIs the user owns or is authorized to test.

## The map

| ID | Risk | One-line test |
|----|------|---------------|
| API1 | Broken Object Level Authorization (BOLA) | Account A's token reads account B's object by ID |
| API2 | Broken Authentication | Tokens forgeable, brute-forceable, never expiring (see `sec-auth-session`) |
| API3 | Broken Object Property Level Authorization | Extra fields in responses; mass assignment on writes |
| API4 | Unrestricted Resource Consumption | No rate limits, pagination caps, or payload limits |
| API5 | Broken Function Level Authorization | User token calls admin functions |
| API6 | Unrestricted Access to Sensitive Business Flows | Automation abuse: scraping, scalping, spam at scale |
| API7 | SSRF | API fetches attacker-chosen URLs |
| API8 | Security Misconfiguration | Verbose errors, missing headers, permissive CORS |
| API9 | Improper Inventory Management | Shadow, zombie, and old-version endpoints still live |
| API10 | Unsafe Consumption of APIs | Your service trusts a third-party API's data blindly |

## Workflow

### 1. Inventory first (API9)

Collect every base URL and version from code, docs, gateways, and
mobile/desktop clients. Old versions (`/v1` kept alive "just in
case") are the softest target in most estates. The output is the
test plan; an endpoint you don't know about is an endpoint you
don't defend.

### 2. Two-account authorization testing (API1/API5/API3)

Set up two ordinary users (A and B) and one admin. For **every**
endpoint and object type:

1. As B, replay A's object IDs — reads, writes, deletes. Any success
   is BOLA, the #1 API risk. Check nested objects too
   (`/users/A/orders/B-order-id`).
2. As a normal user, call every admin function directly (API5).
3. Diff full responses: fields B should never see (roles, internal
   flags, password hashes, other tenants' metadata) are API3 leaks.
4. On writes, send fields the UI never offers (`"role":"admin"`,
   `"balance": 999`) — if they persist, that is mass assignment.

Fixes are server-side, per-request: authorize *this user* against
*this object* on every call; never trust IDs or roles from the
client; return DTOs, not ORM objects.

### 3. Consumption and flow abuse (API4/API6)

Check rate limits per token *and* per IP, pagination ceilings,
request-size caps, expensive-query costs (search/export), and
whether business flows (signup, checkout, OTP send) can be scripted
at scale. The control is quotas + anomaly detection, not CAPTCHA
alone.

### 4. GraphQL specifics

Introspection off in production (or authenticated), query depth and
complexity limits on, batching bounded, authorization enforced per
field/resolver — GraphQL does not magically inherit the REST layer's
checks. Aliasing the same field 100× is an API4 test worth running.

### 5. Consumption side (API10)

When *your* service calls third-party APIs: validate their responses
like any untrusted input (schema, size, encoding), pin TLS, set
timeouts, and never let a partner's payload flow into SQL, HTML, or
a shell unsanitized.

## Output

Findings table: endpoint, risk ID, the two-account evidence,
impact, fix. Close with an inventory delta: endpoints found live
that nobody owned — those get an owner or a shutdown date.

## References

- OWASP API Security Top 10 (2023); OWASP REST & GraphQL Cheat Sheets
- OWASP WSTG — API testing section
