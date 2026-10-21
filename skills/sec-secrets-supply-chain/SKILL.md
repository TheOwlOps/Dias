---
name: sec-secrets-supply-chain
description: "Keep secrets out of code and dependencies trustworthy."
version: 1.0.0
author: Boom Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  boom:
    tags: [security, secrets, supply-chain, dependencies, sbom, slsa]
    related_skills: [sec-llm-agent-security, sec-hardening, security-audit]
---

# Secrets & Supply-Chain Security

Two of the OWASP Top 10:2025's top three (A03 Software Supply Chain
Failures, A08 Integrity Failures) are about trusting other people's
code and your own pipeline. This skill covers both halves: secrets
hygiene and dependency/build integrity.

## Secrets

### Rules

1. **No secret in code, config committed to git, CI logs, tickets,
   or chat.** If it ever landed in git history, it is compromised —
   rotate it; deleting the line does not un-leak it.
2. Inject at runtime: environment variables for simple setups,
   a secrets manager (cloud KMS-backed, Vault, platform secret
   stores) for anything serious. Files that must hold secrets:
   `0600`, owned by the service user, outside the repo tree.
3. One secret per service per environment. A leaked dev key must
   not open production; a shared key makes revocation impossible.
4. Short-lived beats long-lived: prefer OIDC-issued cloud
   credentials and expiring tokens over static API keys.

### Detection and response

- Scan working tree *and history* with pattern + entropy scanners
  (gitleaks/trufflehog class): cloud keys, private keys, tokens,
  connection strings, high-entropy assignments. Wire the scan into
  pre-commit and CI; fail the build on high-confidence hits.
- On a hit: rotate first, investigate second (who/what used it,
  from where — provider audit logs), then clean history if needed.
- Log hygiene: redact tokens/authorization headers by default;
  a secret in a log aggregator is a secret in a second system.

## Supply chain

### Dependencies

- **Lockfiles committed and enforced** (`--frozen`/`--locked` in CI);
  a floating version is an unreviewed code change.
- **Pin and verify**: hashes where the ecosystem supports them;
  signatures/provenance (Sigstore) where available; private
  registry proxying to defeat dependency confusion (internal names
  must never resolve to public registries).
- **Vet before adopting**: maintainer health, release cadence,
  install scripts (the riskiest hook), transitive weight.
  Typosquatting lives on edit distance 1 from popular names.
- **Update deliberately**: automated PRs (Dependabot/Renovate
  class), batched and tested; security fixes fast-tracked. Track
  known-vuln scanning (OSV/GitHub advisories) in CI.
- **SBOM**: generate per release (CycloneDX/SPDX). When the next
  Log4Shell-class event lands, the SBOM is the difference between
  an hour and a month.

### Build and release integrity (SLSA thinking)

- CI builds from a clean, ephemeral environment; build steps cannot
  rewrite their own inputs; provenance attestations signed by the
  builder, not by a person with a laptop.
- Protect the pipeline like production: least-privilege CI tokens
  (a test job does not need release credentials), required reviews
  on workflow-file changes, pinned third-party actions by SHA.
- Sign release artifacts; clients verify before running. An
  unsigned auto-updater is a remote code execution feature
  (see A08) — Boom's update channel included.

### AI/agent supply chain (cross-reference)

Models, MCP servers, plugins, and skills are dependencies too:
pin versions, scan before install, stage → approve → activate,
keep an inventory. Full treatment in `sec-llm-agent-security`.

## Output

A hygiene report: secrets findings (location, type, rotation
status), dependency posture (lockfile, pinning, vuln scan date,
SBOM yes/no), pipeline posture (token scopes, provenance, signing),
each with the concrete next fix ordered by blast radius.

## References

- OWASP Top 10:2025 A03/A08; OWASP Secrets Management Cheat Sheet
- SLSA framework; Sigstore; NIST SP 800-218 (SSDF)
