# Deep research in Boom — the multi-hop research pattern

A Boom bot does not stop at one search. For a research question it runs a
**multi-hop loop**: search, read the sources in full, note what is still
missing, search again with sharper questions, and only then write the answer —
with citations to the sources it actually opened.

## The loop

```
   question
      │
      ▼
 ┌──────────┐   results   ┌──────────┐   page text   ┌────────────┐
 │  search  │ ──────────▶ │   read   │ ────────────▶ │  extract   │
 └──────────┘             └──────────┘               │  entities, │
      ▲                                              │  numbers,  │
      │ follow-up questions                          │  claims    │
      │                                              └─────┬──────┘
      └────────────────────────────────────────────────────┘
                                                           │
                                                           ▼
                                              ┌──────────────────────┐
                                              │ cross-reference and  │
                                              │ synthesize, with     │
                                              │ citations            │
                                              └──────────────────────┘
```

1. **Search** — `web_search` finds candidate sources (keyless; no API key
   needed).
2. **Read** — `web_scrape` / `web_fetch` pull the full text of the promising
   pages. A bot may only cite a source it has actually opened — search-result
   snippets are leads, not evidence.
3. **Extract** — the bot pulls out the entities, numbers, dates, and claims
   each source makes, and keeps them tied to their source.
4. **Follow up** — gaps drive the next round: an entity mentioned once with no
   definition, a claim with no second source, a number that disagrees with
   another source — each becomes a sharper follow-up query.
5. **Cross-reference** — sources are compared claim by claim: where they
   agree, where they conflict, and which claims rest on a single source.
6. **Synthesize** — the final answer separates what is established (multiple
   sources), what is contested (sources disagree), and what is still unknown —
   and cites the opened sources for each part.

## The tools it runs on

| Tool | Role in the loop |
|---|---|
| `web_search` | Candidate discovery, follow-up rounds |
| `web_scrape` | Full-page reading (markdown / text / HTML) |
| `web_crawl` | Following a site's structure when the answer spans many pages |
| `web_search_images` | Visual sources when the question needs them |

The `grounded-citations` skill (in `skills/research/`) packages the citation
discipline: every factual claim in the write-up points at a source the bot
opened during the loop.

## Limits and good practice

- **Hop budget** — each round costs time and tokens; three to five rounds
  cover most questions. The bot states its round count when reporting.
- **Single-source claims stay labelled** — a fact seen in exactly one source
  is reported as such, never upgraded to consensus.
- **Conflicts are surfaced, not averaged** — when sources disagree, the answer
  shows both positions with their sources instead of splitting the difference.
- **Dead ends are reported** — if the loop cannot find a source for a key
  claim, the answer says so plainly rather than filling the gap from memory.
