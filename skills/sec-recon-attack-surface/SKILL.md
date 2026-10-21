---
name: sec-recon-attack-surface
description: "Map your own attack surface before attackers do it first."
version: 1.0.0
author: Boom Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  boom:
    tags: [security, reconnaissance, attack-surface, osint]
    related_skills: [sec-pentest-methodology, sec-hardening, sec-threat-modeling]
---

# Reconnaissance & Attack-Surface Mapping

Attackers start with reconnaissance (MITRE ATT&CK TA0043). This
skill runs the same discipline *defensively*: build the inventory
of what you expose, from the outside in, so the surface you defend
is the surface you actually have. Only map assets the user owns or
is authorized to assess (engagement rules: `sec-pentest-methodology`).

## Workflow

### 1. Asset inventory (inside-out)

From records, not memory: domains and subdomains (DNS zones,
registrar), cloud accounts/projects and their public resources,
IPs and ranges, SaaS tenants, code repos, mobile/desktop apps and
the endpoints baked into them, third parties with access. Every
asset gets an owner; ownerless assets are findings on sight.

### 2. Outside-in discovery

- **DNS**: enumerate subdomains from zone data, certificate
  transparency logs (crt.sh), and passive DNS. Wildcards and
  forgotten `dev`/`staging`/`old` hosts are the classic soft spots.
- **Service exposure**: scan your own ranges/hosts for listening
  services; fingerprint versions; flag management interfaces
  (SSH/RDP/databases/dashboards/Kubernetes) reachable from the
  internet — each one cross-checks against `sec-hardening`.
- **Web footprint**: enumerate virtual hosts, old app versions,
  exposed `.git`/backup/config files, directory listings, staging
  clones with real data and weaker auth.
- **Cloud storage & SaaS**: public buckets/blobs, shared drives,
  exposed datasets; public code search for your domains, keys, and
  internal hostnames (pair with `sec-secrets-supply-chain`).
- **People/process surface** (note, don't exploit without scope):
  job posts naming internal stacks, support portals, password-reset
  flows — inputs to `sec-threat-modeling`, not targets by default.

### 3. Score the surface

For each exposed item record: asset, owner, exposure (internet /
partner / internal), what it runs (version), auth in front of it,
data sensitivity behind it, last verified date. Priority =
internet-facing × sensitive × outdated/unowned. The forgotten
staging box with production data outranks the patched homepage.

### 4. Make it continuous

Attack surface is a process, not a project: scheduled external
scans diffed against the register (new subdomain, new port, new
cert = ticket), plus alerts on certificate-transparency entries
for your domains — attackers watch the same feeds, and a CT log
entry announces your new service to them the day it launches.

## Output

An attack-surface register (table above) + a top-exposures list
with owners and fix dates. State coverage honestly: which ranges,
brands, subsidiaries, and shadow-IT corners were *not* mapped.

## Pitfalls

- Mapping only the main domain. Breaches start at subsidiaries,
  microsites, and the test tenant nobody remembered.
- Scanning once and framing the PDF. The register decays in weeks.
- Treating recon data as harmless to share: the register itself is
  a targeting map — store and share it like a pentest report.

## References

- MITRE ATT&CK — Reconnaissance tactic (TA0043) techniques
- OWASP Attack Surface Analysis Cheat Sheet; CISA KEV (prioritize
  what is actually exploited)
