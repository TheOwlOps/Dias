---
name: sec-hardening
description: "Harden Linux, containers and cloud services by checklist."
version: 1.0.0
author: Boom Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  boom:
    tags: [security, hardening, cis, linux, containers, cloud]
    related_skills: [sec-secrets-supply-chain, sec-recon-attack-surface, sec-incident-response]
---

# Hardening Baselines

Reduce the attack surface of hosts, containers, and cloud services
with CIS-Benchmark-style checklists. Work through a section, mark
each item pass/fail/not-applicable with evidence, fix, and re-check.
Hardening you cannot re-verify is hardening you do not have.

## Linux host

- **Patch**: automatic security updates on; kernel and exposed
  services current; a way to know when they are not.
- **Accounts**: named admin users + `sudo`, no shared root; root SSH
  login disabled; password SSH auth off, keys only (ideally
  certificates); idle sessions time out; dormant accounts removed.
- **Network**: host firewall default-deny inbound; only the ports
  the service exists to serve; management planes (SSH, dashboards)
  bound to VPN/bastion, never the open internet.
- **Services**: inventory listeners (`ss -tulpn`) — anything you
  cannot name gets disabled; debug/legacy protocols off.
- **Logging**: auth and system logs shipped off-box in near-real
  time (logs that die with the host help no one — OWASP A09);
  time sync on, because timelines are evidence.
- **Filesystem**: secrets files `0600`; no world-writable paths in
  `PATH` or service directories; separate mounts/`noexec` for
  upload and temp dirs where practical.

## Containers & orchestration

- Run as **non-root**, read-only root filesystem, drop all Linux
  capabilities then add back the one or two truly needed;
  `no-new-privileges` on. Never `--privileged` in production.
- Images: minimal/distroless bases, pinned by digest, scanned in CI,
  rebuilt on base-image fixes — a container does not patch itself.
- Secrets via the orchestrator's secret store or injected env,
  never baked into layers (layers are forever and shared).
- Kubernetes: per-namespace network policies default-deny, Pod
  Security Standards (restricted) enforced, API server not public,
  etcd encrypted, service-account tokens not auto-mounted where
  unused.

## Cloud account / project

- IAM: least privilege per role, no long-lived access keys on
  humans, MFA everywhere, break-glass account monitored. Kill the
  wildcard `*` policies first.
- Storage: buckets/containers private by default; public exposure
  is an explicit, reviewed exception with an expiry.
- Metadata service: IMDSv2 (or equivalent) required — the classic
  SSRF→credential-theft chain (see `sec-web-vulns` A01) ends here.
- Network: security groups default-deny; databases and caches in
  private subnets with no public IPs, reachable only from the app
  tier.
- Logging: cloud audit trail (CloudTrail/Activity Log/equivalent)
  on in every region, alerting on root usage, policy changes, and
  new public exposures.

## Application edge (quick wins)

- TLS everywhere with modern config (see `sec-crypto-pitfalls`),
  HSTS on; security headers set (CSP, X-Content-Type-Options,
  frame-ancestors, Referrer-Policy); server banners quiet; admin
  panels behind SSO + allowlist, not obscurity.

## Output format

```markdown
| # | Control | Status | Evidence | Fix / owner |
```

Close with the exposure summary: what is reachable from the
internet now vs. before, in one paragraph an owner can act on.

## Pitfalls

- Hardening the demo box instead of the fleet — sample production.
- Checklist theater: a "pass" copied from documentation instead of
  verified on the host. Run the command; paste the output.
- Breaking the service and calling the outage "security". Stage
  changes; most controls above are safe to apply incrementally.

## References

- CIS Benchmarks (OS, Docker, Kubernetes, cloud providers)
- OWASP Top 10:2025 A02 (Misconfiguration) & A09 (Logging)
- cloud providers' security foundations blueprints
