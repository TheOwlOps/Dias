/**
 * SkillsSection — the marketplace skills catalog, extracted from
 * Marketplace (Connections Wave 3). Skills are content, not
 * connections: when the Marketplace's Connections tab shrank to a
 * button opening the ConnectionsDialog, its Skills segment moved
 * here, into the Bots tab as its second segment (DESIGN §12 OP-1
 * attached condition — dropping the segment entirely would have
 * deleted the global staged-install pipeline, which BotPanel's
 * per-bot Library does not cover).
 *
 * The install pipeline is the pre-existing owner flow, unchanged:
 * stage + security scan (nothing installs) → the human approves →
 * installed. Exactly one primary button per card; its label follows
 * the phase.
 */
import { useEffect, useState } from "react";
import { Check, Plus } from "lucide-react";
import { useLanguage } from "../lib/language";
import {
  approveStagedSkill,
  getSkillMarketplace,
  stageMarketplaceSkill,
} from "../lib/api";
import { LearningsQueue } from "./LearningsQueue";
import { SkeletonCard } from "./Skeleton";
import type { SkillMarketEntry } from "../lib/api";

/** Per-entry state of a marketplace skill install (existing pipeline:
 *  stage+scan → human approve → installed). */
interface SkillInstallState {
  phase: "idle" | "staging" | "staged" | "approving" | "installed" | "error";
  stagedNames: string[];
  message?: string;
}

export function SkillsSection() {
  const { t } = useLanguage();
  const [skillEntries, setSkillEntries] = useState<SkillMarketEntry[] | null>(null);
  const [skillStates, setSkillStates] = useState<Record<string, SkillInstallState>>({});

  useEffect(() => {
    let live = true;
    getSkillMarketplace()
      .then((res) => {
        if (live) setSkillEntries(res.skills);
      })
      .catch(() => {
        if (live) setSkillEntries([]);
      });
    return () => {
      live = false;
    };
  }, []);

  /** Marketplace skill install, step 1: stage + security scan via
   *  the existing skill pipeline (nothing installs yet). */
  const stageSkillEntry = async (entry: SkillMarketEntry) => {
    setSkillStates((prev) => ({
      ...prev,
      [entry.name]: { phase: "staging", stagedNames: [] },
    }));
    try {
      const stagedNames = await stageMarketplaceSkill(entry);
      if (stagedNames.length === 0) {
        setSkillStates((prev) => ({
          ...prev,
          [entry.name]: { phase: "error", stagedNames: [], message: t("skills.noResults") },
        }));
        return;
      }
      setSkillStates((prev) => ({
        ...prev,
        [entry.name]: { phase: "staged", stagedNames, message: t("skills.stagedOk") },
      }));
    } catch (e) {
      setSkillStates((prev) => ({
        ...prev,
        [entry.name]: {
          phase: "error",
          stagedNames: [],
          message: e instanceof Error ? e.message : String(e),
        },
      }));
    }
  };

  /** Step 2 (the pipeline's human gate): approve every staged member. */
  const approveSkillEntry = async (entry: SkillMarketEntry) => {
    const state = skillStates[entry.name];
    if (!state || state.phase !== "staged") return;
    setSkillStates((prev) => ({ ...prev, [entry.name]: { ...state, phase: "approving" } }));
    try {
      for (const name of state.stagedNames) {
        await approveStagedSkill(name);
      }
      setSkillStates((prev) => ({
        ...prev,
        [entry.name]: { phase: "installed", stagedNames: state.stagedNames, message: t("skills.installedOk") },
      }));
    } catch (e) {
      setSkillStates((prev) => ({
        ...prev,
        [entry.name]: {
          phase: "error",
          stagedNames: state.stagedNames,
          message: e instanceof Error ? e.message : String(e),
        },
      }));
    }
  };

  const skillCard = (entry: SkillMarketEntry) => {
    const state: SkillInstallState = skillStates[entry.name] ?? { phase: "idle", stagedNames: [] };
    const busy = state.phase === "staging" || state.phase === "approving";
    return (
      <div
        key={entry.name}
        className="flex flex-col gap-2.5 rounded-2xl border border-[var(--border)] bg-[var(--surface)] p-4 text-left"
      >
        <span className="min-w-0 truncate text-sm font-semibold text-[var(--text)]">
          {entry.name}
        </span>
        <span className="text-xs text-[var(--muted)]">
          {t("marketplace.by")} {entry.publisher}
        </span>
        <span className="line-clamp-2 block text-[13px] leading-snug text-[var(--muted)]">
          {entry.description}
        </span>
        <span className="flex flex-wrap items-center gap-1.5">
          <span className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--text)]">
            {entry.kind}
          </span>
          {entry.license && (
            <span className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--text)]">
              {entry.license}
            </span>
          )}
          {entry.category && (
            <span className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--muted)]">
              {entry.category}
            </span>
          )}
        </span>
        {state.message && (
          <span
            className={`block text-xs leading-snug ${
              state.phase === "error" ? "text-[var(--danger)]" : "text-[var(--muted)]"
            }`}
          >
            {state.message}
          </span>
        )}
        {/* Exactly ONE primary button; its label follows the pipeline
            phase (stage → approve → installed). */}
        <span className="mt-auto pt-1">
          <button
            type="button"
            disabled={busy || state.phase === "installed"}
            onClick={() =>
              void (state.phase === "staged" ? approveSkillEntry(entry) : stageSkillEntry(entry))
            }
            className={`inline-flex h-[30px] items-center gap-1 rounded-full px-3.5 text-[13px] font-semibold transition ${
              state.phase === "installed"
                ? "bg-[var(--surface-2)] text-[var(--muted)]"
                : "bg-[var(--accent)] text-[var(--accent-fg)] hover:opacity-90 disabled:opacity-60"
            }`}
          >
            {state.phase === "installed" ? (
              <Check className="h-4 w-4" />
            ) : (
              <Plus className="h-4 w-4" />
            )}
            {state.phase === "installed"
              ? t("marketplace.added")
              : state.phase === "staged" || state.phase === "approving"
                ? t("skills.approve")
                : t("skills.install")}
          </button>
        </span>
      </div>
    );
  };

  const catalog =
    skillEntries === null ? (
      <div
        role="status"
        aria-busy="true"
        aria-label={t("mcp.catalog.loading")}
        className="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3"
      >
        {[0, 1, 2, 3, 4, 5].map((i) => (
          <SkeletonCard key={i} />
        ))}
      </div>
    ) : skillEntries.length === 0 ? (
      <p className="py-8 text-sm text-[var(--muted)]">{t("skills.noResults")}</p>
    ) : (
      <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
        {skillEntries.map((entry) => skillCard(entry))}
      </div>
    );
  return (
    <div className="flex flex-col gap-5">
      {/* The Review-learnings queue sits above the catalog: it is
          the pending-decision surface, the catalog is discovery. */}
      <LearningsQueue />
      {catalog}
    </div>
  );
}
