---
name: sec-crypto-pitfalls
description: "Use cryptography safely and spot dangerous crypto misuse."
version: 1.0.0
author: Dias Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  dias:
    tags: [security, cryptography, encryption, tls, hashing]
    related_skills: [sec-auth-session, sec-secure-code-review, sec-hardening]
---

# Cryptography Pitfalls

The rule that prevents most crypto disasters: **never design or
hand-assemble cryptography** — use vetted libraries and their
high-level APIs, and choose algorithms from current guidance
(OWASP A04:2025 Cryptographic Failures is mostly misuse, not math).

## Choosing the right primitive

| Need | Use | Never |
|------|-----|-------|
| Password storage | Argon2id / bcrypt / PBKDF2 (see `sec-auth-session`) | Encryption, raw hashes, MD5/SHA1 |
| Symmetric encryption | AEAD: XChaCha20-Poly1305 or AES-256-GCM | ECB, CBC without MAC, custom modes |
| Hashing (integrity) | SHA-256/384/512, BLAKE2/3 | MD5, SHA1 for anything security-relevant |
| Key derivation from passwords | Argon2id / scrypt / PBKDF2 | A single fast hash round |
| Key exchange / signatures | X25519; Ed25519; RSA ≥3072 or ECDSA P-256+ where required | DIY DH, textbook RSA, `verify` you wrote yourself |
| Randomness for secrets/tokens | OS CSPRNG only | `rand`, time seeds, GUIDs, "random enough" math |

## The classic breaks (audit checklist)

1. **Nonce/IV reuse** in GCM or CTR — catastrophic (keystream reuse,
   GCM auth key recovery). Nonces must be unique per key: random
   96-bit (GCM) with rotation limits, or XChaCha's 192-bit nonce
   when counting is hard.
2. **Unauthenticated encryption** — ciphertext that decrypts is not
   ciphertext that is *intact*. If it is not AEAD, it is a finding.
3. **Padding oracles** — decrypt-then-report-error on CBC without
   MAC leaks plaintext byte by byte. The fix is AEAD, not quieter
   errors.
4. **Comparing secrets with `==`** — timing side channel. Use the
   library's constant-time compare for MACs, tokens, and codes.
5. **Rolling your own JWT/token verification** (see
   `sec-auth-session`): the verify step is where hand-rolled code
   goes to die — algorithm pinning, key confusion, skipped claims.
6. **Keys in code/config/history** — key management is a system
   (KMS/HSM, envelope encryption, per-environment keys), not a
   string in a repo (see `sec-secrets-supply-chain`).
7. **No rotation or versioning** — ciphertext and keys need key IDs
   and a rotation path *before* the day you urgently need one.
8. **Deprecated TLS** — TLS 1.2 minimum (1.3 preferred), weak
   ciphers and renegotiation off, certificates actually validated
   by clients (the `verify=False` flag in any codebase is a P1),
   HSTS at the edge.

## Data protection review (rapid pass)

- Classify data: what must be encrypted at rest, in transit, in
  backups, in logs? (Answer for logs is usually "never present".)
- In transit: TLS everywhere including service-to-service inside
  the perimeter — internal plaintext is lateral-movement fuel.
- At rest: platform/volume encryption as the floor; field-level
  AEAD for the crown jewels (tokens, PII), with keys outside the
  database.
- Tokenization/redaction beats encrypting data you never needed:
  the safest crypto is the data you do not store.

## Pitfalls

- "We use AES" as a security claim — mode, nonce, key source, and
  authentication are the claim; the algorithm name is the easy part.
- Encrypting passwords "so we can recover them". You should never
  be able to recover them; that is what password resets are for.
- Hash = encryption = encoding confusion in reviews: Base64 is not
  protection, a hash is not reversible, and obfuscation is neither.

## References

- OWASP Cryptographic Storage & TLS Cheat Sheets; OWASP A04:2025
- NIST SP 800-38 series (modes), SP 800-57 (key management)
- RFC 8446 (TLS 1.3); libsodium/age documentation as API exemplars
