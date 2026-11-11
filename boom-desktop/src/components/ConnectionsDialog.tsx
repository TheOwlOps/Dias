/**
 * ConnectionsDialog — the ONE home for every Boom connection
 * (DESIGN: boom-ts-bridges/connections-dialog/DESIGN.md).
 *
 * A standalone dialog opened from the sidebar's "Connections" pill:
 * header + subtitle, a "Connected: X channels · Y apps" summary line
 * (click = the Connected filter), one search box, category chips,
 * and the sections — Chat channels and Apps & services (ToolManager,
 * which keeps all connect state/handlers and the RunModal host),
 * MCP servers and SSH (Wave 2, McpSection / SshHosts).
 *
 * No new backend routes: every status and action rides the existing
 * endpoints (DESIGN §7). The Marketplace keeps its own Connections
 * tab until Wave 3 shrinks it to a button opening this dialog.
 *
 * Nested-overlay discipline mirrors the Marketplace: sub-dialogs
 * (connect forms, QR panels, the RunModal, the MCP review) render
 * inside this dialog's root and none of them handle Escape, so
 * Escape here dismisses the topmost nested overlay through its own
 * backdrop click handler and only closes this dialog when no nested
 * overlay is up.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { Plug, Search, X } from "lucide-react";
import { useLanguage } from "../lib/language";
import { fetchConnectionStatus, type ConnectionStatus } from "../lib/connectionStatus";
import { McpSection } from "./McpSection";
import { SshHosts } from "./SshHosts";
import ToolManager from "./ToolManager";

/** A section the opener can ask the dialog to land on. */
export type ConnectionsFocus = "channels" | "services" | "mcp" | "ssh";

type Chip = "all" | "connected" | ConnectionsFocus;

interface Props {
  onClose(): void;
  /**
   * Section to open on, Marketplace-style per-open semantics: seeds
   * the chip at mount and is re-applied only when the value changes
   * to a new focus while mounted. Plain opens pass null.
   */
  initialFocus?: ConnectionsFocus | null;
}

const SUMMARY_REFRESH_MS = 15_000;

