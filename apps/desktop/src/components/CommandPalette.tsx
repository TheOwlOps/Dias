/**
 * CommandPalette — cmdk command palette (Ctrl/Cmd+K), P3.1.
 *
 * Renders defs from the ONE registry in `src/lib/commands.ts`.
 * Self-contained open state: the palette OWNS the Ctrl/Cmd+K binding
 * via its own window keydown listener (the keyboard-shortcuts hook
 * deliberately does not dispatch it — see useKeyboardShortcuts), and
 * also opens on the `dias:open-command-palette` window CustomEvent
 * for explicit dispatchers (e.g. a header ⌘K hint chip). Closing
 * restores focus to the element that had it before the palette
 * opened. Enter motion only (fade-in backdrop + dialog-pop-in
 * panel); closing stays instant to keep the palette snappy.
 *
 * Nested pages (root state machine): 'root' | 'models' | 'effort' |
 * 'panel'. Ctrl+K on a selected root item with a `panel` opens its
 * Action Panel instead of toggling the palette closed.
 */

import { useEffect, useMemo, useRef, useState } from "react";
import { Command } from "cmdk";
import { Check, MessageSquare, Search, Settings as SettingsIcon } from "lucide-react";
import "../styles/command-palette.css";
import { useLanguage } from "../lib/language";
import {
  getProvidersState,
  setProviderEffort,
  setProviderModel,
  type ProvidersState,
} from "../lib/api";
import {
  loadFrecency,
  normalizeSearchText,
  rankCommands,
  recentCommandIds,
  recordCommandUse,
  scoreCommand,
  SECTION_SEQUENCE,
  type CommandDef,
  type CommandSection,
  type FrecencyMap,
} from "../lib/commands";
import { BotAvatar } from "./BotAvatar";

export interface CommandPaletteProps {
  commands: CommandDef[];
  /** Active bot/group name shown as the footer context badge. */
  contextLabel?: string;
  /**
   * Called every time the palette transitions to open (C10). The
   * host uses it to refresh the data the palette searches — App's
   * Chats-section sessions — so created/renamed/deleted sessions are
   * never a stale mount-time snapshot.
   */
  onOpen?: () => void;
}

/** Event name another worker/window can dispatch to open the palette. */
export const OPEN_COMMAND_PALETTE_EVENT = "dias:open-command-palette";

type PalettePage = "root" | "models" | "effort" | "panel";

const SECTION_HEADING_KEY: Record<CommandSection, string> = {
  actions: "command.sectionActions",
  bots: "command.sectionBots",
  groups: "command.sectionGroups",
  chats: "command.sectionChats",
  settings: "command.sectionSettings",
};

const EFFORTS = ["low", "medium", "high"] as const;

