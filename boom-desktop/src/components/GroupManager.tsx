/**
 * GroupManager — manage groups/channels registered in Boom.
 *
 * Reads GET /api/groups (backed by boom-core (Rust) groups storage),
 * and exposes per-group actions:
 *   - mute / unmute  -> POST /api/groups/mute   {channel, group_id, muted}
 *   - edit policy    -> POST /api/groups/policy  {channel, group_id, policy}
 *
 * All responses are validated at runtime (unknown + narrowing, same pattern
 * as lib/api.ts); malformed shapes throw instead of rendering garbage.
 */
import { useCallback, useEffect, useMemo, useState } from "react";
import {
  Bell,
  BellOff,
  RefreshCw,
  Search,
  ShieldCheck,
  Users,
  X,
} from "lucide-react";
import { API_BASE, apiAuthHeaders } from "../lib/api";
import { useLanguage } from "../lib/language";
import ChannelLogo, { CHANNEL_LABELS } from "./ChannelLogo";
import { EmptyState } from "./EmptyState";

const REFRESH_MS = 30_000;

/* ------------------------------------------------------------------ types */

/** Command policy attached to a group (see business/groups.py). */
export interface GroupPolicy {
  allowed_commands: string[];
  denied_commands: string[];
  require_approval: string[];
}

/** One group row from GET /api/groups. `muted` is derived from settings.muted. */
export interface Group {
  channel: string;
  group_id: string;
  name: string;
  member_count: number;
  message_count: number;
  muted: boolean;
  last_active: string | null;
  policy: GroupPolicy;
}

/* ------------------------------------------------------- runtime validation */

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null;
}

function reqString(v: unknown, field: string): string {
  if (typeof v !== "string") throw new Error(`malformed response: ${field} must be a string`);
  return v;
}

function reqNumber(v: unknown, field: string): number {
  if (typeof v !== "number" || Number.isNaN(v))
    throw new Error(`malformed response: ${field} must be a number`);
  return v;
}

function nullableString(v: unknown, field: string): string | null {
  return v === null || v === undefined ? null : reqString(v, field);
}

/** Lenient string-list parser: non-array or non-string entries are dropped. */
function stringList(v: unknown): string[] {
  if (!Array.isArray(v)) return [];
  return v.filter((x): x is string => typeof x === "string");
}

/** Policy is best-effort: missing/invalid keys fall back to empty lists. */
function parsePolicy(v: unknown): GroupPolicy {
  if (!isRecord(v)) return { allowed_commands: [], denied_commands: [], require_approval: [] };
  return {
    allowed_commands: stringList(v.allowed_commands),
    denied_commands: stringList(v.denied_commands),
    require_approval: stringList(v.require_approval),
  };
}

function parseGroup(v: unknown): Group {
  if (!isRecord(v)) throw new Error("malformed response: group entry");
  const settings = isRecord(v.settings) ? v.settings : {};
  return {
    channel: reqString(v.channel, "group.channel"),
    group_id: reqString(v.group_id, "group.group_id"),
    name: reqString(v.name, "group.name"),
    member_count: reqNumber(v.member_count, "group.member_count"),
    message_count: reqNumber(v.message_count, "group.message_count"),
    muted: settings.muted === true,
    last_active: nullableString(v.last_active, "group.last_active"),
    policy: parsePolicy(v.policy),
  };
}

function parseGroupList(v: unknown): Group[] {
  if (!isRecord(v) || !Array.isArray(v.groups))
    throw new Error("malformed response: /api/groups");
  return v.groups.map(parseGroup);
}

/** Server error convention: {"error": "..."} or {"ok": false, "error": "..."}. */
async function readErrorMessage(res: Response): Promise<string> {
  try {
    const body: unknown = (await res.json()) as unknown;
    if (isRecord(body) && typeof body.error === "string") return body.error;
    if (isRecord(body) && body.ok === false && typeof body.error === "string") return body.error;
  } catch {
    /* body was not JSON */
  }
  return `HTTP ${res.status} ${res.statusText}`.trim();
}

