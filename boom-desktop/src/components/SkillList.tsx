import { useCallback, useEffect, useState } from "react";
import { API_BASE } from "../lib/api";
import { useLanguage } from "../lib/language";

interface Skill {
  name: string;
  description: string;
  version?: string;
  author?: string;
  /** Relative path within the repo, e.g. skills/code-review/SKILL.md */
  path: string;
}

interface StagedSkill {
  name: string;
  source: string;
  commit_sha: string | null;
  staged_at: number;
  scan_verdict: "clean" | "warning" | "dangerous";
  scan_findings: string[];
}

interface RegistrySkill {
  name: string;
  description: string;
  version: string;
  author: string;
  source_url: string;
  installs: number;
  rating: number | null;
  rating_count: number;
  published_at: number;
}

/** Validate the raw shape of a skill returned from the API. */
function isSkill(v: unknown): v is Skill {
  if (typeof v !== "object" || v === null) return false;
  const o = v as Record<string, unknown>;
  return typeof o.name === "string" && typeof o.description === "string";
}

function isStaged(v: unknown): v is StagedSkill {
  if (typeof v !== "object" || v === null) return false;
  const o = v as Record<string, unknown>;
  return typeof o.name === "string" && typeof o.scan_verdict === "string";
}

function isRegistrySkill(v: unknown): v is RegistrySkill {
  if (typeof v !== "object" || v === null) return false;
  const o = v as Record<string, unknown>;
  return typeof o.name === "string" && typeof o.source_url === "string";
}

async function apiGet<T>(path: string, validate: (v: unknown) => v is T): Promise<T[]> {
  const res = await fetch(`${API_BASE}${path}`);
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  const body: unknown = await res.json();
  const arr = Array.isArray(body) ? body : (body as { skills?: unknown }).skills;
  if (!Array.isArray(arr) || !arr.every(validate)) throw new Error("unexpected shape");
  return arr;
}

async function apiPost(path: string, body: unknown): Promise<Record<string, unknown>> {
  const res = await fetch(`${API_BASE}${path}`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  const data: unknown = await res.json().catch(() => ({}));
  if (!res.ok) {
    const msg =
      typeof data === "object" && data !== null && "message" in data
        ? String((data as Record<string, unknown>).message)
        : `HTTP ${res.status}`;
    throw new Error(msg);
  }
  return (data as Record<string, unknown>) ?? {};
}

/** SKILL.md viewer modal. */
function ReadmeModal({ skill, onClose }: { skill: Skill; onClose(): void }) {
  const { t } = useLanguage();
  const [content, setContent] = useState<string>(t("common.loading"));

  useEffect(() => {
    let cancelled = false;
    fetch(`${API_BASE}/api/skills/${encodeURIComponent(skill.name)}/readme`)
      .then(async (res) => {
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        const body: unknown = await res.json();
        const text = (body as { content?: unknown }).content;
        if (!cancelled) setContent(typeof text === "string" ? text : t("skills.noContent"));
      })
      .catch(() => {
        if (!cancelled)
          setContent(`${t("skills.noReadmeApi")}\n\n${t("skills.openInRepo")} ${skill.path}\n\n${skill.description}`);
      });
    return () => {
      cancelled = true;
    };
  }, [skill, t]);

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/60" onClick={onClose}>
      <div
        className="flex max-h-[80vh] w-full max-w-2xl flex-col rounded-lg bg-[var(--surface)] p-5"
        onClick={(e) => e.stopPropagation()}
      >
        <h3 className="mb-3 font-mono text-sm font-semibold text-[var(--text)]">SKILL.md — {skill.name}</h3>
        <pre className="flex-1 overflow-auto rounded bg-[var(--bg)] p-3 font-mono text-xs text-[var(--text)]">
          {content}
        </pre>
        <div className="mt-3 flex justify-end">
          <button
            onClick={onClose}
            className="rounded border border-[var(--border)] px-3 py-1.5 text-sm text-[var(--text)]"
          >
            {t("common.close")}
          </button>
        </div>
      </div>
    </div>
  );
}

function VerdictBadge({ verdict }: { verdict: StagedSkill["scan_verdict"] }) {
  const { t } = useLanguage();
  const styles: Record<StagedSkill["scan_verdict"], string> = {
    clean: "border-green-500/40 bg-green-500/10 text-green-400",
    warning: "border-yellow-500/40 bg-yellow-500/10 text-yellow-400",
    dangerous: "border-red-500/40 bg-red-500/10 text-red-400",
  };
  const labels: Record<StagedSkill["scan_verdict"], string> = {
    clean: t("skills.scanClean"),
    warning: t("skills.scanWarning"),
    dangerous: t("skills.scanDangerous"),
  };
  return (
    <span className={`rounded-full border px-2 py-0.5 text-xs font-medium ${styles[verdict]}`}>
      {labels[verdict]}
    </span>
  );
}

