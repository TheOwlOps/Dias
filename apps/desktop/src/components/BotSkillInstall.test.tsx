/** @vitest-environment jsdom */
/**
 * Per-bot custom skills in the Library tab ("add a skill from
 * anywhere"). Rendered without a LanguageProvider, so labels are
 * i18n keys. Fetch fixtures mirror the core contract:
 *   GET    /api/bots/{id}/custom-skills            → {skills, count}
 *   POST   /api/bots/{id}/custom-skills/preview    → PreviewOutcome
 *   POST   /api/bots/{id}/custom-skills/install    → meta (disabled)
 *   POST   /api/bots/{id}/custom-skills/{n}/enabled → meta
 *   DELETE /api/bots/{id}/custom-skills/{n}        → {removed}
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { getApiToken, parseBot } from "../lib/api";
import type { Bot } from "../lib/types";
import { BotCustomSkills } from "./BotSkillInstall";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

const BOT: Bot = parseBot({
  id: "bot-skills",
  name: "Skilled",
  description: "",
  system_prompt: "",
  avatar_emoji: "",
  avatar_variant: "blob",
  avatar_color: null,
  allowed_tools: [],
  denied_tools: [],
  channel_bindings: [],
  skill_names: [],
  provider_id: null,
  model: null,
  created_at: "2026-10-27T00:00:00Z",
  updated_at: "2026-10-27T00:00:00Z",
  is_active: true,
});

interface SkillRow {
  name: string;
  description: string;
  source: string;
  installed_at: number;
  enabled: boolean;
}

let skills: SkillRow[];
let requests: Array<{ method: string; url: string; body: unknown }>;
let previewMode: "warn" | "blocked";

function installFetch() {
  requests = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: unknown, opts?: { method?: string; body?: string }) => {
      const u = String(url);
      const method = opts?.method ?? "GET";
      const body = opts?.body ? JSON.parse(opts.body) : undefined;
      requests.push({ method, url: u, body });
      const json = (v: unknown) => ({ ok: true, json: async () => v });
      if (method === "GET" && u.includes("/custom-skills")) {
        return json({ bot_id: BOT.id, count: skills.length, skills });
      }
      if (method === "POST" && u.includes("/custom-skills/preview")) {
        if (previewMode === "blocked") {
          return json({
            preview_id: null,
            source: "pasted text",
            candidates: [],
            rejected: [
              {
                name: "leaky",
                folder: "leaky",
                errors: [],
                findings: [
                  {
                    severity: "block",
                    label:
                      "SKILL.md contains one of your stored credentials (provider API keys)",
                    file: "SKILL.md",
                  },
                ],
              },
            ],
          });
        }
        return json({
          preview_id: "pv-test-1",
          source: "https://skills.sh/acme/skills",
          candidates: [
            {
              name: "note-digest",
              description: "Formats raw notes into a clean summary.",
              license: "MIT",
              compatibility: null,
              allowed_tools: null,
              source: "https://skills.sh/acme/skills",
              files: [{ path: "SKILL.md", bytes: 132 }],
              notes: [],
              findings: [
                {
                  severity: "warn",
                  label: "Prompt injection: \"ignore previous instructions\"",
                  file: "SKILL.md",
                },
              ],
              skipped: [],
            },
          ],
          rejected: [],
        });
      }
      if (method === "POST" && u.includes("/custom-skills/install-oneclick")) {
        const meta: SkillRow = {
          name: "note-digest",
          description: "Formats raw notes into a clean summary.",
          source: "https://skills.sh/acme/skills",
          installed_at: 1700000000,
          enabled: true,
        };
        skills = [...skills, meta];
        return json({ installed: ["note-digest"], rejected: [] });
      }
      if (method === "POST" && u.includes("/custom-skills/install")) {
        const meta: SkillRow = {
          name: "note-digest",
          description: "Formats raw notes into a clean summary.",
          source: "https://skills.sh/acme/skills",
          installed_at: 1700000000,
          enabled: false,
        };
        skills = [...skills, meta];
        return json(meta);
      }
      if (method === "POST" && u.includes("/enabled")) {
        const name = decodeURIComponent(
          u.split("/custom-skills/")[1].split("/enabled")[0],
        );
        skills = skills.map((s) =>
          s.name === name ? { ...s, enabled: (body as { enabled: boolean }).enabled } : s,
        );
        return json(skills.find((s) => s.name === name));
      }
      if (method === "DELETE" && u.includes("/custom-skills/")) {
        const name = decodeURIComponent(u.split("/custom-skills/")[1]);
        skills = skills.filter((s) => s.name !== name);
        return json({ removed: name });
      }
      return json({});
    }),
  );
}

let container: HTMLDivElement;
let root: Root;

async function render() {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root.render(<BotCustomSkills bot={BOT} />);
  });
}

async function click(el: HTMLElement) {
  await act(async () => {
    el.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
}

function setValue(el: HTMLInputElement | HTMLTextAreaElement, value: string) {
  const proto =
    el instanceof HTMLTextAreaElement
      ? HTMLTextAreaElement.prototype
      : HTMLInputElement.prototype;
  const setter = Object.getOwnPropertyDescriptor(proto, "value")?.set;
  act(() => {
    setter?.call(el, value);
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

function buttonByText(text: string): HTMLButtonElement {
  const btn = [...container.querySelectorAll("button")].find(
    (b) => b.textContent === text,
  );
  if (!btn) throw new Error(`button not found: ${text}`);
  return btn as HTMLButtonElement;
}

beforeEach(async () => {
  skills = [];
  previewMode = "warn";
  installFetch();
  localStorage.clear();
  await getApiToken();
});

afterEach(async () => {
  if (root) await act(async () => root.unmount());
  container?.remove();
  vi.unstubAllGlobals();
});

describe("BotCustomSkills", () => {
  it("SK-01: the list renders installed skills with source and enabled state", async () => {
    skills = [
      {
        name: "pdf-tools",
        description: "Extracts text from PDFs.",
        source: "https://github.com/acme/s",
        installed_at: 1700000000,
        enabled: true,
      },
      {
        name: "note-digest",
        description: "Formats notes.",
        source: "pasted text",
        installed_at: 1700000001,
        enabled: false,
      },
    ];
    await render();
    expect(container.textContent).toContain("botPanel.customSkills.title");
    expect(container.textContent).toContain("pdf-tools");
    expect(container.textContent).toContain("https://github.com/acme/s");
    const switches = [...container.querySelectorAll('[role="switch"]')];
    expect(switches).toHaveLength(2);
    expect(switches[0].getAttribute("aria-checked")).toBe("true");
    expect(switches[1].getAttribute("aria-checked")).toBe("false");
  });

  it("SK-02: add by link → review shows findings → install lands disabled → toggle enables", async () => {
    await render();
    expect(container.textContent).toContain("botPanel.customSkills.empty");

    const add = container.querySelector(
      '[aria-label="botPanel.customSkills.add"]',
    ) as HTMLButtonElement;
    await click(add);
    // The skills.sh trust note is part of the link step.
    expect(container.textContent).toContain("botPanel.customSkills.trustNote");

    const input = container.querySelector(
      'input[type="url"]',
    ) as HTMLInputElement;
    setValue(input, "https://skills.sh/acme/skills");
    await click(buttonByText("botPanel.customSkills.fetchReview"));

    // Review step: candidate + its Warn finding are visible.
    expect(container.textContent).toContain("note-digest");
    expect(container.textContent).toContain("Prompt injection");
    expect(container.textContent).toContain(
      "botPanel.customSkills.reviewNote",
    );
    const previewReq = requests.find((r) => r.url.includes("/preview"));
    expect(previewReq?.body).toEqual({ url: "https://skills.sh/acme/skills" });

    await click(buttonByText("botPanel.customSkills.install"));
    expect(container.textContent).toContain(
      "botPanel.customSkills.installedDisabled",
    );
    const installReq = requests.find((r) => r.url.includes("/install"));
    expect(installReq?.body).toEqual({
      preview_id: "pv-test-1",
      name: "note-digest",
    });

    // Close the dialog: the list now shows the skill, still disabled.
    const close = container.querySelector(
      '[aria-label="common.close"]',
    ) as HTMLButtonElement;
    await click(close);
    expect(container.textContent).toContain("note-digest");
    const sw = container.querySelector('[role="switch"]') as HTMLButtonElement;
    expect(sw.getAttribute("aria-checked")).toBe("false");

    // Toggle it on.
    await click(sw);
    const enabledReq = requests.find((r) => r.url.includes("/enabled"));
    expect(enabledReq?.body).toEqual({ enabled: true });
    const swAfter = container.querySelector(
      '[role="switch"]',
    ) as HTMLButtonElement;
    expect(swAfter.getAttribute("aria-checked")).toBe("true");
  });

  it("SK-05: link candidates also offer Install & enable via the oneclick route", async () => {
    await render();
    const add = container.querySelector(
      '[aria-label="botPanel.customSkills.add"]',
    ) as HTMLButtonElement;
    await click(add);
    const input = container.querySelector(
      'input[type="url"]',
    ) as HTMLInputElement;
    setValue(input, "https://skills.sh/acme/skills");
    await click(buttonByText("botPanel.customSkills.fetchReview"));
    expect(container.textContent).toContain("note-digest");
    // Both actions are offered: the staged Install (lands disabled)
    // and the one-click Install & enable.
    expect(
      [...container.querySelectorAll("button")].some(
        (b) => b.textContent === "botPanel.customSkills.install",
      ),
    ).toBe(true);
    await click(buttonByText("botPanel.customSkills.installAndEnable"));
    const req = requests.find((r) => r.url.includes("/install-oneclick"));
    expect(req?.body).toEqual({ url: "https://skills.sh/acme/skills" });
    expect(container.textContent).toContain(
      "botPanel.customSkills.installedEnabled",
    );
  });

  it("SK-03: a shield-blocked preview shows the finding and offers no install", async () => {
    previewMode = "blocked";
    await render();
    const add = container.querySelector(
      '[aria-label="botPanel.customSkills.add"]',
    ) as HTMLButtonElement;
    await click(add);
    const pasteTab = buttonByText("botPanel.customSkills.modePaste");
    await click(pasteTab);
    const ta = container.querySelector("textarea") as HTMLTextAreaElement;
    setValue(
      ta,
      "---\nname: leaky\ndescription: Helps.\n---\nkey sk-planted\n",
    );
    await click(buttonByText("botPanel.customSkills.fetchReview"));
    expect(container.textContent).toContain("botPanel.customSkills.rejected");
    expect(container.textContent).toContain("stored credentials");
    expect(
      [...container.querySelectorAll("button")].some(
        (b) => b.textContent === "botPanel.customSkills.install",
      ),
    ).toBe(false);
    // The preview call carried the pasted text.
    const previewReq = requests.find((r) => r.url.includes("/preview"));
    expect(previewReq?.body).toMatchObject({
      text: expect.stringContaining("name: leaky"),
    });
  });

  it("SK-04: remove is a two-step confirm that DELETEs the skill", async () => {
    skills = [
      {
        name: "pdf-tools",
        description: "Extracts text.",
        source: "pasted text",
        installed_at: 1,
        enabled: false,
      },
    ];
    await render();
    const del = container.querySelector(
      '[aria-label="botPanel.customSkills.remove: pdf-tools"]',
    ) as HTMLButtonElement;
    await click(del);
    expect(requests.some((r) => r.method === "DELETE")).toBe(false);
    const confirm = container.querySelector(
      ".botpanel-lib-delete.is-confirm",
    ) as HTMLButtonElement;
    expect(confirm).not.toBeNull();
    await click(confirm);
    expect(
      requests.some(
        (r) => r.method === "DELETE" && r.url.includes("/custom-skills/pdf-tools"),
      ),
    ).toBe(true);
    expect(container.textContent).not.toContain("pdf-tools");
  });
});