function throwIfNotOk(res: Response, body: unknown): void {
  if (isRecord(body) && body.ok === false) {
    throw new Error(typeof body.error === "string" ? body.error : "request failed");
  }
}

async function postJson(path: string, payload: unknown): Promise<unknown> {
  const res = await fetch(`${API_BASE}${path}`, {
    method: "POST",
    headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
    body: JSON.stringify(payload),
  });
  let body: unknown;
  try {
    body = (await res.json()) as unknown;
  } catch {
    throw new Error(`malformed response: ${path} did not return JSON`);
  }
  // NOTE: body already consumed above — extract the error from the parsed
  // JSON instead of re-reading the response (second read throws and hides
  // the real server message behind a generic "HTTP 404 Not Found").
  if (!res.ok) {
    const msg =
      isRecord(body) && typeof body.error === "string"
        ? body.error
        : `HTTP ${res.status} ${res.statusText}`.trim();
    throw new Error(msg);
  }
  throwIfNotOk(res, body);
  return body;
}

/* ------------------------------------------------------------------ API */

export async function getGroups(): Promise<Group[]> {
  const res = await fetch(`${API_BASE}/api/groups`, {
    headers: { ...(await apiAuthHeaders()) },
  });
  if (!res.ok) throw new Error(await readErrorMessage(res));
  let body: unknown;
  try {
    body = (await res.json()) as unknown;
  } catch {
    throw new Error("malformed response: /api/groups did not return JSON");
  }
  return parseGroupList(body);
}

export async function setGroupMuted(
  channel: string,
  group_id: string,
  muted: boolean,
): Promise<void> {
  await postJson("/api/groups/mute", { channel, group_id, muted });
}

export async function setGroupPolicy(
  channel: string,
  group_id: string,
  policy: GroupPolicy,
): Promise<void> {
  await postJson("/api/groups/policy", { channel, group_id, policy });
}

/* ------------------------------------------------------------------ icons */

/** Channel -> emoji, matching the backend channel adapters. */
const CHANNEL_EMOJI: Record<string, string> = {
  telegram: "📨",
  discord: "🎮",
  slack: "💬",
  zalo: "💙",
  line: "💚",
  whatsapp: "📞",
  messenger: "💭",
  feishu: "📘",
};

function channelEmoji(channel: string): string {
  return CHANNEL_EMOJI[channel.toLowerCase()] ?? "🏷️";
}

/**
 * Row icon for a group: the channel's official brand mark (same
 * ChannelLogo as the Channels cards) for known channels, the emoji
 * fallback for unknown ones. The emoji map above is still used where
 * only text can go (dialog heading prefix, <option> labels).
 */
function ChannelMark({ channel }: { channel: string }) {
  if (channel.toLowerCase() in CHANNEL_LABELS) {
    return <ChannelLogo channelId={channel.toLowerCase()} size={26} />;
  }
  return (
    <span className="text-2xl" aria-hidden>
      {channelEmoji(channel)}
    </span>
  );
}

/* --------------------------------------------------------------- sub views */

function ListSkeleton() {
  const { t } = useLanguage();
  return (
    <div aria-busy="true" aria-label={t("group.loadingGroups")} className="flex flex-col gap-2">
      {[0, 1, 2].map((i) => (
        <div key={i} className="skeleton-shimmer h-20 rounded-lg bg-[var(--surface-2)]" />
      ))}
    </div>
  );
}

