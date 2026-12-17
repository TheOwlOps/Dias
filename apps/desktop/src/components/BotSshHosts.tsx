/**
 * BotSshHosts — the BotPanel "SSH hosts" dialog body: which host-book
 * entries this bot may use. A bot can only run `ssh_exec` /
 * `ssh_upload` / `ssh_download` against hosts checked here (enforced
 * in the core, `crate::ssh::authorize_host`); the credentials
 * themselves never appear — only labels and addresses.
 *
 * Saves through the normal bot update (the `ssh_host_ids` field),
 * mirroring how BotAllowedSenders saves the admission allowlist.
 */

import { useEffect, useState } from "react";
import { Check } from "lucide-react";
import { useLanguage } from "../lib/language";
import { listSshHosts, updateBot } from "../lib/api";
import type { Bot, SshHost } from "../lib/types";
import { buildBotEditDraft } from "./BotPanel";
import { SshLogo } from "./BrandLogo";

export function BotSshHosts({
  bot,
  onBotUpdated,
}: {
  bot: Bot;
  onBotUpdated: (bot: Bot) => void;
}) {
  const { t } = useLanguage();
  const [hosts, setHosts] = useState<SshHost[] | null>(null);
  const [selected, setSelected] = useState<string[]>(bot.ssh_host_ids ?? []);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState(false);

  useEffect(() => {
    let alive = true;
    listSshHosts()
      .then((hs) => {
        if (alive) setHosts(hs);
      })
      .catch((e) => {
        if (alive) setError(e instanceof Error ? e.message : String(e));
      });
    return () => {
      alive = false;
    };
  }, []);

  const toggle = (id: string) => {
    setSaved(false);
    setSelected((sel) =>
      sel.includes(id) ? sel.filter((x) => x !== id) : [...sel, id],
    );
  };

  const save = async () => {
    setBusy(true);
    setError(null);
    try {
      const draft = buildBotEditDraft(bot, {
        name: bot.name,
        description: bot.description ?? "",
        systemPrompt: bot.system_prompt ?? "",
        providerId: bot.provider_id ?? "",
        model: bot.model ?? "",
        avatarVariant: bot.avatar_variant ?? null,
      });
      draft.ssh_host_ids = selected;
      const updated = await updateBot(bot.id, draft);
      onBotUpdated(updated);
      setSaved(true);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="botpanel-section">
      <h3 className="botpanel-section-title">{t("botPanel.ssh.title")}</h3>
      <p className="botpanel-note">{t("botPanel.ssh.hint")}</p>
      {error && (
        <p className="botpanel-error" role="alert">
          {error}
        </p>
      )}
      {hosts === null ? (
        <p className="botpanel-note">{t("mcp.catalog.loading")}</p>
      ) : hosts.length === 0 ? (
        <p className="botpanel-note">{t("botPanel.ssh.empty")}</p>
      ) : (
        <ul className="mt-1 space-y-1">
          {hosts.map((host) => {
            const checked = selected.includes(host.id);
            return (
              <li key={host.id}>
                <button
                  type="button"
                  onClick={() => toggle(host.id)}
                  aria-pressed={checked}
                  className="flex w-full items-center gap-2.5 rounded-lg px-2 py-2 text-left transition hover:bg-[var(--surface-2)]"
                >
                  <span
                    className={`flex h-5 w-5 flex-none items-center justify-center rounded-md border ${
                      checked
                        ? "border-transparent bg-[var(--accent)] text-[var(--accent-fg)]"
                        : "border-[var(--border)] text-transparent"
                    }`}
                    aria-hidden="true"
                  >
                    <Check size={13} />
                  </span>
                  <SshLogo size={15} className="flex-none text-[var(--muted)]" />
                  <span className="min-w-0 flex-1">
                    <span className="block truncate text-sm text-[var(--text)]">
                      {host.label}
                      {!host.enabled && (
                        <span className="text-[var(--muted)]"> · {t("botPanel.ssh.disabledSuffix")}</span>
                      )}
                    </span>
                    <span className="block truncate font-mono text-[11px] text-[var(--muted)]">
                      {host.username}@{host.hostname}:{host.port}
                    </span>
                  </span>
                </button>
              </li>
            );
          })}
        </ul>
      )}
      <div className="mt-3 flex items-center gap-2">
        <button
          type="button"
          className="botpanel-edit-btn botpanel-save-btn"
          onClick={() => void save()}
          disabled={busy || hosts === null}
        >
          <Check size={15} aria-hidden="true" />
          {busy ? t("bot.saving") : t("providers.save")}
        </button>
        {saved && (
          <span className="text-[12px] text-[var(--muted)]">{t("botPanel.ssh.saved")}</span>
        )}
      </div>
    </div>
  );
}
