import { useEffect, useState } from "react";
import { Check, Loader2, X } from "lucide-react";
import { createBot, listBotTemplates } from "../lib/api";
import type { Bot, BotTemplate } from "../lib/types";
import { useLanguage } from "../lib/language";
import { BotAvatar } from "./BotAvatar";

/**
 * BotTemplatePicker — Grok-style starter pack dialog.
 *
 * Lists the 10 ready-made bot templates (each with its own avatar, curated
 * tools and specialty skills). The user ticks the ones they want and they
 * are created as regular bots via `POST /api/bots`.
 */
export function BotTemplatePicker({
  onDone,
  onCancel,
}: {
  /** Called with the created bots (empty when the user picked none). */
  onDone(bots: Bot[]): void;
  onCancel(): void;
}) {
  const { t } = useLanguage();
  const [templates, setTemplates] = useState<BotTemplate[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [creating, setCreating] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    listBotTemplates()
      .then((list) => {
        if (!cancelled) setTemplates(list);
      })
      .catch((e) => {
        if (!cancelled)
          setLoadError(e instanceof Error ? e.message : String(e));
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const toggle = (key: string) => {
    setSelected((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };

  const toggleAll = () => {
    if (!templates) return;
    setSelected((prev) =>
      prev.size === templates.length
        ? new Set()
        : new Set(templates.map((tpl) => tpl.key)),
    );
  };

  const createSelected = async () => {
    if (!templates || selected.size === 0 || creating) return;
    setCreating(true);
    setError(null);
    const created: Bot[] = [];
    try {
      for (const tpl of templates) {
        if (!selected.has(tpl.key)) continue;
        const bot = await createBot({
          name: tpl.name,
          description: tpl.description,
          system_prompt: tpl.system_prompt,
          avatar_emoji: "🤖",
          avatar_variant: tpl.avatar_variant,
          avatar_color: tpl.avatar_color,
          allowed_tools: tpl.allowed_tools,
          denied_tools: [],
          channel_bindings: [],
          skill_names: tpl.skill_names,
        });
        created.push(bot);
      }
      onDone(created);
    } catch (e) {
      setError(e instanceof Error ? e.message : t("templates.createFailed"));
      setCreating(false);
      if (created.length > 0) onDone(created);
    }
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4"
      onClick={onCancel}
      role="presentation"
    >
      <div
        className="flex max-h-[85vh] w-full max-w-[520px] flex-col rounded-[var(--radius-modal)] border border-[var(--border)] bg-[var(--surface)] shadow-[var(--shadow-float)]"
        onClick={(e) => e.stopPropagation()}
        role="dialog"
        aria-modal="true"
        aria-label={t("templates.title")}
      >
        <div className="flex items-center justify-between border-b border-[var(--border)] px-7 pt-6 pb-4">
          <div>
            <h2 className="text-base font-semibold text-[var(--text)]">
              {t("templates.title")}
            </h2>
            <p className="text-[13px] text-[var(--muted)]">
              {t("templates.subtitle")}
            </p>
          </div>
          <button
            type="button"
            onClick={onCancel}
            aria-label={t("common.close")}
            className="flex h-7 w-7 items-center justify-center rounded-lg text-[var(--muted)] hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        <div className="flex flex-1 flex-col gap-2 overflow-y-auto px-5 py-4">
          {loadError && (
            <p className="px-2 py-6 text-center text-sm text-[var(--danger)]">{loadError}</p>
          )}
          {!templates && !loadError && (
            <div className="flex items-center justify-center gap-2 px-2 py-10 text-sm text-[var(--muted)]">
              <Loader2 className="h-4 w-4 animate-spin" />
              {t("common.loading")}
            </div>
          )}
          {templates?.map((tpl) => {
            const checked = selected.has(tpl.key);
            // Same includes composition as the Marketplace cards:
            // real record counts only, each part omitted at zero,
            // the whole line omitted when both are zero.
            const includes = [
              ...(tpl.skill_names.length > 0
                ? [`${tpl.skill_names.length} ${t("templates.skills")}`]
                : []),
              ...(tpl.allowed_tools.length > 0
                ? [`${tpl.allowed_tools.length} ${t("templates.tools")}`]
                : []),
            ].join(" · ");
            return (
              <button
                key={tpl.key}
                type="button"
                role="checkbox"
                aria-checked={checked}
                onClick={() => toggle(tpl.key)}
                className={`flex w-full items-center gap-3 rounded-[var(--radius-card)] border border-[var(--border)] px-3 py-3 text-left transition-colors hover:bg-[var(--surface-2)] ${
                  checked ? "bg-[var(--surface-2)] ring-2 ring-[var(--accent)]" : ""
                }`}
              >
                <span
                  className={`flex h-5 w-5 shrink-0 items-center justify-center rounded-md border ${
                    checked
                      ? "border-[var(--accent)] bg-[var(--accent)] text-[var(--accent-fg)]"
                      : "border-[var(--border)] text-transparent"
                  }`}
                  aria-hidden="true"
                >
                  <Check className="h-3.5 w-3.5" />
                </span>
                <BotAvatar
                  botId={`template-${tpl.key}`}
                  avatarVariant={tpl.avatar_variant} color={tpl.avatar_color}
                  name={tpl.name}
                  size={40}
                  status="idle"
                  animated={false}
                />
                <span className="min-w-0 flex-1">
                  <span className="block truncate text-sm font-semibold text-[var(--text)]">
                    {tpl.name}
                  </span>
                  <span className="block truncate text-[13px] text-[var(--muted)]">
                    {tpl.description}
                  </span>
                  {includes && (
                    <span className="mt-0.5 block truncate text-xs text-[var(--muted)]">
                      {includes}
                    </span>
                  )}
                </span>
              </button>
            );
          })}
        </div>

        {error && (
          <p className="border-t border-[var(--border)] px-5 pt-2 text-[13px] text-[var(--danger)]">
            {error}
          </p>
        )}

        <div className="flex items-center justify-between border-t border-[var(--border)] px-7 py-4">
          <button
            type="button"
            onClick={toggleAll}
            disabled={!templates || creating}
            className="text-[13px] font-medium text-[var(--muted)] hover:text-[var(--text)] disabled:opacity-50"
          >
            {templates && selected.size === templates.length
              ? t("templates.deselectAll")
              : t("templates.selectAll")}
          </button>
          <div className="flex gap-2">
            <button
              type="button"
              onClick={onCancel}
              disabled={creating}
              className="rounded-full px-4 py-2 text-sm font-medium text-[var(--muted)] hover:bg-[var(--surface-2)] hover:text-[var(--text)] disabled:opacity-50"
            >
              {t("common.cancel")}
            </button>
            <button
              type="button"
              onClick={() => void createSelected()}
              disabled={selected.size === 0 || creating}
              className="flex h-10 items-center gap-2 rounded-full bg-[var(--accent)] px-5 text-sm font-semibold text-[var(--accent-fg)] disabled:opacity-40"
            >
              {creating && <Loader2 className="h-4 w-4 animate-spin" />}
              {t("templates.add")} ({selected.size})
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
