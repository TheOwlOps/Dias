/**
 * BotPanel — right-side info panel shown when chatting with a bot.
 *
 * Shows the bot's large avatar, name, description, allowed tools/skills
 * as chips, channel bindings. Inline editing directly in the panel —
 * no Settings modal trip needed.
 */
import { useEffect, useState } from "react";
import { X, Settings2, Wrench, Radio, Check, Share2, FolderOpen, Trash2 } from "lucide-react";
import type { Bot } from "../lib/types";
import { updateBot, API_BASE } from "../lib/api";
import { useLanguage } from "../lib/language";
import ShareTemplateDialog from "./ShareTemplateDialog";
import { BotAvatar } from "./BotAvatar";
import { AvatarPicker } from "./AvatarPicker";
import { BOT_AVATAR_COLORS, botColor } from "./BotAvatar";
import "./BotPanel.css";

export interface BotPanelProps {
  bot: Bot;
  onClose(): void;
  /** Called after the bot is updated — parent refreshes the roster. */
  onBotUpdated(bot: Bot): void;
}

function Chip({ label }: { label: string }) {
  return <span className="botpanel-chip">{label}</span>;
}


/**
 * Granted folders — the user's exception to the bot's machine jail
 * (NativeSandbox). The bot works inside its own machine workspace;
 * folders listed here are the only outside places its file/shell
 * tools may touch. Backed by GET/PUT /api/bots/{id}/machine-grants.
 */
