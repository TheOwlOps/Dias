---
name: sec-auth-session
description: "Design and audit authentication, sessions, JWT and OAuth."
version: 1.0.0
author: Boom Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  boom:
    tags: [security, authentication, session, jwt, oauth, passwords]
    related_skills: [sec-api-security, sec-crypto-pitfalls, sec-web-vulns]
---

# Authentication & Session Security

Identity is the perimeter most attackers actually cross (OWASP
A07:2025 Authentication Failures). Design and audit auth as a
system: enrollment, proof, session, recovery — the weakest of the
four is the real strength.

## Password storage (non-negotiable)

- Hash with a password KDF, parameters per the OWASP Cheat Sheet:
  **Argon2id** (m=19 MiB, t=2, p=1) first choice; bcrypt (cost ≥10)
  acceptable; PBKDF2-HMAC-SHA256 (≥600,000 iterations) for
  compliance-constrained stacks. Add a per-user salt (the KDF does)
  and an optional server-side pepper in an HSM/KMS.
- Never: plaintext, reversible encryption, MD5/SHA1/SHA256 raw,
  home-grown schemes. Cap password length generously (≥64) and
  allow paste — password managers are your allies.
- Check new passwords against breached-password lists; skip forced
  rotation and composition rules (length beats complexity theater).

## Authentication flows

- Rate-limit and alert on login, signup, and recovery endpoints
  (credential stuffing and enumeration are the everyday attacks).
  Same generic error for "no such user" and "wrong password";
  constant-ish response timing.
- MFA: prefer passkeys/WebAuthn or TOTP over SMS. Recovery codes
  single-use and hashed. Step-up auth for sensitive actions
  (email change, payout details, disabling MFA).
- Account recovery is an auth flow, not a support favor: tokens
  single-use, short-lived, bound to the account; changing password
  or email notifies the old address and kills other sessions.

## Sessions

- Session IDs: ≥128 bits from a CSPRNG, meaningless (no data inside).
- **Rotate on login and on any privilege change** (fixation).
- Cookies: `HttpOnly`, `Secure`, `SameSite=Lax` (or `Strict`;
  `None` only with a real cross-site need + CSRF tokens).
- Idle *and* absolute timeouts; server-side invalidation on logout —
  "the cookie expired eventually" is not logout.

## JWT — where implementations bleed

- Pin the algorithm server-side; reject `none`; never let the token
  choose the verification key type (RS256→HS256 confusion using the
  public key as an HMAC secret is the classic break).
- Validate `iss`, `aud`, `exp`/`nbf` on every request; treat `kid`
  as untrusted input (path traversal / SQLi via `kid` happened).
- Tokens are signed, not encrypted: anything in the payload is
  public. No secrets, no PII beyond need.
- Prefer short-lived access tokens + rotating refresh tokens with
  reuse detection (a replayed old refresh token = theft signal =
  kill the family).

## OAuth 2.0 / OIDC pitfalls

- Authorization Code + **PKCE** for every client type; no implicit
  flow; exact-match redirect URIs (no wildcards/prefixes).
- `state` (CSRF) and `nonce` (replay) validated; tokens audience-
  bound; scopes minimal per client.
- Never accept tokens issued for a different client ("confused
  deputy" via token substitution) — verify `aud`/`azp`.

## Audit checklist (rapid pass)

1. Password KDF + parameters as above? 2. Login/recovery rate
limits + generic errors? 3. MFA available, passkey preferred?
4. Session rotation on login/privilege change? 5. Cookie flags?
6. JWT alg pinned, claims validated, no secrets in payload?
7. OAuth PKCE, exact redirect URIs, state/nonce checked?
8. Logout and password change invalidate sessions server-side?

## References

- OWASP Authentication, Session Management, and JWT Cheat Sheets
- OWASP ASVS V2/V3/V6; NIST SP 800-63B (digital identity)
- RFC 9700 (OAuth 2.0 Security Best Current Practice)
