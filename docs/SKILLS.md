# 🎓 Skills Catalog — Dias

Dias's agent skills live in `skills/` — each skill is a directory containing a `SKILL.md` (frontmatter `name` + `description`, then detailed instructions). A bot discovers skills with the `list_skills` tool, reads one with `view_skill`, and installs more with `install_skill` / `install_skill_pack`.

<img alt="Area: reference" src="https://img.shields.io/badge/area-reference-0969da" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

> [!NOTE]
> **Source of truth:** the `skills/` tree itself. **Total: 62 skills** — one `SKILL.md` file = one skill — counted from `skills/**/SKILL.md` in this tree. Descriptions below are taken from each `SKILL.md`'s frontmatter `description:` field.

---

## Groups at a glance

| Group (top-level folder) | Skills |
|---|---:|
| `productivity/` | 16 |
| `software-development/` | 12 |
| Security packs (`sec-*`, 12 single-skill folders) | 12 |
| `research/` | 5 |
| `media/` | 3 |
| `email/` | 2 |
| Motion and video (`motion-design`, `motion-template-*` ×3, `video-creator`) | 5 |
| Standalone singles (`code-review`, `git-workflow`, `local-search`, `security-audit`, `test-writer`, `web-ordering`, `web/blocked-page-recovery`) | 7 |
| **Total** | **62** |

---

## 1. Software development (12, in `software-development/`)

| Skill | Description |
|---|---|
| `software-development/dias-agent-skill-authoring` | Author in-repo SKILL.md files: frontmatter and structure. |
| `software-development/codebase-inspection` | Inspect codebases w/ pygount: LOC, languages, ratios. |
| `software-development/dogfood` | Exploratory QA of web apps: find bugs, evidence, reports. |
| `software-development/github` | GitHub via gh CLI: PRs, issues, reviews, repos, auth. |
| `software-development/inspecting-dias-desktop-dom` | Read the live Dias desktop DOM/CSS over CDP. |
| `software-development/node-inspect-debugger` | Debug Node.js via --inspect + Chrome DevTools Protocol CLI. |
| `software-development/python-debugpy` | Debug Python: pdb REPL + debugpy remote (DAP). |
| `software-development/requesting-code-review` | Pre-commit review: security scan, quality gates, auto-fix. |
| `software-development/simplify-code` | Parallel 4-agent cleanup of recent code changes. |
| `software-development/spike` | Throwaway experiments to validate an idea before build. |
| `software-development/systematic-debugging` | 4-phase root cause debugging: understand bugs before fixing. |
| `software-development/test-driven-development` | TDD: enforce RED-GREEN-REFACTOR, tests before code. |

Standalone companions at the top level:

| Skill | Description |
|---|---|
| `code-review` | Statically review Python code: complexity, dead code, bare except, print, TODO. Wraps Dias's codereview.py. |
| `test-writer` | Generate pytest tests from AST: analyze functions, infer sample values, generate happy path + edge cases (None, empty, boundary). |
| `git-workflow` | Git workflow helper: smart_commit() auto-generates commit messages from diffs, branch_status() shows branch state, pr_checklist() checks before creating a PR. |

---

## 2. Productivity (16)

| Skill | Description |
|---|---|
| `productivity/airtable` | Airtable REST API via curl. Records CRUD, filters, upserts. |
| `productivity/box` | Box manages cloud files, sharing, search, and metadata. |
| `productivity/document-to-action-items` | Extract cited obligations, deadlines, tasks from documents. |
| `productivity/docx` | Create, read, edit, template, and review Word .docx files. |
| `productivity/google-workspace` | Gmail, Calendar, Drive, Docs, Sheets via gws CLI or Python. |
| `productivity/maps` | Geocode, POIs, routes, timezones via OpenStreetMap/OSRM. |
| `productivity/meeting-action-items` | Turn meeting notes into cited decisions, owners, tickets. |
| `productivity/meeting-join-notes` | Join web meetings muted and take caption-based notes. |
| `productivity/notion` | Notion API + ntn CLI: pages, databases, markdown, Workers. |
| `productivity/pdf` | PDF files: create, read, merge, fill, OCR, edit text. |
| `productivity/powerpoint` | Create, read, edit .pptx decks with python-pptx. |
| `productivity/product-price-monitor` | Watch product, flight, or listing prices; alert on target. |
| `productivity/scheduled-reorder` | Reorder a standing list on a schedule, pausing to approve. |
| `productivity/teams-meeting-pipeline` | Teams meeting summaries, job replay, Graph subscriptions. |
| `productivity/weekly-review-planning` | Weekly reset: commitments, stalled work, next-week plan. |
| `productivity/xlsx` | Create, read, edit Excel .xlsx workbooks and CSVs. |

---

## 3. Security (13)

