/**
 * SSR tests for MessageFeedbackButtons. Node environment (no jsdom):
 * the component is rendered with renderToStaticMarkup, bare — the
 * LanguageContext default `t` returns the key itself, so aria-labels
 * appear as their i18n keys. The verdict state is seeded through the
 * real lib/feedback store with the api transport mocked.
 */
import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../lib/api", () => ({
  getMessageFeedback: vi.fn(),
  postMessageFeedback: vi.fn(),
}));

import { getMessageFeedback } from "../lib/api";
import { __resetFeedbackStoreForTests, ensureLoaded } from "../lib/feedback";
import { MessageFeedbackButtons } from "./MessageFeedbackButtons";

const mockGet = vi.mocked(getMessageFeedback);

function renderButtons(): string {
  return renderToStaticMarkup(
    <MessageFeedbackButtons
      messageId="h-9"
      buttonClassName="gc-action-btn"
      errorClassName="gc-feedback-error"
    />,
  );
}

beforeEach(() => {
  __resetFeedbackStoreForTests();
  mockGet.mockReset();
  mockGet.mockResolvedValue(null);
});

describe("MessageFeedbackButtons", () => {
  it("renders both thumbs with localized labels and neither pressed when no verdict is stored", async () => {
    await ensureLoaded("h-9");
    const html = renderButtons();
    expect(html).toContain('aria-label="chat.feedbackLike"');
    expect(html).toContain('aria-label="chat.feedbackDislike"');
    expect(html).toContain('aria-pressed="false"');
    expect(html).not.toContain('aria-pressed="true"');
    expect(html).not.toContain("is-active");
  });

  it("renders the stored like verdict active: aria-pressed, is-active class, filled icon", async () => {
    mockGet.mockResolvedValue("like");
    await ensureLoaded("h-9");
    const html = renderButtons();
    expect(html).toContain('aria-pressed="true"');
    expect(html).toContain("is-active");
    expect(html).toContain('fill="currentColor"');
  });
});