export function ConnectionsDialog({ onClose, initialFocus }: Props) {
  const { t } = useLanguage();
  const [chip, setChip] = useState<Chip>(initialFocus ?? "all");
  const [query, setQuery] = useState("");
  const [status, setStatus] = useState<ConnectionStatus | null>(null);
  const dialogRef = useRef<HTMLDivElement>(null);

  // Per-open initial focus, ref-tracked like the Marketplace's: a
  // new focus arriving while mounted (palette / deeplink) re-seeds
  // the chip; the mount value never fights the user's own chip picks.
  const lastInitialFocusRef = useRef(initialFocus ?? null);
  useEffect(() => {
    const focus = initialFocus ?? null;
    if (focus && focus !== lastInitialFocusRef.current) {
      setChip(focus);
    }
    lastInitialFocusRef.current = focus;
  }, [initialFocus]);

  // Summary counts: fetch on mount, then poll slowly while open so
  // connects/disconnects done inside the dialog show up on the line.
  useEffect(() => {
    let cancelled = false;
    const load = () => {
      void fetchConnectionStatus().then((s) => {
        if (!cancelled) setStatus(s);
      });
    };
    load();
    const id = setInterval(load, SUMMARY_REFRESH_MS);
    return () => {
      cancelled = true;
      clearInterval(id);
    };
  }, []);

  // Exit motion, same pair as the Marketplace: closes this dialog
  // owns play a 140ms fade-out before the parent's onClose unmounts.
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  const [closing, setClosing] = useState(false);
  const closeTimer = useRef<number | null>(null);
  const requestClose = useCallback(() => {
    setClosing((prev) => {
      if (prev) return prev;
      closeTimer.current = window.setTimeout(() => onCloseRef.current(), 140);
      return true;
    });
  }, []);
  useEffect(
    () => () => {
      if (closeTimer.current !== null) window.clearTimeout(closeTimer.current);
    },
    [],
  );

  /** Topmost nested overlay inside this dialog (see header note). */
  const topmostNestedOverlay = useCallback((): HTMLElement | null => {
    const root = dialogRef.current;
    if (!root) return null;
    const overlays = root.querySelectorAll<HTMLElement>(".fixed.inset-0");
    let best: HTMLElement | null = null;
    let bestScore = -Infinity;
    overlays.forEach((el, i) => {
      const z = Number.parseInt(getComputedStyle(el).zIndex || "0", 10) || 0;
      const score = z * 1000 + i;
      if (score > bestScore) {
        bestScore = score;
        best = el;
      }
    });
    return best;
  }, []);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      const nested = topmostNestedOverlay();
      if (nested) {
        nested.click();
        return;
      }
      requestClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [requestClose, topmostNestedOverlay]);

  const chipButton = (value: Chip, label: string) => {
    const active = chip === value;
    return (
      <button
        key={value}
        type="button"
        aria-pressed={active}
        onClick={() => setChip(value)}
        className={`rounded-full border px-3.5 py-1.5 text-[13px] font-medium transition ${
          active
            ? "border-transparent bg-[var(--accent)] text-[var(--accent-fg)]"
            : "border-[var(--border)] text-[var(--text)] hover:bg-[var(--surface-2)]"
        }`}
      >
        {label}
      </button>
    );
  };

  const summaryParts = status
    ? [
        t("connections.summaryChannels", {
          count: status.connectedChannelIds.length,
        }),
        t("connections.summaryServices", {
          count: status.connectedConnectorIds.length,
        }),
        t("connections.summaryMcp", { count: status.mcpEnabled }),
      ]
    : [];

  return (
    <div
      className={`fixed inset-0 z-50 flex items-stretch justify-center bg-black/60 p-4 sm:items-center ${closing ? "fade-out" : "fade-in"}`}
      role="dialog"
      aria-modal="true"
      aria-label={t("connections.title")}
      onClick={requestClose}
    >
      <div
        ref={dialogRef}
        className={`flex max-h-[min(760px,92vh)] w-full max-w-[780px] flex-col overflow-hidden rounded-[var(--radius-modal)] border border-[var(--border)] bg-[var(--surface)] shadow-2xl ${closing ? "dialog-pop-out" : "dialog-pop-in"}`}
        onClick={(e) => e.stopPropagation()}
      >
        <header className="px-7 pt-6 pb-4">
          <div className="flex items-center gap-2.5">
            <Plug className="h-5 w-5 text-[var(--accent)]" aria-hidden="true" />
            <h1 className="flex-1 truncate text-lg font-semibold text-[var(--text)]">
              {t("connections.title")}
            </h1>
            <button
              type="button"
              onClick={requestClose}
              aria-label={t("common.close")}
              className="rounded-full p-1.5 text-[var(--muted)] transition hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
            >
              <X className="h-5 w-5" />
            </button>
          </div>
          <p className="mt-1.5 text-[13px] text-[var(--muted)]">
            {t("connections.subtitle")}
          </p>
          {status !== null && (
            <button
              type="button"
              onClick={() => setChip("connected")}
              className="mt-2 text-[13px] font-medium text-[var(--link)] hover:underline"
            >
              {t("connections.connectedLabel")}: {summaryParts.join(" · ")} ›
            </button>
          )}
        </header>

        <div className="px-7 pb-4">
          {/* The dialog search covers channels + services only: the
              MCP section carries its own catalog search and SSH has
              none, so the box hides on those two chips (DESIGN §5.2). */}
          {chip !== "mcp" && chip !== "ssh" && (
            <div className="relative">
              <Search
                className="pointer-events-none absolute top-1/2 left-3 h-4 w-4 -translate-y-1/2 text-[var(--muted)]"
                aria-hidden="true"
              />
              <input
                type="search"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                placeholder={t("tools.searchPlaceholder")}
                aria-label={t("tools.searchPlaceholder")}
                className="w-full rounded-xl bg-[var(--surface-2)] py-2.5 pr-3 pl-9 text-sm text-[var(--text)] outline-none placeholder:text-[var(--muted)]"
              />
            </div>
          )}
          <div className="mt-3 flex flex-wrap gap-2" role="group" aria-label={t("connections.title")}>
            {chipButton("all", t("marketplace.all"))}
            {chipButton("connected", t("connections.connectedLabel"))}
            {chipButton("channels", t("channels.header"))}
            {chipButton("services", t("connections.chipServices"))}
            {chipButton("mcp", t("mcp.title"))}
            {chipButton("ssh", t("marketplace.ssh.title"))}
          </div>
        </div>

        <div className="min-h-0 flex-1 overflow-y-auto px-7 pb-7">
          {chip !== "mcp" && chip !== "ssh" && (
            <ToolManager
              view="connections"
              query={query}
              onQueryChange={setQuery}
              sections={
                chip === "channels"
                  ? "channels"
                  : chip === "services"
                    ? "services"
                    : "all"
              }
              filter={chip === "connected" ? "connected" : "all"}
            />
          )}

          {/* MCP: one mounted instance across the all / connected /
              mcp chips (variant switches), so a pending install
              review survives moving between those views. In "all"
              the section sits below the services and hides while a
              dialog search is active (the search covers channels +
              services only). The Connected view shows the installed
              list only; SSH stays out of that view (DESIGN §5.2). */}
          {(chip === "mcp" ||
            chip === "connected" ||
            (chip === "all" && query.trim() === "")) && (
            <div className={chip === "all" ? "mt-10" : undefined}>
              <McpSection variant={chip === "connected" ? "installed" : "full"} />
            </div>
          )}

          {(chip === "ssh" || (chip === "all" && query.trim() === "")) && (
            <div className={chip === "all" ? "mt-10" : undefined}>
              <h2 className="text-sm font-semibold uppercase tracking-wide text-[var(--muted)]">
                {t("marketplace.ssh.title")}
              </h2>
              <div className="mt-3">
                <SshHosts />
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