/** Approval dialog: shows the security scan before the user approves. */
function ApprovalDialog({ staged, onDone }: { staged: StagedSkill; onDone(): void }) {
  const { t } = useLanguage();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  const act = async (kind: "approve" | "reject") => {
    setBusy(true);
    setError("");
    try {
      await apiPost(`/api/skills/staging/${encodeURIComponent(staged.name)}/${kind}`, {});
      onDone();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/60" onClick={onDone}>
      <div
        className="flex max-h-[80vh] w-full max-w-lg flex-col rounded-lg bg-[var(--surface)] p-5"
        onClick={(e) => e.stopPropagation()}
      >
        <h3 className="mb-1 text-base font-semibold text-[var(--text)]">{t("skills.confirmInstallTitle")}</h3>
        <p className="mb-3 font-mono text-sm text-[var(--muted)]">{staged.name}</p>
        <p className="mb-3 text-sm text-[var(--muted)]">{t("skills.needsApproval")}</p>

        <div className="mb-2 flex items-center gap-2">
          <span className="text-sm text-[var(--muted)]">{t("skills.scanVerdict")}:</span>
          <VerdictBadge verdict={staged.scan_verdict} />
        </div>
        {staged.scan_findings.length > 0 && (
          <div className="mb-3 max-h-40 overflow-auto rounded bg-[var(--bg)] p-2.5">
            <p className="mb-1 text-xs font-medium text-[var(--muted)]">{t("skills.scanFindings")}:</p>
            <ul className="list-disc pl-5 text-xs text-[var(--text)]">
              {staged.scan_findings.map((f, i) => (
                <li key={i}>{f}</li>
              ))}
            </ul>
          </div>
        )}
        <p className="mb-3 text-xs italic text-[var(--muted)]">{t("skills.scanHeuristicNote")}</p>
        <p className="mb-4 break-all font-mono text-xs text-[var(--muted)]">{staged.source}</p>

        {error && <p className="mb-3 text-sm text-red-400">{error}</p>}
        <div className="flex justify-end gap-2">
          <button
            disabled={busy}
            onClick={() => act("reject")}
            className="rounded border border-[var(--border)] px-3 py-1.5 text-sm text-[var(--text)] disabled:opacity-50"
          >
            {t("skills.reject")}
          </button>
          <button
            disabled={busy || staged.scan_verdict === "dangerous"}
            onClick={() => act("approve")}
            className="rounded bg-[var(--accent)] px-3 py-1.5 text-sm font-medium text-white disabled:opacity-50"
            title={staged.scan_verdict === "dangerous" ? t("skills.scanDangerous") : undefined}
          >
            {t("skills.approve")}
          </button>
        </div>
      </div>
    </div>
  );
}

/** Publish dialog: share an installed skill to the open registry. */
function PublishDialog({ skill, onDone }: { skill: Skill; onDone(): void }) {
  const { t } = useLanguage();
  const [author, setAuthor] = useState("");
  const [sourceUrl, setSourceUrl] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  const submit = async () => {
    setBusy(true);
    setError("");
    try {
      await apiPost("/api/skills/registry/publish", {
        name: skill.name,
        author,
        source_url: sourceUrl,
      });
      onDone();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/60" onClick={onDone}>
      <div
        className="w-full max-w-md rounded-lg bg-[var(--surface)] p-5"
        onClick={(e) => e.stopPropagation()}
      >
        <h3 className="mb-3 text-base font-semibold text-[var(--text)]">
          {t("skills.publishTitle")} — <code className="font-mono text-sm">{skill.name}</code>
        </h3>
        <input
          value={author}
          onChange={(e) => setAuthor(e.target.value)}
          placeholder={t("skills.authorPlaceholder")}
          className="mb-2 w-full rounded border border-[var(--border)] bg-[var(--bg)] px-3 py-2 text-sm text-[var(--text)]"
        />
        <input
          value={sourceUrl}
          onChange={(e) => setSourceUrl(e.target.value)}
          placeholder={t("skills.sourceUrlPlaceholder")}
          className="mb-3 w-full rounded border border-[var(--border)] bg-[var(--bg)] px-3 py-2 font-mono text-sm text-[var(--text)]"
        />
        {error && <p className="mb-3 text-sm text-red-400">{error}</p>}
        <div className="flex justify-end gap-2">
          <button
            onClick={onDone}
            className="rounded border border-[var(--border)] px-3 py-1.5 text-sm text-[var(--text)]"
          >
            {t("common.close")}
          </button>
          <button
            disabled={busy || !author.trim() || !sourceUrl.trim()}
            onClick={submit}
            className="rounded bg-[var(--accent)] px-3 py-1.5 text-sm font-medium text-white disabled:opacity-50"
          >
            {t("skills.publish")}
          </button>
        </div>
      </div>
    </div>
  );
}

type Tab = "installed" | "staging" | "discover";

export default function SkillList() {
  const { t } = useLanguage();
  const [tab, setTab] = useState<Tab>("installed");
  const [skills, setSkills] = useState<Skill[]>([]);
  const [staged, setStaged] = useState<StagedSkill[]>([]);
  const [registry, setRegistry] = useState<RegistrySkill[]>([]);
  const [viewing, setViewing] = useState<Skill | null>(null);
  const [approving, setApproving] = useState<StagedSkill | null>(null);
  const [publishing, setPublishing] = useState<Skill | null>(null);
  const [query, setQuery] = useState("");
  const [source, setSource] = useState("");
  const [installing, setInstalling] = useState(false);
  const [notice, setNotice] = useState("");

  const refresh = useCallback(async () => {
    try {
      setSkills(await apiGet("/api/skills", isSkill));
    } catch {
      /* backend unavailable — leave empty */
    }
    try {
      setStaged(await apiGet("/api/skills/staging", isStaged));
    } catch {
      /* ignore */
    }
  }, []);

  const searchRegistry = useCallback(async (q: string) => {
    try {
      setRegistry(await apiGet(`/api/skills/registry?q=${encodeURIComponent(q)}`, isRegistrySkill));
    } catch {
      setRegistry([]);
    }
  }, []);

  useEffect(() => {
    refresh();
  }, [refresh]);

  useEffect(() => {
    if (tab === "discover") searchRegistry(query);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tab]);

  const doSearch = () => searchRegistry(query);

  const installFromSource = async (src: string) => {
    if (!src.trim() || installing) return;
    setInstalling(true);
    setNotice("");
    try {
      const data = await apiPost("/api/skills/install", { source: src.trim() });
      setNotice(t("skills.stagedOk"));
      await refresh();
      const name = typeof data.name === "string" ? data.name : "";
      const item = (await apiGet("/api/skills/staging", isStaged)).find((s) => s.name === name);
      if (item) setApproving(item);
      setSource("");
    } catch (e) {
      setNotice(e instanceof Error ? e.message : String(e));
    } finally {
      setInstalling(false);
    }
  };

  const tabs: { id: Tab; label: string; badge?: number }[] = [
    { id: "installed", label: t("skills.tabsInstalled") },
    { id: "staging", label: t("skills.tabsStaging"), badge: staged.length || undefined },
    { id: "discover", label: t("skills.tabsDiscover") },
  ];

  return (
    <div>
      <div className="mb-4 flex gap-1 border-b border-[var(--border)]">
        {tabs.map((tb) => (
          <button
            key={tb.id}
            onClick={() => setTab(tb.id)}
            className={`relative px-3 py-2 text-sm ${
              tab === tb.id
                ? "font-medium text-[var(--text)]"
                : "text-[var(--muted)] hover:text-[var(--text)]"
            }`}
          >
            {tb.label}
            {tb.badge ? (
              <span className="ml-1.5 rounded-full bg-[var(--accent)] px-1.5 text-xs text-white">
                {tb.badge}
              </span>
            ) : null}
            {tab === tb.id && (
              <span className="absolute inset-x-2 -bottom-px h-0.5 rounded bg-[var(--accent)]" />
            )}
          </button>
        ))}
      </div>

      {notice && (
        <p className="mb-3 rounded border border-[var(--border)] bg-[var(--bg)] px-3 py-2 text-sm text-[var(--text)]">
          {notice}
        </p>
      )}

      {tab === "installed" && (
        <ul className="grid gap-3 sm:grid-cols-2">
          {skills.map((s) => (
            <li key={s.name} className="rounded-lg border border-[var(--border)] bg-[var(--bg)] p-3">
              <div className="mb-1 flex items-center justify-between gap-2">
                <code className="font-mono text-sm font-semibold text-[var(--text)]">{s.name}</code>
                <div className="flex gap-1.5">
                  <button
                    onClick={() => setViewing(s)}
                    className="rounded border border-[var(--border)] px-2.5 py-1 text-xs text-[var(--text)] hover:bg-[var(--surface-2)]"
                  >
                    {t("skills.viewSkillMd")}
                  </button>
                  <button
                    onClick={() => setPublishing(s)}
                    className="rounded border border-[var(--border)] px-2.5 py-1 text-xs text-[var(--text)] hover:bg-[var(--surface-2)]"
                  >
                    {t("skills.publish")}
                  </button>
                </div>
              </div>
              <p className="text-sm text-[var(--muted)]">{s.description}</p>
              {(s.version || s.author) && (
                <p className="mt-1 font-mono text-xs text-[var(--muted)]">
                  {s.version ? `v${s.version}` : ""}
                  {s.version && s.author ? " · " : ""}
                  {s.author ? `${t("skills.by")} ${s.author}` : ""}
                </p>
              )}
            </li>
          ))}
        </ul>
      )}

      {tab === "staging" && (
        <div>
          {staged.length === 0 ? (
            <p className="text-sm text-[var(--muted)]">{t("skills.stagingEmpty")}</p>
          ) : (
            <ul className="grid gap-3 sm:grid-cols-2">
              {staged.map((s) => (
                <li key={s.name} className="rounded-lg border border-[var(--border)] bg-[var(--bg)] p-3">
                  <div className="mb-1 flex items-center justify-between gap-2">
                    <code className="font-mono text-sm font-semibold text-[var(--text)]">{s.name}</code>
                    <VerdictBadge verdict={s.scan_verdict} />
                  </div>
                  <p className="mb-2 break-all font-mono text-xs text-[var(--muted)]">{s.source}</p>
                  <button
                    onClick={() => setApproving(s)}
                    className="rounded border border-[var(--border)] px-2.5 py-1 text-xs text-[var(--text)] hover:bg-[var(--surface-2)]"
                  >
                    {t("skills.confirmInstallTitle")}
                  </button>
                </li>
              ))}
            </ul>
          )}
        </div>
      )}

      {tab === "discover" && (
        <div>
          <div className="mb-3 flex gap-2">
            <input
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              onKeyDown={(e) => e.key === "Enter" && doSearch()}
              placeholder={t("skills.searchPlaceholder")}
              className="flex-1 rounded border border-[var(--border)] bg-[var(--bg)] px-3 py-2 text-sm text-[var(--text)]"
            />
            <button
              onClick={doSearch}
              className="rounded bg-[var(--accent)] px-3 py-2 text-sm font-medium text-white"
            >
              {t("common.search")}
            </button>
          </div>
          <div className="mb-4 flex gap-2">
            <input
              value={source}
              onChange={(e) => setSource(e.target.value)}
              onKeyDown={(e) => e.key === "Enter" && installFromSource(source)}
              placeholder={t("skills.sourcePlaceholder")}
              className="flex-1 rounded border border-[var(--border)] bg-[var(--bg)] px-3 py-2 font-mono text-sm text-[var(--text)]"
            />
            <button
              onClick={() => installFromSource(source)}
              disabled={installing || !source.trim()}
              className="rounded border border-[var(--border)] px-3 py-2 text-sm text-[var(--text)] disabled:opacity-50"
            >
              {installing ? t("skills.installing") : t("skills.installFromSource")}
            </button>
          </div>
          {registry.length === 0 ? (
            <p className="text-sm text-[var(--muted)]">{t("skills.noResults")}</p>
          ) : (
            <ul className="grid gap-3 sm:grid-cols-2">
              {registry.map((r) => (
                <li key={r.name} className="rounded-lg border border-[var(--border)] bg-[var(--bg)] p-3">
                  <div className="mb-1 flex items-center justify-between gap-2">
                    <code className="font-mono text-sm font-semibold text-[var(--text)]">{r.name}</code>
                    <button
                      onClick={() => installFromSource(r.name)}
                      disabled={installing}
                      className="rounded bg-[var(--accent)] px-2.5 py-1 text-xs font-medium text-white disabled:opacity-50"
                    >
                      {t("skills.install")}
                    </button>
                  </div>
                  <p className="mb-1 text-sm text-[var(--muted)]">{r.description}</p>
                  <p className="font-mono text-xs text-[var(--muted)]">
                    {t("skills.by")} {r.author || "—"} · {r.installs} {t("skills.installs")}
                    {r.rating !== null && ` · ★ ${r.rating.toFixed(1)} (${r.rating_count})`}
                  </p>
                </li>
              ))}
            </ul>
          )}
        </div>
      )}

      {viewing && <ReadmeModal skill={viewing} onClose={() => setViewing(null)} />}
      {approving && (
        <ApprovalDialog
          staged={approving}
          onDone={() => {
            setApproving(null);
            refresh();
          }}
        />
      )}
      {publishing && (
        <PublishDialog
          skill={publishing}
          onDone={() => {
            setPublishing(null);
            setNotice(t("skills.publishedOk"));
          }}
        />
      )}
    </div>
  );
}