function ErrorCard({ message, onRetry }: { message: string; onRetry: () => void }) {
  const { t } = useLanguage();
  return (
    <div
      role="alert"
      className="flex items-center justify-between gap-2 rounded-lg border border-[var(--border)] bg-[color-mix(in_srgb,var(--bg)_40%,transparent)] px-4 py-3 text-sm text-[var(--text)]"
    >
      <span className="truncate" title={message}>
        {message || t("group.backendUnreachable")}
      </span>
      <button
        type="button"
        onClick={onRetry}
        className="inline-flex shrink-0 cursor-pointer items-center gap-1.5 rounded-md border border-[var(--border)] bg-[var(--surface-2)] px-3 py-1.5 text-xs text-[var(--text)] hover:bg-[color-mix(in_srgb,var(--surface-2)_70%,var(--text))]"
      >
        <RefreshCw size={13} />
        {t("group.retry")}
      </button>
    </div>
  );
}

function StatusBadge({ muted }: { muted: boolean }) {
  const { t } = useLanguage();
  return (
    <span
      className={`inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-xs font-medium ${
        muted
          ? "bg-[color-mix(in_srgb,var(--muted)_15%,transparent)] text-[var(--text)]"
          : "bg-[color-mix(in_srgb,var(--muted)_15%,transparent)] text-[var(--text)]"
      }`}
    >
      <span
        className={`h-1.5 w-1.5 rounded-full ${muted ? "bg-[var(--muted)]" : "bg-[var(--muted)]"}`}
        aria-hidden
      />
      {muted ? t("group.muted") : t("group.active")}
    </span>
  );
}

function formatCount(n: number): string {
  return n >= 1000 ? `${(n / 1000).toFixed(1)}k` : `${n}`;
}

/* ------------------------------------------------------------ policy modal */

