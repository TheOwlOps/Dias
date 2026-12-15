/**
 * SSR shell tests for TasksPanel (components/TasksPanel.tsx) — same
 * plain-node pattern as the other component tests: without a
 * LanguageProvider the labels render as their i18n keys. The data
 * path is lib/api's getTasks, contract-tested there; this pins the
 * dialog chrome (title, refresh, read-only note, close).
 */
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { TasksPanel } from "./TasksPanel";

describe("TasksPanel", () => {
  it("TP-01: renders dialog chrome with tasks keys", () => {
    const html = renderToStaticMarkup(
      <TasksPanel onClose={() => undefined} bots={[]} />,
    );
    expect(html).toContain('role="dialog"');
    expect(html).toContain("tasks.title");
    expect(html).toContain("tasks.refresh");
    expect(html).toContain("tasks.readOnlyNote");
  });
});
