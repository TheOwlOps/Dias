/**
 * LearningsQueue — the owner's Review-learnings surface: everything
 * a bot has learned that is WAITING for a human decision, in one
 * place (the Grok Bot "Review learnings" pattern, owner-only scale).
 *
 * Actionable here: staged skills — from `learn_from_conversation`,
 * `skill_teach_from_session`, marketplace installs, or file/URL
 * installs — with their security-scan verdict. Approve installs the
 * skill; Reject deletes the staged files. Both go through the
 * pre-existing staging API; this component is only the missing
 * queue view over it (the pipeline staged skills before, but no
 * screen listed them all).
 *
 * Also listed, read-only: staged routine drafts per bot. Those are
 * reviewed and saved in each bot's Routines editor (BotPanel), so
 * the queue points there instead of duplicating that editor.
 *
 * Personal facts are NOT queued: bots apply those directly, the
 * same split Grok Bot uses (personal learnings are private to the
 * pair; shared/procedural learnings get reviewed).
 */
import { useCallback, useEffect, useState } from "react";
import { Check, X } from "lucide-react";
import { useLanguage } from "../lib/language";
import {
  approveStagedSkill,
  getRoutineDrafts,
  getStagedSkills,
  listBots,
  rejectStagedSkill,
  type RoutineDraftSummary,
  type StagedSkillInfo,
} from "../lib/api";

interface DraftRow extends RoutineDraftSummary {
  botName: string;
}

export function sourceLabel(source: string, t: (k: string) => string): string {
  if (source === "conversation") return t("learnings.sourceConversation");
  if (source.startsWith("teach-from-session")) return t("learnings.sourceTeach");
  if (source.startsWith("http")) return t("learnings.sourceInstall");
  return source;
}

export function LearningsQueue() {
  const { t } = useLanguage();
  const [skills, setSkills] = useState<StagedSkillInfo[] | null>(null);
  const [drafts, setDrafts] = useState<DraftRow[]>([]);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      const [staged, bots] = await Promise.all([getStagedSkills(), listBots()]);
      setSkills(staged);
      const perBot = await Promise.all(
        bots.map(async (b) => {
          try {
            const rows = await getRoutineDrafts(b.id);
            return rows.map((r) => ({ ...r, botName: b.name }));
          } catch {
            return [] as DraftRow[];
          }
        }),
      );
      setDrafts(perBot.flat());
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const act = async (name: string, action: "approve" | "reject") => {
    setBusy(name);
    try {
      if (action === "approve") await approveStagedSkill(name);
      else await rejectStagedSkill(name);
      await load();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  };

  const pending = (skills?.length ?? 0) + drafts.length;

  return (
    <section className="flex flex-col gap-2.5" aria-label={t("learnings.title")}>
      <div className="flex items-center gap-2">
        <h3 className="text-sm font-semibold text-[var(--text)]">{t("learnings.title")}</h3>
        {pending > 0 && (
          <span className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--text)]">
            {pending}
          </span>
        )}
      </div>
      {error && <p className="text-xs text-[var(--muted)]">{error}</p>}
      {skills !== null && pending === 0 && !error && (
        <p className="text-[13px] text-[var(--muted)]">{t("learnings.empty")}</p>
      )}

      {skills?.map((s) => (
        <div
          key={s.name}
          className="flex flex-col gap-1.5 rounded-2xl border border-[var(--border)] bg-[var(--surface)] p-4 text-left"
        >
          <div className="flex items-center gap-2">
            <span className="min-w-0 flex-1 truncate text-sm font-semibold text-[var(--text)]">
              {s.name}
            </span>
            <span className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--text)]">
              {s.scan_verdict === "clean" ? t("learnings.scanClean") : s.scan_verdict}
            </span>
          </div>
          <span className="text-xs text-[var(--muted)]">
            {sourceLabel(s.source, t)}
            {s.staged_at > 0 && <> · {new Date(s.staged_at * 1000).toLocaleString()}</>}
          </span>
          {s.scan_findings.length > 0 && (
            <ul className="list-inside list-disc text-xs text-[var(--muted)]">
              {s.scan_findings.map((f, i) => (
                <li key={i}>{f}</li>
              ))}
            </ul>
          )}
          <span className="mt-1 flex gap-2">
            <button
              type="button"
              disabled={busy === s.name}
              onClick={() => void act(s.name, "approve")}
              className="inline-flex items-center gap-1 rounded-full border border-[var(--border)] px-3 py-1 text-[13px] font-medium text-[var(--text)] transition hover:bg-[var(--surface-hover)] disabled:opacity-50"
            >
              <Check size={14} aria-hidden="true" /> {t("learnings.approve")}
            </button>
            <button
              type="button"
              disabled={busy === s.name}
              onClick={() => void act(s.name, "reject")}
              className="inline-flex items-center gap-1 rounded-full border border-[var(--border)] px-3 py-1 text-[13px] font-medium text-[var(--muted)] transition hover:bg-[var(--surface-hover)] disabled:opacity-50"
            >
              <X size={14} aria-hidden="true" /> {t("learnings.reject")}
            </button>
          </span>
        </div>
      ))}

      {drafts.map((d) => (
        <div
          key={`${d.bot_id}:${d.id}`}
          className="flex flex-col gap-1 rounded-2xl border border-[var(--border)] bg-[var(--surface)] p-4 text-left"
        >
          <span className="truncate text-sm font-semibold text-[var(--text)]">
            {d.name ?? d.prompt}
          </span>
          <span className="text-xs text-[var(--muted)]">
            {t("learnings.routineDraft")} · {d.botName}
            {d.created_at > 0 && <> · {new Date(d.created_at * 1000).toLocaleString()}</>}
          </span>
          <span className="text-xs text-[var(--muted)]">{t("learnings.reviewInRoutines")}</span>
        </div>
      ))}
    </section>
  );
}