function GrantedFolders({ botId }: { botId: string }) {
  const { t } = useLanguage();
  const [workspace, setWorkspace] = useState("");
  const [grants, setGrants] = useState<string[]>([]);
  const [path, setPath] = useState("");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);

  useEffect(() => {
    let live = true;
    fetch(`${API_BASE}/api/bots/${botId}/machine-grants`)
      .then((r) => r.json())
      .then((d) => {
        if (!live) return;
        setWorkspace(String(d.workspace ?? ""));
        setGrants(Array.isArray(d.grants) ? d.grants.map(String) : []);
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [botId]);

  const save = async (next: string[]) => {
    setBusy(true);
    setErr(null);
    try {
      const r = await fetch(`${API_BASE}/api/bots/${botId}/machine-grants`, {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ paths: next }),
      });
      const d = await r.json().catch(() => ({}));
      if (!r.ok) throw new Error(String((d as { error?: string }).error ?? `HTTP ${r.status}`));
      setGrants(Array.isArray(d.grants) ? d.grants.map(String) : []);
      setPath("");
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="botpanel-section">
      <h3 className="botpanel-section-title">
        <FolderOpen size={14} aria-hidden="true" />
        {t("bot.grants.title")}
      </h3>
      <p className="botpanel-note">{t("bot.grants.hint")}</p>
      {workspace && (
        <p className="botpanel-note">
          {t("bot.grants.workspace")}: <span className="botpanel-mono">{workspace}</span>
        </p>
      )}
      {grants.length === 0 ? (
        <p className="botpanel-note">{t("bot.grants.empty")}</p>
      ) : (
        <div className="botpanel-grants">
          {grants.map((g) => (
            <div key={g} className="botpanel-grant-row">
              <span className="botpanel-mono botpanel-grant-path">{g}</span>
              <button
                type="button"
                className="botpanel-grant-revoke"
                disabled={busy}
                onClick={() => void save(grants.filter((x) => x !== g))}
              >
                <Trash2 size={13} aria-hidden="true" />
                {t("bot.grants.revoke")}
              </button>
            </div>
          ))}
        </div>
      )}
      <div className="botpanel-grant-form">
        <input
          className="botpanel-input"
          value={path}
          onChange={(e) => setPath(e.target.value)}
          placeholder={t("bot.grants.placeholder")}
          disabled={busy}
          aria-label={t("bot.grants.title")}
        />
        <button
          type="button"
          className="botpanel-save-btn"
          disabled={busy || !path.trim()}
          onClick={() => void save([...grants, path.trim()])}
        >
          {t("bot.grants.add")}
        </button>
      </div>
      {err && (
        <p className="botpanel-error" role="alert">
          {err}
        </p>
      )}
    </div>
  );
}

export default function BotPanel({ bot, onClose, onBotUpdated }: BotPanelProps) {
  const { t } = useLanguage();
  const [editing, setEditing] = useState(false);
  const [name, setName] = useState(bot.name);
  const [description, setDescription] = useState(bot.description ?? "");
  const [systemPrompt, setSystemPrompt] = useState(bot.system_prompt ?? "");
  const [avatarVariant, setAvatarVariant] = useState<string | null>(bot.avatar_variant ?? null);
  const [avatarColor, setAvatarColor] = useState<string | null>(bot.avatar_color ?? null);
  const [providerId, setProviderId] = useState<string>(bot.provider_id ?? "");
  const [model, setModel] = useState<string>(bot.model ?? "");
  const [providers, setProviders] = useState<Array<{ id: string; name: string; models: string[]; saved_model?: string | null }>>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [shareOpen, setShareOpen] = useState(false);

  useEffect(() => {
    fetch(`${API_BASE}/api/providers`)
      .then((r) => (r.ok ? r.json() : null))
      .then((b) => { if (b?.providers) setProviders(b.providers); })
      .catch(() => {});
  }, []);

  const tools = bot.allowed_tools ?? [];
  const channels = bot.channel_bindings ?? [];

  const startEdit = () => {
    setName(bot.name);
    setDescription(bot.description ?? "");
    setSystemPrompt(bot.system_prompt ?? "");
    setAvatarVariant(bot.avatar_variant ?? null);
    setAvatarColor(bot.avatar_color ?? null);
    setProviderId(bot.provider_id ?? "");
    setModel(bot.model ?? "");
    setError(null);
    setEditing(true);
  };

  const saveEdit = async () => {
    if (!name.trim()) {
      setError(t("bot.nameEmpty"));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const updated = await updateBot(bot.id, {
        name: name.trim(),
        description: description.trim(),
        system_prompt: systemPrompt,
        avatar_emoji: bot.avatar_emoji ?? "",
        avatar_variant: avatarVariant,
        avatar_color: avatarColor,
        allowed_tools: bot.allowed_tools ?? [],
        denied_tools: bot.denied_tools ?? [],
        channel_bindings: bot.channel_bindings ?? [],
        provider_id: providerId || "",
        model: model.trim() || "",
      });
      setEditing(false);
      onBotUpdated(updated);
    } catch (e) {
      setError(e instanceof Error ? e.message : t("bot.saveFailed"));
    } finally {
      setBusy(false);
    }
  };

  return (
    <aside className="botpanel" aria-label={`${t("bot.panelAria")} ${bot.name}`}>
      <div className="botpanel-header">
        <span className="botpanel-title">{t("bot.title")}</span>
        <button
          type="button"
          className="botpanel-close"
          onClick={onClose}
          aria-label={t("bot.closePanel")}
        >
          <X size={16} />
        </button>
      </div>

      <div className="botpanel-hero">
        <BotAvatar
          botId={bot.id} avatarVariant={editing ? avatarVariant : bot.avatar_variant}
          name={bot.name}
          emoji={bot.avatar_emoji}
          size={76}
          status="online"
          color={editing ? (avatarColor ?? undefined) : (bot.avatar_color ?? undefined)}
        />
        {editing && (
          <div className="mt-3 w-full space-y-2">
            <div className="flex gap-2">
              <select
                value={providerId}
                onChange={(e) => { setProviderId(e.target.value); setModel(""); }}
                className="botpanel-input flex-1"
                disabled={busy}
                aria-label={t("bot.providerLabel")}
              >
                <option value="">{t("bot.useGlobalProvider")}</option>
                {providers.map((p) => (
                  <option key={p.id} value={p.id}>{p.name}</option>
                ))}
              </select>
              <input
                value={model}
                onChange={(e) => setModel(e.target.value)}
                className="botpanel-input flex-1 font-mono"
                placeholder={t("bot.modelPlaceholder")}
                disabled={busy || !providerId}
                aria-label={t("bot.modelLabel")}
                list={`bot-model-${bot.id}`}
              />
              <datalist id={`bot-model-${bot.id}`}>
                {(providers.find((p) => p.id === providerId)?.models ?? []).map((m) => (
                  <option key={m} value={m} />
                ))}
              </datalist>
            </div>
            <AvatarPicker
              botId={bot.id}
              value={avatarVariant}
              onChange={setAvatarVariant}
              size={40}
              color={botColor(bot.id, avatarColor)}
            />
            <div className="flex flex-wrap gap-2 pt-1">
              {BOT_AVATAR_COLORS.map((c) => (
                <button
                  key={c}
                  type="button"
                  onClick={() => setAvatarColor(c)}
                  className={`h-6 w-6 rounded-full transition-transform hover:scale-110 ${
                    botColor(bot.id, avatarColor) === c ? "ring-2 ring-white ring-offset-2 ring-offset-[var(--surface)]" : ""
                  }`}
                  style={{ backgroundColor: c }}
                  aria-label={c}
                />
              ))}
            </div>
          </div>
        )}
        {editing ? (
          <input
            value={name}
            onChange={(e) => setName(e.target.value)}
            className="botpanel-input"
            placeholder={t("bot.nameLabel")}
            disabled={busy}
            aria-label={t("bot.nameLabel")}
          />
        ) : (
          <h2 className="botpanel-name">{bot.name}</h2>
        )}
        {editing ? (
          <textarea
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            className="botpanel-textarea"
            placeholder={t("bot.descriptionPlaceholder")}
            rows={2}
            disabled={busy}
            aria-label={t("bot.descriptionLabel")}
          />
        ) : (
          bot.description?.trim() && (
            <p className="botpanel-desc">{bot.description}</p>
          )
        )}
      </div>

      {editing ? (
        <div className="botpanel-section">
          <h3 className="botpanel-section-title">{t("bot.systemPrompt")}</h3>
          <textarea
            value={systemPrompt}
            onChange={(e) => setSystemPrompt(e.target.value)}
            className="botpanel-textarea"
            placeholder={t("bot.systemPromptPlaceholder")}
            rows={6}
            disabled={busy}
            aria-label={t("bot.systemPrompt")}
          />
        </div>
      ) : (
        <>
          <div className="botpanel-section">
            <h3 className="botpanel-section-title">
              <Wrench size={14} aria-hidden="true" />
              {t("bot.allowedTools")}
            </h3>
            {tools.length === 0 ? (
              <p className="botpanel-note">{t("bot.allToolsAllowed")}</p>
            ) : (
              <div className="botpanel-chips" role="list" aria-label={t("bot.allowedTools")}>
                {tools.map((t) => (
                  <Chip key={t} label={t} />
                ))}
              </div>
            )}
          </div>

          {channels.length > 0 && (
            <div className="botpanel-section">
              <h3 className="botpanel-section-title">
                <Radio size={14} aria-hidden="true" />
                {t("bot.connectedChannels")}
              </h3>
              <div className="botpanel-chips" role="list" aria-label={t("bot.connectedChannels")}>
                {channels.map((c) => (
                  <Chip key={c} label={c} />
                ))}
              </div>
            </div>
          )}

          {bot.system_prompt?.trim() && (
            <div className="botpanel-section">
              <h3 className="botpanel-section-title">{t("bot.systemPrompt")}</h3>
              <p className="botpanel-prompt">{bot.system_prompt}</p>
            </div>
          )}
        </>
      )}

      <GrantedFolders botId={bot.id} />

      {error && (
        <p className="botpanel-error" role="alert">
          {error}
        </p>
      )}

      <div className="botpanel-footer">
        {editing ? (
          <>
            <button
              type="button"
              className="botpanel-edit-btn botpanel-save-btn"
              onClick={saveEdit}
              disabled={busy}
            >
              <Check size={15} aria-hidden="true" />
              {busy ? t("bot.saving") : t("providers.save")}
            </button>
            <button
              type="button"
              className="botpanel-edit-btn"
              onClick={() => setEditing(false)}
              disabled={busy}
            >
              {t("common.cancel")}
            </button>
          </>
        ) : (
          <div className="flex flex-col gap-2">
            <button
              type="button"
              className="botpanel-edit-btn"
              onClick={() => setShareOpen(true)}
            >
              <Share2 size={15} aria-hidden="true" />
              {t("marketplace.share.button")}
            </button>
            <button
              type="button"
              className="botpanel-edit-btn"
              onClick={startEdit}
            >
              <Settings2 size={15} aria-hidden="true" />
              {t("bot.edit")}
            </button>
          </div>
        )}
      </div>

      <ShareTemplateDialog
        bot={bot}
        open={shareOpen}
        onClose={() => setShareOpen(false)}
      />
    </aside>
  );
}