Twelve focused `sec-*` packs plus the general audit skill:

| Skill | Description |
|---|---|
| `sec-api-security` | Audit REST and GraphQL APIs against the OWASP API Top 10. |
| `sec-auth-session` | Design and audit authentication, sessions, JWT and OAuth. |
| `sec-crypto-pitfalls` | Use cryptography safely and spot dangerous crypto misuse. |
| `sec-hardening` | Harden Linux, containers and cloud services by checklist. |
| `sec-incident-response` | Handle security incidents: contain, investigate, recover. |
| `sec-llm-agent-security` | Defend LLM apps and agents from prompt injection and abuse. |
| `sec-pentest-methodology` | Run authorized penetration tests end to end, safely. |
| `sec-recon-attack-surface` | Map your own attack surface before attackers do it first. |
| `sec-secrets-supply-chain` | Keep secrets out of code and dependencies trustworthy. |
| `sec-secure-code-review` | Review code for exploitable flaws, not just style issues. |
| `sec-threat-modeling` | Model threats with STRIDE for any system or feature. |
| `sec-web-vulns` | Hunt and fix the OWASP Top 10 web vulnerability classes. |
| `security-audit` | Security audit of Python code: hardcoded secrets, dangerous functions (eval/exec/os.system), SQL injection, missing input validation. |

---

## 4. Research (5)

| Skill | Description |
|---|---|
| `research/arxiv` | Search arXiv papers by keyword, author, category, or ID. |
| `research/competitor-news-monitor` | Watch named companies for material news; cited digests. |
| `research/grounded-citations` | Ground answers and documents in cited, verifiable sources. |
| `research/llm-wiki` | Karpathy's LLM Wiki: build/query interlinked markdown KB. |
| `research/link-analysis` | Use when the user shares a link to evaluate. |

---

## 5. Email (2)

| Skill | Description |
|---|---|
| `email/email-inbox-triage` | Triage an inbox: prioritize threads, draft replies safely. |
| `email/himalaya` | Himalaya CLI: IMAP/SMTP email from terminal. |

---

## 6. Media, motion, and video (8)

| Skill | Description |
|---|---|
| `media/gif-search` | Search/download GIFs from Tenor via curl + jq. |
| `media/songsee` | Audio spectrograms/features (mel, chroma, MFCC) via CLI. |
| `media/youtube-content` | YouTube transcripts to summaries, threads, blogs. |
| `motion-design` | Design motion: easing, timing, kinetic type, pacing. |
| `motion-template-card` | Animated stat and quote card template for videos. |
| `motion-template-kinetic` | Kinetic-type intro template for HyperFrames videos. |
| `motion-template-showcase` | Product showcase template for HyperFrames videos. |
| `video-creator` | Create MP4 videos locally with ffmpeg and HyperFrames. |

---

## 7. Web and local (3)

| Skill | Description |
|---|---|
| `web/blocked-page-recovery` | Use when a fetch fails: 403/429, paywall, WAF, bot wall. |
| `web-ordering` | Order food and goods on websites; stop before payment. |
| `local-search` | Find nearest places (quán gần nhất, nearby, nearest). |

---

## How skills are used

| Tool | What it does |
|---|---|
| `list_skills` | List available skills with names and descriptions |
| `view_skill` | Read a skill's full documentation (optionally a specific file inside it) |
| `search_skills` | Search the skill registry by keyword |
| `install_skill` | Install one skill from a skills.sh link, a GitHub repo, or a Gist — staged for review first |
| `install_skill_pack` | Install a pack of skills in one go, staged for review |
| `approve_skill` / `approve_all_staged_skills` / `reject_skill` | Review gate for staged installs |
| `publish_skill` / `rate_skill` | Publish a skill to the registry / rate a registry skill |
| `learn_from_conversation` | Extract durable learnings from a conversation and store them |
| `skill_teach_from_session` | Teach a skill by demonstration from an existing session |

These tools live in `braining/dias-core/src/tools/skills.rs` (plus `teach.rs`); per-bot custom skills installed from an arbitrary source are stored and reviewed through `braining/dias-core/src/tools/bot_skills.rs` and the `/api/bots/{id}/custom-skills` routes, and a per-bot custom skill starts disabled until the owner enables it for that bot.

> [!TIP]
> `GET /api/skills` on a running core returns the live merged list (shipped `skills/` plus `$DIAS_HOME/skills`, user installs winning on name conflicts) — see [API.md](API.md).

---

## Archived skills

An earlier `skills-archived/` folder no longer exists in the tree — nothing in the current core loads it. A retired skill can still be recovered from git history and moved back under `skills/` if it is needed again.

---

<p align="center"><sub>📚 <a href="README.md">Documentation index</a> · <a href="../README.md">Dias README</a></sub></p>
