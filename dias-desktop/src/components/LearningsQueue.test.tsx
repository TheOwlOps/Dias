/**
 * Tests for LearningsQueue (components/LearningsQueue.tsx).
 *
 * The vitest environment is plain node (no jsdom), so — like the
 * DmStatusPill tests — these pin the SSR shell (the section renders
 * its title key without a LanguageProvider, whose default `t`
 * returns keys) and the pure source-label mapping. The fetch/act
 * behaviour rides the pre-existing staging API helpers in lib/api,
 * which carry their own contract tests.
 */
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { LearningsQueue, sourceLabel } from "./LearningsQueue";

const key = (k: string) => k;

describe("LearningsQueue", () => {
  it("LQ-01: renders the queue section with its title key", () => {
    const html = renderToStaticMarkup(<LearningsQueue />);
    expect(html).toContain("learnings.title");
    expect(html).toContain('aria-label="learnings.title"');
  });

  it("LQ-02: maps staged-skill sources to their labels", () => {
    expect(sourceLabel("conversation", key)).toBe("learnings.sourceConversation");
    expect(sourceLabel("teach-from-session:abc123", key)).toBe("learnings.sourceTeach");
    expect(sourceLabel("https://github.com/x/y", key)).toBe("learnings.sourceInstall");
    expect(sourceLabel("some-local-path", key)).toBe("some-local-path");
  });
});
