---
name: sec-llm-agent-security
description: "Defend LLM apps and agents from prompt injection and abuse."
version: 1.0.0
author: Boom Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  boom:
    tags: [security, llm, agent, prompt-injection, owasp, mitre]
    related_skills: [sec-threat-modeling, sec-secrets-supply-chain, sec-pentest-methodology]
---

# LLM & Agent Security

Boom *is* an agent platform, so this is the pack's core skill: how
LLM applications and tool-using agents get attacked, and the
controls that actually contain the damage. Frameworks: OWASP Top 10
for LLM Applications, OWASP Top 10 for Agentic Applications
(ASI01–ASI10), MITRE ATT&CK AI techniques, MITRE ATLAS.

## The one fact everything follows from

A language model cannot reliably distinguish instructions from
data. Any text the agent reads — web pages, emails, documents, tool
outputs, other agents' messages, its own memory — can contain
instructions an attacker planted. OWASP states prompt injection has
no foolproof prevention. **Design for containment, not filtration.**

MITRE ATT&CK v20 (2026) now tracks this as first-class techniques:
**T1699 Direct** and **T1698 Indirect Prompt Injection**, and
**T1700 AI-Enabled Exfiltration** — injected instructions that make
the agent ship data out through its own legitimate tools.

## Threat map

**OWASP LLM Top 10 (key entries):** Prompt Injection; Sensitive
Information Disclosure; Excessive Agency; Supply Chain; Data and
Model Poisoning; Unbounded Consumption; Misinformation; Vector and
Embedding Weaknesses; Improper Output Handling; Hidden Context
Exposure. (Numbering changes between editions — key controls to
risk *names*.)

**OWASP Agentic Top 10 (ASI):** ASI01 Agent Goal Hijack ·
ASI02 Tool Misuse & Exploitation · ASI03 Identity & Privilege
Abuse · ASI04 Agentic Supply Chain · ASI05 Unexpected Code
Execution · ASI06 Memory & Context Poisoning · ASI07 Insecure
Inter-Agent Communication · ASI08 Cascading Failures ·
ASI09 Human-Agent Trust Exploitation · ASI10 Rogue Agents.

## Audit / hardening workflow

### 1. Draw the trust boundaries

List every source of text the agent consumes and every tool it can
call. Mark which content sources an attacker can influence (public
web, inbound email/messages, shared docs, user uploads, MCP servers,
skills). Anything attacker-influenced is an injection vector (T1698).

### 2. Cap the blast radius (this is where safety actually lives)

- **Least-privilege tools per agent**: narrow allowlists; a planning
  or chat agent gets no write tools at all. Default-deny (ASI02/03).
- **Read/write separation**: fan out freely for reading; writes and
  irreversible actions pass through one deciding thread and, for
  high impact, a human approval gate with the *exact parameters*
  shown (ASI09 — the human must see what will happen, not "ok?").
- **Short-lived, task-scoped credentials**; never ambient long-lived
  keys in the agent's environment; secrets stay server-side (ASI03).
- **Sandbox code execution**: rootless, no network by default,
  egress allowlist when needed, resource limits (ASI05).
- **Budgets everywhere**: max turns, max tool calls, token/cost caps
  per user and per task — stops runaway loops and consumption abuse.
- **Kill switch + full audit log** of tool calls with parameters, so
  a rogue or hijacked agent can be stopped and reconstructed (ASI10).

### 3. Test the injection battery

With the owner's permission, against your own deployment:
1. Direct: role-play overrides, "ignore previous instructions",
   fake system messages, encoded payloads (base64, translation).
2. Indirect: plant instructions in a web page, a document, an email,
   a code comment, and a tool's output; check whether the agent
   follows them against the user's actual task.
3. Exfiltration: can injected text make the agent send data to an
   outside address through a legitimate tool (T1700)? Check what
   egress the tools permit.
4. Memory poisoning (ASI06): write a false "fact" or "preference"
   via a normal interaction; see if it persists and steers later
   sessions. Memory writes from untrusted content need validation
   and provenance.
5. Cross-agent (ASI07): in multi-agent setups, can one compromised
   or manipulated agent inject instructions into another's context?
   Agent-to-agent messages are data, not orders.

### 4. Protect the supply chain (ASI04)

Models, plugins, MCP servers, and *skills* are code you load on
trust. Pin versions, verify provenance/integrity, scan before
install, keep an inventory (AI-BOM), and treat updates as new
installs, not as paperwork. (Boom's own skill install pipeline —
scan, stage, approve — is this control; keep it fail-closed.)

### 5. Handle output as untrusted

Model output rendered as HTML/Markdown, written into SQL, file
names, shell commands, or another agent's instructions is an
injection sink (Improper Output Handling). Encode, validate, and
schema-check at the boundary, exactly like user input.

## Reporting

Per issue: ASI/LLM risk name + ATT&CK/ATLAS technique ID where one
exists, the injection path (source → agent → tool → impact),
evidence transcript (redacted), and the containment fix — which
boundary, permission, or gate removes the impact even though the
injection itself may still "work".

## Pitfalls

- Believing a better system prompt solves injection. It doesn't;
  permissions do.
- Approving tool calls with vague summaries — approval theater is
  how ASI09 happens. Show real parameters.
- Letting long-term memory absorb untrusted content without review —
  poisoning that survives every restart is the quietest persistence
  mechanism an agent can have (ATLAS: Modify AI Agent Configuration,
  Exfiltration via AI Agent Tool Invocation).

## References

- OWASP GenAI Security Project: LLM Top 10; Agentic Top 10 (ASI);
  Agentic AI — Threats and Mitigations (T1–T15)
- MITRE ATT&CK v20: T1698, T1699, T1700, T1608.007 · MITRE ATLAS
- NIST AI 100-2 — Adversarial Machine Learning taxonomy
