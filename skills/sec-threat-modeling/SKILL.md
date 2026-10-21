---
name: sec-threat-modeling
description: "Model threats with STRIDE for any system or feature."
version: 1.0.0
author: Boom Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  boom:
    tags: [security, threat-modeling, stride, design]
    related_skills: [sec-web-vulns, sec-llm-agent-security, sec-pentest-methodology]
---

# Threat Modeling

Find design-level security flaws before they become code. A flaw found
here is the cheapest one you will ever fix — most of the OWASP Top 10
(A06:2025 Insecure Design) cannot be patched later, only redesigned away.

## When to use

- Designing a new system, feature, integration, or data flow
- Reviewing an architecture that handles money, identity, or user data
- Before a pentest, to aim it at the threats that actually matter
- When the user asks "what could go wrong", "threat model", "STRIDE"

**Not for:** finding bugs in existing code (use `sec-secure-code-review`)
or testing a running system (use `sec-pentest-methodology`).

## Method

### 1. Scope and diagram

Build a lightweight data-flow picture from the code or the description:

- **Assets**: what is worth stealing or breaking (credentials, PII,
  money movement, model/tool access, reputation, availability).
- **Actors**: users, admins, other services, the LLM/agent itself,
  and the attacker personas that matter.
- **Entry points**: every place data crosses in — HTTP routes, file
  uploads, webhooks, message queues, tool calls, prompts.
- **Trust boundaries**: draw them explicitly. Data crossing a boundary
  is untrusted until validated. The classic failures live exactly on
  these lines: browser→API, API→database, user→agent, content→agent.

### 2. STRIDE per element

Walk every element and boundary against the six categories:

| Threat | Property violated | Ask |
|--------|-------------------|-----|
| **S**poofing | Authentication | Can someone pretend to be this actor? |
| **T**ampering | Integrity | Can data be changed in transit, at rest, or in a queue? |
| **R**epudiation | Non-repudiation | Can an actor deny an action? Are logs complete and tamper-evident? |
| **I**nformation disclosure | Confidentiality | What leaks — in responses, errors, logs, timing, metadata? |
| **D**enial of service | Availability | What can be flooded, exhausted, or locked out? |
| **E**levation of privilege | Authorization | Can a low-privilege actor reach a high-privilege action? |

For privacy-sensitive systems, add **LINDDUN** (linkability,
identifiability, non-repudiation as a *privacy* risk, detectability,
disclosure, unawareness, non-compliance).

### 3. Abuse cases

For each candidate threat write the attack as one sentence:
"As a <attacker>, I <action> <asset> by <weakness>, causing <impact>."
If you cannot write the sentence, it is not a threat yet — it is a worry.

Cross-check against reality: map attacker techniques to **MITRE
ATT&CK** (Enterprise tactics from Reconnaissance to Impact) so the
model reflects how intrusions actually unfold, not just theory.

### 4. Rate and decide

Score each threat: impact (1–5) × likelihood (1–5), adjusted for
exposure (internet-facing beats internal) and existing controls.
For each threat choose one: **mitigate** (name the control and its
owner), **transfer**, **accept** (write down why, with an expiry), or
**eliminate** (change the design so the threat cannot exist — best).

### 5. Output

A threat register:

```markdown
| # | Threat (abuse case) | STRIDE | Assets | Score | Decision | Control / owner |
```

Plus: the boundary diagram in text form, the top 5 threats in plain
language for the owner, and the assumptions you made (unstated
assumptions are where threat models go to die).

## Pitfalls

- Modeling the system you *wish* you had, not the one deployed —
  verify entry points against the real routes/config.
- Stopping at the app layer: include CI/CD, cloud IAM, support/admin
  tooling, and third parties in the boundary picture.
- A model that is never revisited. Re-run the relevant slice whenever
  a new integration, data type, or actor appears.

## References

- OWASP Threat Modeling Cheat Sheet; OWASP ASVS (requirements source)
- Microsoft STRIDE; LINDDUN (privacy threat modeling)
- MITRE ATT&CK Enterprise — adversary tactics and techniques
