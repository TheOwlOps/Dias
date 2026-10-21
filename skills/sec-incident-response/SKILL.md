---
name: sec-incident-response
description: "Handle security incidents: contain, investigate, recover."
version: 1.0.0
author: Boom Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  boom:
    tags: [security, incident-response, forensics, soc, detection]
    related_skills: [sec-hardening, sec-llm-agent-security, sec-threat-modeling]
---

# Incident Response

What to do when the attack is not hypothetical. Follows the NIST
incident-handling lifecycle: Prepare → Detect & Analyze → Contain,
Eradicate, Recover → Lessons Learned. In an incident, speed matters
but sequence matters more: preserve evidence before you clean.

## First 30 minutes (triage)

1. **Declare**: name an incident lead and a scribe. Every action and
   timestamp goes in one running log — memory is not evidence.
2. **Classify**: what kind (account takeover, malware, data
   exposure, defacement, ransomware, agent/tool abuse), what is
   affected, is it still active?
3. **Preserve volatile evidence first**: memory and live network
   state before disk, disk before logs rotate, logs before the
   cloud retention window eats them. Hash images/copies you take;
   note who handled what (chain of custody).
4. **Scope before acting**: which hosts, accounts, API keys, data
   stores could the attacker have reached? Check identity provider
   and cloud audit logs for the blast radius, not just the first
   alert.

## Containment (short-term, then long-term)

- Isolate affected hosts from the network (do not power off — you
  lose memory evidence; do not log in repeatedly — you churn logs).
- Disable/reset compromised accounts and **rotate every secret the
  attacker could have touched** (keys, tokens, session stores) —
  containment without credential rotation is theater.
- Block attacker infrastructure at the edge; preserve the blocked
  indicators for the report.
- Trade-off rule: containment that destroys evidence is a decision
  for the incident lead, made explicitly, written down.
- AI/agent incidents: use the kill switch, revoke the agent's
  credentials, snapshot its memory/state *before* wiping (memory
  poisoning evidence lives there — `sec-llm-agent-security` ASI06).

## Eradication & recovery

- Find the entry vector (map it to MITRE ATT&CK techniques) and
  close it on *every* system, not just the one that alerted.
- Rebuild compromised hosts from known-good images where feasible;
  patching a box the attacker owned leaves their persistence.
- Restore data from backups taken *before* the compromise window;
  verify backup integrity before you need it next time.
- Monitor the restored systems at heightened sensitivity for the
  attacker's return — they usually check whether their access
  survived.

## Communication

- One channel, factual, timestamped updates: what is known, what is
  not known yet, what is being done. Never speculate about
  attribution in writing.
- Legal/regulatory clocks may already be running (breach
  notification windows, e.g. 72 hours under GDPR-class regimes):
  involve legal early; they decide disclosure, you provide facts.
- If user data is involved, the honest, specific notice ("what,
  when, what we did") is both the ethical and the cheapest option.

## Lessons learned (within two weeks)

Blameless postmortem: timeline, root cause, what detected it (and
what should have detected it sooner), the control that would have
prevented or contained it, each with an owner and a date. Feed
results back into `sec-threat-modeling` and the detection backlog
(ATT&CK coverage gaps). An incident that produces no control change
will be repeated at a worse time.

## Pitfalls

- Wiping and rebuilding before scoping — you fixed one box and
  blinded the investigation.
- Rotating only the password you saw used. Attackers collect
  options; rotate the set.
- Declaring "all clear" on absence of alerts when logging itself
  was in the blast radius (A09 failures hide A01–A08 successes).

## References

- NIST SP 800-61 (incident handling); MITRE ATT&CK (scoping language)
- OWASP Incident Response / Logging Cheat Sheets