/** Policy editor modal: toggle allow/deny command chips, add new commands. */
function PolicyModal({ group, onClose, onSaved }: {
  group: Group;
  onClose: () => void;
  onSaved: (policy: GroupPolicy) => void;
}) {
  const { t } = useLanguage();
  const [allowed, setAllowed] = useState<string[]>(group.policy.allowed_commands);
  const [denied, setDenied] = useState<string[]>(group.policy.denied_commands);
  const [newAllowed, setNewAllowed] = useState("");
  const [newDenied, setNewDenied] = useState("");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // Close on Escape.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const removeFrom = (list: string[], cmd: string, set: (l: string[]) => void) =>
    set(list.filter((c) => c !== cmd));

  const addTo = (list: string[], raw: string, set: (l: string[]) => void, clear: () => void) => {
    const cmd = raw.trim().replace(/^\//, "").toLowerCase();
    if (!cmd || list.includes(cmd)) {
      clear();
      return;
    }
    set([...list, cmd]);
    clear();
  };

  const save = async () => {
    setSaving(true);
    setError(null);
    const policy: GroupPolicy = {
      allowed_commands: allowed,
      denied_commands: denied,
      // Preserve require_approval untouched — this editor only manages allow/deny.
      require_approval: group.policy.require_approval,
    };
    try {
      await setGroupPolicy(group.channel, group.group_id, policy);
      onSaved(policy);
      onClose();
    } catch (e) {
      setError(e instanceof Error ? e.message : t("group.savePolicyFailed"));
    } finally {
      setSaving(false);
    }
  };

  const chipRow = (
    label: string,
    list: string[],
    set: (l: string[]) => void,
    input: string,
    setInput: (s: string) => void,
    accent: string,
  ) => (
    <div>
      <div className="mb-1.5 text-xs font-medium uppercase tracking-wide text-[var(--muted)]">
        {label}
      </div>
      <div className="flex flex-wrap gap-1.5">
        {list.length === 0 && (
          <span className="text-xs text-[var(--muted)]">{t("group.none")}</span>
        )}
        {list.map((cmd) => (
          <button
            key={cmd}
            type="button"
            title={`${t("group.removeCommand")} /${cmd}`}
            onClick={() => removeFrom(list, cmd, set)}
            className={`group inline-flex cursor-pointer items-center gap-1 rounded-md border px-2 py-1 font-mono text-xs ${accent}`}
          >
            /{cmd}
            <X size={12} className="opacity-40 group-hover:opacity-100" />
          </button>
        ))}
      </div>
      <div className="mt-2 flex gap-1.5">
        <input
          value={input}
          onChange={(e) => setInput(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") addTo(list, input, set, () => setInput(""));
          }}
          placeholder={t("group.addCommandPlaceholder")}
          className="w-full rounded-md border border-[var(--border)] bg-[var(--bg)] px-2 py-1 font-mono text-xs text-[var(--text)] placeholder:text-[var(--muted)] focus:border-[var(--muted)] focus:outline-none"
        />
        <button
          type="button"
          onClick={() => addTo(list, input, set, () => setInput(""))}
          className="shrink-0 cursor-pointer rounded-md border border-[var(--border)] bg-[var(--surface-2)] px-2 py-1 text-xs text-[var(--text)] hover:bg-[color-mix(in_srgb,var(--surface-2)_70%,var(--text))]"
        >
          {t("group.add")}
        </button>
      </div>
    </div>
  );

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4"
      onClick={onClose}
      role="dialog"
      aria-modal="true"
      aria-label={`${t("group.policyFor")} ${group.name}`}
    >
      <div
        className="flex max-h-[80vh] w-full max-w-lg flex-col rounded-[var(--radius-modal)] bg-[var(--surface)] p-5"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="mb-1 flex items-start justify-between gap-3">
          <div>
            <h3 className="text-sm font-semibold text-[var(--text)]">
              {channelEmoji(group.channel)} {group.name}
            </h3>
            <p className="mt-0.5 font-mono text-xs text-[var(--muted)]">
              {group.channel} · {group.group_id}
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label={t("group.close")}
            className="cursor-pointer rounded-md p-1 text-[var(--muted)] hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
          >
            <X size={16} />
          </button>
        </div>

        <div className="mt-3 flex flex-1 flex-col gap-4 overflow-auto">
          {chipRow(
            t("group.allowedCommands"),
            allowed,
            setAllowed,
            newAllowed,
            setNewAllowed,
            "border-[var(--border)] bg-[color-mix(in_srgb,var(--bg)_50%,transparent)] text-[var(--text)] hover:border-[var(--border)]",
          )}
          {chipRow(
            t("group.deniedCommands"),
            denied,
            setDenied,
            newDenied,
            setNewDenied,
            "border-[var(--border)] bg-[color-mix(in_srgb,var(--bg)_50%,transparent)] text-[var(--text)] hover:border-[var(--border)]",
          )}
          <p className="text-xs leading-relaxed text-[var(--muted)]">
            {t("group.policyHelp")}
          </p>
          {error && (
            <div role="alert" className="rounded-md bg-[color-mix(in_srgb,var(--bg)_50%,transparent)] px-3 py-2 text-xs text-[var(--text)]">
              {error}
            </div>
          )}
        </div>

        <div className="mt-4 flex justify-end gap-2">
          <button
            type="button"
            onClick={onClose}
            className="cursor-pointer rounded-md border border-[var(--border)] px-3 py-1.5 text-sm text-[var(--text)] hover:bg-[var(--surface-2)]"
          >
            {t("group.cancel")}
          </button>
          <button
            type="button"
            onClick={save}
            disabled={saving}
            className="cursor-pointer rounded-md bg-[var(--accent)] px-3 py-1.5 text-sm font-medium text-[var(--bg)] disabled:cursor-not-allowed disabled:opacity-50"
          >
            {saving ? t("group.saving") : t("group.savePolicy")}
          </button>
        </div>
      </div>
    </div>
  );
}

/* ------------------------------------------------------------------ main */