export default function CommandPalette({
  commands,
  contextLabel,
  onOpen,
}: CommandPaletteProps) {
  const { t } = useLanguage();
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [page, setPage] = useState<PalettePage>("root");
  const [selectedId, setSelectedId] = useState("");
  const [panelParent, setPanelParent] = useState<CommandDef | null>(null);
  const [frecency, setFrecency] = useState<FrecencyMap>({});
  const [providersState, setProvidersState] = useState<ProvidersState | null>(
    null,
  );
  const inputRef = useRef<HTMLInputElement>(null);
  const restoreFocusRef = useRef<HTMLElement | null>(null);
  // Latest onOpen without re-running the open effect when the host
  // re-renders with a fresh callback identity.
  const onOpenRef = useRef(onOpen);
  onOpenRef.current = onOpen;

  const byId = useMemo(
    () => new Map(commands.map((c) => [c.id, c])),
    [commands],
  );

  const close = () => setOpen(false);

  // One Esc layer: leaving a page does NOT also clear the query —
  // clearing is the next Esc stage on the root page (P3.1 stack:
  // panel → clear query → close).
  const backToRoot = () => {
    setPage("root");
    setPanelParent(null);
  };

  // Open: remember the focused element + load frecency; close: restore.
  useEffect(() => {
    if (open) {
      // C10: let the host refresh the palette's search data (sessions).
      onOpenRef.current?.();
      const active = document.activeElement;
      restoreFocusRef.current =
        active instanceof HTMLElement ? active : null;
      setQuery("");
      setPage("root");
      setPanelParent(null);
      setFrecency(loadFrecency());
      // Focus the input on the next frame (it mounts with the panel).
      const id = window.setTimeout(() => inputRef.current?.focus(), 0);
      return () => window.clearTimeout(id);
    }
    const el = restoreFocusRef.current;
    restoreFocusRef.current = null;
    if (el && document.contains(el)) el.focus();
    return undefined;
  }, [open ]);

  // Open triggers: Ctrl/Cmd+K (toggle / Action Panel) + CustomEvent.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (
        (e.metaKey || e.ctrlKey) &&
        e.key.toLowerCase() === "k" &&
        !e.altKey
      ) {
        e.preventDefault();
        if (!open) {
          setOpen(true);
          return;
        }
        if (page === "root") {
          const selected = byId.get(selectedId);
          if (selected?.panel && selected.panel.length > 0) {
            setPanelParent(selected);
            setPage("panel");
            setQuery("");
          } else {
            setOpen(false);
          }
        }
        // On a nested page Ctrl+K is a no-op (footer hint is root-scoped).
      }
    };
    const onCustom = () => setOpen(true);
    window.addEventListener("keydown", onKey);
    window.addEventListener(OPEN_COMMAND_PALETTE_EVENT, onCustom);
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener(OPEN_COMMAND_PALETTE_EVENT, onCustom);
    };
  }, [open, page, selectedId, byId]);

  // Nested provider pages load the shared providers state on entry.
  useEffect(() => {
    if (!open || (page !== "models" && page !== "effort")) return;
    let cancelled = false;
    getProvidersState()
      .then((s) => {
        if (!cancelled) setProvidersState(s);
      })
      .catch(() => {
        if (!cancelled) setProvidersState(null);
      });
    return () => {
      cancelled = true;
    };
  }, [open, page]);

  const record = (id: string) => setFrecency(recordCommandUse(id));

  const runDef = (def: CommandDef) => {
    if (def.page) {
      setPage(def.page);
      setQuery("");
      return;
    }
    record(def.id);
    close();
    def.run();
  };

  const selectModel = (providerId: string, model: string) => {
    record("switch-model");
    close();
    void setProviderModel(providerId, model).catch(() => {});
  };

  const selectEffort = (effort: string) => {
    const active = providersState?.active;
    record("set-effort");
    close();
    if (active) void setProviderEffort(active, effort).catch(() => {});
  };

  const onInputKeyDown = (e: React.KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Escape") {
      e.preventDefault();
      // C6: never let a palette-consumed Escape reach the window
      // listeners of the layer underneath (SettingsModal, Marketplace
      // and App all close on window Escape). The capture-phase
      // listener below is the primary guard; this covers the input
      // path itself.
      e.stopPropagation();
      if (page !== "root") backToRoot();
      else if (query) setQuery("");
      else close();
    } else if (e.key === "Backspace" && page !== "root" && query === "") {
      e.preventDefault();
      e.stopPropagation();
      backToRoot();
    }
  };

  // Escape layering (C6): while the palette is open it is the topmost
  // layer, so it consumes Escape in the CAPTURE phase — ahead of the
  // bubble-phase window listeners of whatever sits underneath, no
  // matter which element inside the palette holds focus. One Esc runs
  // exactly one palette stage (page → root, clear query, close) and
  // nothing else. When the palette is closed this listener is gone
  // and Escape behaves exactly as before for the layers below.
  useEffect(() => {
    if (!open) return;
    const onKeyCapture = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      e.stopPropagation();
      if (page !== "root") backToRoot();
      else if (query) setQuery("");
      else close();
    };
    window.addEventListener("keydown", onKeyCapture, true);
    return () => window.removeEventListener("keydown", onKeyCapture, true);
    // backToRoot/close are plain setState wrappers, stable in effect.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, page, query]);

  const filter = (value: string, search: string): number => {
    if (page !== "root") return 1;
    const def = byId.get(value);
    if (!def) return 1;
    if (!search) return 1;
    return scoreCommand(def, search, frecency);
  };

  const renderItem = (def: CommandDef) => {
    const Icon = def.icon;
    return (
      <Command.Item
        key={def.id}
        value={def.id}
        keywords={[
          ...(def.aliases ?? []),
          normalizeSearchText(def.title),
        ]}
        onSelect={() => runDef(def)}
        className="cmdk-item"
      >
        {def.botAvatar ? (
          <span className="cmdk-avatar" aria-hidden="true">
            <BotAvatar
              botId={def.botAvatar.botId}
              name={def.botAvatar.name}
              emoji={def.botAvatar.emoji}
              avatarVariant={def.botAvatar.avatarVariant}
              color={def.botAvatar.color ?? undefined}
              size={20}
              animated={false}
            />
          </span>
        ) : Icon ? (
          <Icon className="cmdk-item-icon" aria-hidden="true" />
        ) : (
          <MessageSquare className="cmdk-item-icon" aria-hidden="true" />
        )}
        <span className="cmdk-item-label">{def.title}</span>
        {def.meta ? (
          <span className="cmdk-item-meta">{def.meta}</span>
        ) : def.shortcut ? (
          <kbd className="cmdk-kbd" aria-hidden="true">
            {def.shortcut}
          </kbd>
        ) : null}
      </Command.Item>
    );
  };

  if (!open) return null;

  const pageTitle =
    page === "models"
      ? t("command.modelsTitle")
      : page === "effort"
        ? t("command.effortTitle")
        : page === "panel"
          ? (panelParent?.title ?? "")
          : "";

  const recentDefs =
    page === "root" && !query
      ? recentCommandIds(frecency, commands, 5)
          .map((id) => byId.get(id))
          .filter((d): d is CommandDef => !!d)
      : [];
  const recentIds = new Set(recentDefs.map((d) => d.id));

  const activeProvider = providersState?.providers.find(
    (p) => p.id === providersState.active,
  );
  const activeEffort = activeProvider?.effort?.toLowerCase() ?? null;

  return (
    <div
      className="cmdk-backdrop fade-in"
      onClick={close}
      role="dialog"
      aria-modal="true"
      aria-label={t("command.title")}
    >
      <div className="cmdk-panel dialog-pop-in" onClick={(e) => e.stopPropagation()}>
        <Command
          label={t("command.availableActions")}
          filter={filter}
          onValueChange={setSelectedId}
          vimBindings={false}
          loop
        >
          <div className="cmdk-input-row">
            <Search className="cmdk-input-icon" aria-hidden="true" />
            <Command.Input
              ref={inputRef}
              value={query}
              onValueChange={setQuery}
              onKeyDown={onInputKeyDown}
              placeholder={
                pageTitle ? pageTitle : t("command.search")
              }
              aria-label={t("command.search")}
              className="cmdk-input"
            />
            <kbd className="cmdk-kbd" aria-hidden="true">
              esc
            </kbd>
          </div>

          {pageTitle && <div className="cmdk-page-title">{pageTitle}</div>}

          <Command.List className="cmdk-list">
            {page === "root" && !query && (
              <>
                {recentDefs.length > 0 && (
                  <Command.Group heading={t("command.sectionRecent")}>
                    {recentDefs.map(renderItem)}
                  </Command.Group>
                )}
                {SECTION_SEQUENCE.map((section) => {
                  let defs = commands.filter(
                    (c) => c.section === section && !recentIds.has(c.id),
                  );
                  if (section === "chats") defs = defs.slice(0, 5);
                  if (defs.length === 0) return null;
                  return (
                    <Command.Group
                      key={section}
                      heading={t(SECTION_HEADING_KEY[section])}
                    >
                      {defs.map(renderItem)}
                    </Command.Group>
                  );
                })}
              </>
            )}

            {page === "root" && query && (
              <Command.Group>
                {rankCommands(commands, query, frecency).map(renderItem)}
              </Command.Group>
            )}

            {page === "models" && (
              <>
                {(providersState?.providers ?? [])
                  .filter((p) => p.models.length > 0)
                  .map((p) => {
                    const currentModel = p.saved_model ?? p.models[0];
                    return (
                      <Command.Group key={p.id} heading={p.name}>
                        {p.models.map((m) => (
                          <Command.Item
                            key={`${p.id}-${m}`}
                            value={`model:${p.id}:${m}`}
                            onSelect={() => selectModel(p.id, m)}
                            className="cmdk-item"
                          >
                            <span className="cmdk-item-label">{m}</span>
                            {p.id === providersState?.active &&
                              m === currentModel && (
                                <Check
                                  className="cmdk-item-icon"
                                  aria-hidden="true"
                                />
                              )}
                          </Command.Item>
                        ))}
                      </Command.Group>
                    );
                  })}
                {providersState &&
                  providersState.providers.every(
                    (p) => p.models.length === 0,
                  ) && (
                    <p className="cmdk-empty">
                      {t("providers.noneConfigured")}
                    </p>
                  )}
                <Command.Group>
                  <Command.Item
                    value="configure-models"
                    onSelect={() => {
                      const def = byId.get("settings-providers");
                      close();
                      def?.run();
                    }}
                    className="cmdk-item"
                  >
                    <SettingsIcon
                      className="cmdk-item-icon"
                      aria-hidden="true"
                    />
                    <span className="cmdk-item-label">
                      {t("command.configureModels")}
                    </span>
                  </Command.Item>
                </Command.Group>
              </>
            )}

            {page === "effort" && (
              <Command.Group>
                {EFFORTS.map((effort) => (
                  <Command.Item
                    key={effort}
                    value={`effort:${effort}`}
                    onSelect={() => selectEffort(effort)}
                    className="cmdk-item"
                  >
                    <span className="cmdk-item-label">
                      {t(
                        `composer.effort${effort[0].toUpperCase()}${effort.slice(1)}`,
                      )}
                    </span>
                    {activeEffort === effort && (
                      <Check className="cmdk-item-icon" aria-hidden="true" />
                    )}
                  </Command.Item>
                ))}
              </Command.Group>
            )}

            {page === "panel" && panelParent && (
              <Command.Group>
                {panelParent.panel?.map((action) => {
                  const ActionIcon = action.icon;
                  return (
                    <Command.Item
                      key={action.id}
                      value={`panel:${panelParent.id}:${action.id}`}
                      onSelect={() => {
                        record(panelParent.id);
                        close();
                        action.run();
                      }}
                      className={`cmdk-item${action.danger ? " cmdk-item-danger" : ""}`}
                    >
                      {ActionIcon ? (
                        <ActionIcon
                          className="cmdk-item-icon"
                          aria-hidden="true"
                        />
                      ) : action.id === "bot-settings" ? (
                        <SettingsIcon
                          className="cmdk-item-icon"
                          aria-hidden="true"
                        />
                      ) : (
                        <MessageSquare
                          className="cmdk-item-icon"
                          aria-hidden="true"
                        />
                      )}
                      <span className="cmdk-item-label">{action.title}</span>
                    </Command.Item>
                  );
                })}
              </Command.Group>
            )}

            <Command.Empty className="cmdk-empty">
              {t("command.noCommandsMatch")} “{query.trim()}”.
            </Command.Empty>
          </Command.List>

          <div className="cmdk-footer">
            <span className="cmdk-context-badge">{contextLabel ?? ""}</span>
            <span className="cmdk-footer-hints">
              {`↵ ${t("command.footerOpen")} · Ctrl+K ${t("command.footerActions")} · Esc ${t("command.footerClose")}`}
            </span>
          </div>
        </Command>
      </div>
    </div>
  );
}
