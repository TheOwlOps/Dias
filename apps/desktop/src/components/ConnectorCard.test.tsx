/** @vitest-environment jsdom */
/**
 * ConnectorCard simple-card contract (connections-cards):
 *  - the card face exposes exactly ONE primary button;
 *  - a plain (non-form) connector connects in 1 click (onConnect
 *    directly, no expand, no dialog);
 *  - an inline-form connector (email / Google OAuth / Meta OAuth)
 *    opens the Connector Panel Dialog hosting that form instead;
 *  - a connected connector's Manage opens the panel hosting exactly
 *    the old expanded content: Disconnect, the dev tools list with
 *    Run buttons, and the note.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import ConnectorCard from "./ConnectorCard";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => { root.unmount(); });
  container.remove();
});

function cardEl(id: string): HTMLElement {
  const el = container.querySelector(`[data-testid="connector-card-${id}"]`);
  if (!el) throw new Error(`connector card ${id} not found`);
  return el as HTMLElement;
}

describe("ConnectorCard simple cards", () => {
  it("plain not-connected connector: one button, 1 click calls onConnect, no dialog", async () => {
    const onConnect = vi.fn();
    await act(async () => {
      root.render(
        <ConnectorCard
          connector={{ id: "github", name: "GitHub", description: "Repos", connected: false }}
          onConnect={onConnect}
        />,
      );
    });
    await act(async () => {});
    const btns = [...cardEl("github").querySelectorAll("button")];
    expect(btns.length).toBe(1);
    expect(btns[0].textContent).toContain("connectors.connect");
    await act(async () => { btns[0].click(); });
    expect(onConnect).toHaveBeenCalledWith("github");
    expect(container.querySelector('[role="dialog"]')).toBeNull();
  });

  it("email connector: Connect opens the panel dialog hosting EmailLoginForm", async () => {
    const onConnect = vi.fn();
    await act(async () => {
      root.render(
        <ConnectorCard
          connector={{ id: "email", name: "Email", description: "IMAP", connected: false }}
          onConnect={onConnect}
        />,
      );
    });
    await act(async () => {});
    const btn = cardEl("email").querySelector("button")!;
    await act(async () => { btn.click(); });
    await act(async () => {});
    expect(onConnect).not.toHaveBeenCalled();
    const dialog = container.querySelector('[role="dialog"]');
    expect(dialog).toBeTruthy();
    // EmailLoginForm renders its email/password inputs in the dialog.
    expect(
      dialog?.querySelector('input[placeholder="connectors.emailLogin.emailPlaceholder"]') ??
        dialog?.textContent?.includes("connectors.emailLogin"),
    ).toBeTruthy();
  });

  it("google-oauth connector: Connect opens the panel dialog (OAuth form), not onConnect", async () => {
    const onConnect = vi.fn();
    // GoogleOAuthConnect probes its config endpoint on mount; stub
    // fetch so the probe fails closed into its config form.
    vi.stubGlobal("fetch", vi.fn(async () => ({ ok: false, status: 404, json: async () => ({}) })));
    await act(async () => {
      root.render(
        <ConnectorCard
          connector={{ id: "gmail", name: "Gmail", description: "Mail", connected: false }}
          onConnect={onConnect}
        />,
      );
    });
    await act(async () => {});
    const btn = cardEl("gmail").querySelector("button")!;
    await act(async () => { btn.click(); });
    await act(async () => {});
    expect(onConnect).not.toHaveBeenCalled();
    expect(container.querySelector('[role="dialog"]')).toBeTruthy();
    vi.unstubAllGlobals();
  });

  it("connected connector: Manage opens the panel with Disconnect, tools list and Run", async () => {
    const onDisconnect = vi.fn();
    const onRunTool = vi.fn();
    await act(async () => {
      root.render(
        <ConnectorCard
          connector={{ id: "github", name: "GitHub", description: "Repos", connected: true }}
          tools={[{ name: "github_list_repos", description: "List repos" }]}
          onDisconnect={onDisconnect}
          onRunTool={onRunTool}
          note="a note"
        />,
      );
    });
    await act(async () => {});
    const btns = [...cardEl("github").querySelectorAll("button")];
    expect(btns.length).toBe(1);
    expect(btns[0].textContent).toContain("common.manage");
    await act(async () => { btns[0].click(); });
    await act(async () => {});
    const dialog = container.querySelector('[role="dialog"]');
    expect(dialog).toBeTruthy();
    expect(dialog?.textContent).toContain("connectors.disconnect");
    expect(dialog?.textContent).toContain("connectors.technicalFunctions");
    expect(dialog?.textContent).toContain("a note");
    const runBtn = [...dialog!.querySelectorAll<HTMLButtonElement>("button")].find(
      (b) => b.textContent?.trim() === "Run",
    );
    expect(runBtn).toBeTruthy();
    await act(async () => { runBtn!.click(); });
    expect(onRunTool).toHaveBeenCalledWith("github_list_repos", "List repos");
    const discBtn = [...dialog!.querySelectorAll<HTMLButtonElement>("button")].find(
      (b) => b.textContent?.includes("connectors.disconnect"),
    );
    await act(async () => { discBtn!.click(); });
    expect(onDisconnect).toHaveBeenCalledWith("github");
  });
});

describe("ConnectorCard icon slot (brand marks)", () => {
  /** First element in the connector row: an <svg> for real marks and
   *  generic icons, a letter <span> only for unknown ids. (The row
   *  face replaced the card face in Connections Wave 1; the icon
   *  slot is the first child of the row's flex line.) */
  function headerIcon(id: string): Element | null {
    return cardEl(id).querySelector(":scope > div:first-child > :first-child");
  }

  it("brand-named connectors render their real mark, not a letter tile", async () => {
    for (const [id, name] of [
      ["duffel", "Duffel"],
      ["finances", "Finances"],
      ["flightaware", "FlightAware"],
      ["ticketmaster", "Ticketmaster"],
      ["tailscale", "Tailscale"],
    ] as const) {
      await act(async () => {
        root.render(
          <ConnectorCard connector={{ id, name, description: "x", connected: false }} />,
        );
      });
      await act(async () => {});
      const icon = headerIcon(id);
      expect(icon?.tagName.toLowerCase(), id).toBe("svg");
      expect(icon?.querySelector("path"), id).toBeTruthy();
    }
  });

  it("email (generic IMAP, no brand) renders the generic Mail icon, not an 'E' tile", async () => {
    await act(async () => {
      root.render(
        <ConnectorCard
          connector={{ id: "email", name: "Email", description: "x", connected: false }}
        />,
      );
    });
    await act(async () => {});
    const icon = headerIcon("email");
    expect(icon?.tagName.toLowerCase()).toBe("svg");
    expect(icon?.classList.contains("lucide-mail")).toBe(true);
  });

  it("unknown connector ids keep the letter fallback", async () => {
    await act(async () => {
      root.render(
        <ConnectorCard
          connector={{ id: "mystery", name: "Mystery", description: "x", connected: false }}
        />,
      );
    });
    await act(async () => {});
    const icon = headerIcon("mystery");
    expect(icon?.tagName.toLowerCase()).toBe("span");
    expect(icon?.textContent).toBe("M");
  });
});
