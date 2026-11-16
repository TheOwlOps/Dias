# 🔎 Deep Research in Boom — The Multi-Hop Research Pattern

How a Boom bot answers a research question: a multi-hop loop of searching, reading sources in full, and following up on the gaps — with citations to the sources it actually opened. For the single-call version of this pattern, see the `deep_research` tool below.

<img alt="Area: guides" src="https://img.shields.io/badge/area-guides-2ea44f" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

---

## The loop

A Boom bot does not stop at one search. For a research question it runs a **multi-hop loop**: search, read the sources in full, note what is still missing, search again with sharper questions, and only then write the answer — with citations to the sources it actually opened.

```mermaid
flowchart TD
    Q["Question"] --> S["Search"]
    S -->|"results"| R["Read"]
    R -->|"page text"| E["Extract<br/>entities, numbers, claims"]
    E -->|"follow-up questions"| S
    E --> X["Cross-reference and<br/>synthesize, with citations"]
```

1. **Search** — `web_search` finds candidate sources (keyless; no API key needed).
2. **Read** — `web_scrape` / `web_fetch` pull the full text of the promising pages. A bot may only cite a source it has actually opened — search-result snippets are leads, not evidence.
3. **Extract** — the bot pulls out the entities, numbers, dates, and claims each source makes, and keeps them tied to their source.
4. **Follow up** — gaps drive the next round: an entity mentioned once with no definition, a claim with no second source, a number that disagrees with another source — each becomes a sharper follow-up query.
5. **Cross-reference** — sources are compared claim by claim: where they agree, where they conflict, and which claims rest on a single source.
6. **Synthesize** — the final answer separates what is established (multiple sources), what is contested (sources disagree), and what is still unknown — and cites the opened sources for each part.

---

## The tools it runs on

All four tools are in the live registry (see [TOOLS.md](TOOLS.md)):

| Tool | Role in the loop |
|---|---|
| `web_search` | Candidate discovery, follow-up rounds |
| `web_scrape` | Full-page reading (markdown / text / HTML) |
| `web_fetch` | Fetching a known URL's full text |
| `web_crawl` | Following a site's structure when the answer spans many pages |
| `deep_research` | The whole pattern in one call: plans sub-queries, searches them in parallel, reads and digests the best sources, and — in `deep` depth — runs a gap-check and a second round before returning one evidence pack with citations |

The `grounded-citations` skill (in `skills/research/`) packages the citation discipline: every factual claim in the write-up points at a source the bot opened during the loop.

---

## Limits and good practice

- **Hop budget** — each round costs time and tokens; three to five rounds cover most questions. The bot states its round count when reporting.
- **Single-source claims stay labelled** — a fact seen in exactly one source is reported as such, never upgraded to consensus.
- **Conflicts are surfaced, not averaged** — when sources disagree, the answer shows both positions with their sources instead of splitting the difference.
- **Dead ends are reported** — if the loop cannot find a source for a key claim, the answer says so plainly rather than filling the gap from memory.

---

<p align="center"><sub>📚 <a href="README.md">Documentation index</a> · <a href="../README.md">Boom README</a></sub></p>
