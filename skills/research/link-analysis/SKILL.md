---
name: link-analysis
description: "Use when the user shares a link to evaluate."
version: 1.0.0
author: Dias Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  dias:
    tags: [Research, Links, Evaluation, GitHub, Web]
    category: research
    related_skills: [grounded-citations, blocked-page-recovery]
---

# Link Analysis

When the user drops a link and asks "what is this / is it any good / is
it worth using", do not summarise the landing page. Inspect the thing
itself, separate what its author claims from what the evidence shows,
and finish with a ranked verdict fitted to this user. This skill judges
links; it does not install, buy, or adopt anything — that stays the
user's call.

## When to Use

- "Look at this", "what do you think of this repo", "is this worth
  using" — with a GitHub repo, a file in a repo, a video, or an
  ordinary web page.
- A link shared with no question at all — the implied question is
  "evaluate this".

Skip it for a link the user only wants fetched, summarised, or acted
on (download this, summarise this article) — do that task directly.

## Prerequisites

None beyond the standard toolset. Start from `link_inspect`; deepen
with `web_fetch`, `web_scrape`, `github_repos`, `github_search`,
`youtube_video`, and `youtube_transcript` as the link type demands.

## Procedure

① **Classify from evidence, not from the URL.** Call `link_inspect` on
the link first and work from the evidence pack it returns (kind,
metadata, license, tree, main content). Never guess the kind or the
contents from the URL string alone. Completion: you can state the kind
— repo, file in a repo, video, or plain page — from the pack, not from
the address.

② **Read past the README.** A README is the author's advertisement.
For a repo, walk the tree `link_inspect` returned, then open the core
files — entry point, main module, config — with `web_fetch` or the
`github_*` tools and check the claims against the code. For a video,
get the transcript with `youtube_transcript` before judging content.
For a page, read the body with `web_fetch` or `web_scrape`, not the
search snippet. Completion: at least one claim checked against a
primary file or the full content, not the summary page alone.

③ **Check the license before recommending reuse.** Read the license
from the evidence pack or the repo root:

- MIT / Apache-2.0 / BSD / ISC: structure and code may be learned from
  and reused, with attribution.
- AGPL / GPL / no license file: ideas only — do not copy code, and say
  so. No license means all rights reserved, not "free to use".

Completion: the verdict names the license and what it permits.

④ **Label three layers, never blend them.** In the write-up keep
apart:

- **Verified** — seen in a file, the tree, or fetched content.
- **Author's claims** — README, site, or marketing copy; attribute
  them to the author.
- **Inference** — your own reading; mark it as such.

Follow `grounded-citations` when the answer needs a source list.

⑤ **Fit it to this user.** Judge against what the user is actually
building and their stack: a strong project in another language or
model may be worth ideas only, and a small tool that drops into their
stack may outrank a famous one that does not. Completion: the verdict
says what it means for them, not just that it is "good".

⑥ **End with a ranked verdict.** Three parts, in this order:

- **Worth it** — what to learn or use, ranked, each item with why and
  the concrete file or section that proves it.
- **Not worth it** — what to skip, each with why.
- **Biggest warning** — the one risk that changes the decision, if
  any: the core is not in the repo (a closed binary or hosted service
  behind it), a required external service or license, abandonment, or
  a security flag.

Completion: every ranked item carries evidence; no item rests on the
README alone.

⑦ **State the limits honestly.** If the repo is private, the page is
walled, or a file would not load, say exactly how far verification got
("tree and README read; core source not accessible") and grade the
verdict accordingly. If a fetch is blocked, work the
`blocked-page-recovery` ladder before giving up. Never present an
unread source as checked.

## Pitfalls

- **Reviewing the README.** The most common failure: the verdict
  repeats the author's feature list. If you opened nothing else, you
  have a summary, not an analysis.
- **License afterthought.** Recommending "reuse this" before the
  license check can recommend code the user may not legally copy.
- **Unlabelled inference.** A guess written in the same tone as a
  verified fact misleads the decision. Label it or drop it.
- **Generic praise.** "Popular, well maintained" without a file,
  date, or number is not evidence — cite the thing you saw.
- **Ignoring the hidden core.** A polished open repo whose engine is
  a closed image or hosted service is a different offer than it
  looks; that belongs in the biggest-warning slot, not a footnote.

## Verification

Before sending, check: the kind came from `link_inspect`; at least one
core file or the full content was read past the README or summary;
the license is named with its consequence; verified, claimed, and
inferred are labelled apart; the verdict is ranked, evidence-backed,
fitted to the user, and states how far verification actually reached.