export default function GroupManager() {
  const { t } = useLanguage();
  const [groups, setGroups] = useState<Group[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [channelFilter, setChannelFilter] = useState("all");
  const [policyGroup, setPolicyGroup] = useState<Group | null>(null);
  const [pendingMute, setPendingMute] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);

  const keyOf = (g: Group) => `${g.channel}:${g.group_id}`;

  const load = useCallback(async () => {
    try {
      const list = await getGroups();
      setGroups(list);
      setLoadError(null);
    } catch (e) {
      setLoadError(e instanceof Error ? e.message : t("group.loadGroupsFailed"));
    }
  }, [t]);

  useEffect(() => {
    load();
    const id = setInterval(load, REFRESH_MS);
    return () => clearInterval(id);
  }, [load]);

  const channels = useMemo(() => {
    const set = new Set<string>();
    for (const g of groups ?? []) set.add(g.channel);
    return [...set].sort();
  }, [groups]);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    return (groups ?? []).filter((g) => {
      if (channelFilter !== "all" && g.channel !== channelFilter) return false;
      if (!q) return true;
      return (
        g.name.toLowerCase().includes(q) || g.group_id.toLowerCase().includes(q)
      );
    });
  }, [groups, query, channelFilter]);

  const toggleMute = async (g: Group) => {
    const key = keyOf(g);
    setPendingMute(key);
    setActionError(null);
    try {
      await setGroupMuted(g.channel, g.group_id, !g.muted);
      setGroups((prev) =>
        prev?.map((x) => (keyOf(x) === key ? { ...x, muted: !g.muted } : x)) ?? prev,
      );
    } catch (e) {
      setActionError(e instanceof Error ? e.message : t("group.muteFailed"));
    } finally {
      setPendingMute(null);
    }
  };

  const onPolicySaved = (g: Group, policy: GroupPolicy) => {
    const key = keyOf(g);
    setGroups((prev) =>
      prev?.map((x) => (keyOf(x) === key ? { ...x, policy } : x)) ?? prev,
    );
  };

  /* ------------------------------------------------------------ states */

  if (groups === null) {
    if (loadError) return <ErrorCard message={loadError} onRetry={load} />;
    return <ListSkeleton />;
  }

  return (
    <div className="flex flex-col gap-3">
      {/* Header: search + channel filter + refresh */}
      <div className="flex flex-wrap items-center gap-2">
        <h2 className="mr-auto text-base font-semibold text-[var(--text)]">
          {t("group.groupsTitle")}{" "}
          <span className="ml-1 rounded-full bg-[var(--surface-2)] px-2 py-0.5 text-xs font-normal text-[var(--muted)]">
            {filtered.length}
          </span>
        </h2>
        <div className="relative">
          <Search
            size={14}
            className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-[var(--muted)]"
          />
          <input
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder={t("group.searchPlaceholder")}
            aria-label={t("group.searchGroups")}
            className="w-52 rounded-md border border-[var(--border)] bg-[var(--surface)] py-1.5 pl-8 pr-2 text-sm text-[var(--text)] placeholder:text-[var(--muted)] focus:border-[var(--muted)] focus:outline-none"
          />
        </div>
        <select
          value={channelFilter}
          onChange={(e) => setChannelFilter(e.target.value)}
          aria-label={t("group.filterByChannel")}
          className="cursor-pointer rounded-md border border-[var(--border)] bg-[var(--surface)] px-2 py-1.5 text-sm text-[var(--text)] focus:border-[var(--muted)] focus:outline-none"
        >
          <option value="all">{t("group.allChannels")}</option>
          {channels.map((c) => (
            <option key={c} value={c}>
              {channelEmoji(c)} {c}
            </option>
          ))}
        </select>
        <button
          type="button"
          onClick={load}
          title={t("group.refresh")}
          aria-label={t("group.refreshGroups")}
          className="cursor-pointer rounded-md border border-[var(--border)] bg-[var(--surface)] p-1.5 text-[var(--muted)] hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
        >
          <RefreshCw size={14} />
        </button>
      </div>

      {actionError && (
        <div
          role="alert"
          className="rounded-md bg-[color-mix(in_srgb,var(--bg)_50%,transparent)] px-3 py-2 text-xs text-[var(--text)]"
        >
          {actionError}
        </div>
      )}

      {loadError && groups.length > 0 && (
        <div className="rounded-md border border-[var(--border)] px-3 py-2 text-xs text-[var(--muted)]">
          {t("group.cachedDataNotice")} {loadError}
        </div>
      )}

      {/* Body */}
      {groups.length === 0 ? (
        <EmptyState
          icon={Users}
          title={t("group.noGroupsTitle")}
          hint={t("group.noGroupsHint")}
        />
      ) : filtered.length === 0 ? (
        <EmptyState
          icon={Search}
          title={t("group.noMatchTitle")}
          hint={t("group.noMatchHint")}
        />
      ) : (
        <div className="flex flex-col gap-2" role="list" aria-label={t("group.groupsTitle")}>
          {filtered.map((g) => {
            const key = keyOf(g);
            const muting = pendingMute === key;
            return (
              <div
                key={key}
                role="listitem"
                className="flex items-center gap-3 rounded-lg border border-[var(--border)] bg-[var(--surface)] px-4 py-3"
              >
                <span aria-hidden title={g.channel} className="flex shrink-0 items-center">
                  <ChannelMark channel={g.channel} />
                </span>
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="truncate text-sm font-medium text-[var(--text)]">
                      {g.name}
                    </span>
                    <StatusBadge muted={g.muted} />
                  </div>
                  <div className="mt-0.5 truncate font-mono text-xs text-[var(--muted)]">
                    {g.channel} · {g.group_id}
                  </div>
                  <div className="mt-1 flex flex-wrap gap-x-3 gap-y-0.5 text-xs text-[var(--muted)]">
                    <span title={t("group.members")}>{formatCount(g.member_count)} {t("group.members")}</span>
                    <span title={t("group.messages")}>{formatCount(g.message_count)} {t("group.messages")}</span>
                    {g.policy.denied_commands.length > 0 && (
                      <span className="text-[color-mix(in_srgb,var(--muted)_80%,transparent)]">
                        {g.policy.denied_commands.length} {t("group.denied")}
                      </span>
                    )}
                    {g.last_active && <span>{t("group.lastActive")} {g.last_active}</span>}
                  </div>
                </div>
                <div className="flex shrink-0 items-center gap-1.5">
                  <button
                    type="button"
                    onClick={() => setPolicyGroup(g)}
                    title={t("group.policyButtonTitle")}
                    className="inline-flex cursor-pointer items-center gap-1.5 rounded-md border border-[var(--border)] bg-[var(--surface-2)] px-2.5 py-1.5 text-xs text-[var(--text)] hover:bg-[color-mix(in_srgb,var(--surface-2)_70%,var(--text))]"
                  >
                    <ShieldCheck size={13} />
                    {t("group.policy")}
                  </button>
                  <button
                    type="button"
                    onClick={() => toggleMute(g)}
                    disabled={muting}
                    title={g.muted ? t("group.unmuteGroup") : t("group.muteGroup")}
                    className={`inline-flex cursor-pointer items-center gap-1.5 rounded-md border px-2.5 py-1.5 text-xs disabled:cursor-not-allowed disabled:opacity-50 ${
                      g.muted
                        ? "border-[var(--border)] bg-[color-mix(in_srgb,var(--bg)_40%,transparent)] text-[var(--text)] hover:bg-[color-mix(in_srgb,var(--bg)_70%,transparent)]"
                        : "border-[var(--border)] bg-[color-mix(in_srgb,var(--bg)_40%,transparent)] text-[var(--text)] hover:bg-[color-mix(in_srgb,var(--bg)_70%,transparent)]"
                    }`}
                  >
                    {g.muted ? <Bell size={13} /> : <BellOff size={13} />}
                    {muting ? "…" : g.muted ? t("group.unmute") : t("group.mute")}
                  </button>
                </div>
              </div>
            );
          })}
        </div>
      )}

      {policyGroup && (
        <PolicyModal
          group={policyGroup}
          onClose={() => setPolicyGroup(null)}
          onSaved={(policy) => onPolicySaved(policyGroup, policy)}
        />
      )}
    </div>
  );
}
