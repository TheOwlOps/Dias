import { useCallback, useEffect, useMemo, useState } from "react";
import { ArrowDown, ArrowUp, Check, Plus, Trash2 } from "lucide-react";
import { API_BASE, apiAuthHeaders, getCombos, saveCombos } from "../lib/api";
import type { ComboDef } from "../lib/types";
import { useLanguage } from "../lib/language";
import { useSavedTick } from "../lib/useSavedTick";

interface ProviderInfo {
  id: string;
  name: string;
  models: string[];
}

/** Split a "provider/model" member string (model may contain "/"). */
function splitMember(member: string): { provider: string; model: string } {
  const idx = member.indexOf("/");
  if (idx < 0) return { provider: member, model: "" };
  return { provider: member.slice(0, idx), model: member.slice(idx + 1) };
}

/**
 * Combo management (Settings → Plugins → Combos).
 *
 * A combo is a named fallback chain of provider/model members. It is
 * used by naming the combo as the model of a provider or of a bot —
 * every call then tries the members in order (or rotates, with the
 * round_robin strategy) when one fails. Backed by GET/PUT
 * /api/combos; saving replaces the whole set, and the backend
 * validates names and members.
 */
export default function ComboSettings() {
  const { t } = useLanguage();
  const [combos, setCombos] = useState<ComboDef[]>([]);
  const [providers, setProviders] = useState<ProviderInfo[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [dirty, setDirty] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** In-place saved tick on the Save button (P3.2) — replaces the old
   *  persistent "Saved" span next to the button. */
  const { saved, markSaved, resetSaved } = useSavedTick();

  const load = useCallback(async () => {
    try {
      const [defs] = await Promise.all([
        getCombos(),
        fetch(`${API_BASE}/api/providers`, {
          headers: { ...(await apiAuthHeaders()) },
        })
          .then((r) => (r.ok ? r.json() : null))
          .then((body: { providers?: ProviderInfo[] } | null) =>
            setProviders(body?.providers ?? []),
          )
          .catch(() => {}),
      ]);
      setCombos(defs);
      setDirty(false);
    } catch {
      setError(t("combos.loadFailed"));
    } finally {
      setLoaded(true);
    }
  }, [t]);

  useEffect(() => {
    void load();
  }, [load]);

  const mutate = (next: ComboDef[]) => {
    setCombos(next);
    setDirty(true);
    resetSaved();
  };

  const updateCombo = (idx: number, patch: Partial<ComboDef>) =>
    mutate(combos.map((c, i) => (i === idx ? { ...c, ...patch } : c)));

  const updateMember = (cIdx: number, mIdx: number, provider: string, model: string) => {
    const members = [...combos[cIdx].members];
    members[mIdx] = `${provider}/${model}`;
    updateCombo(cIdx, { members });
  };

  const moveMember = (cIdx: number, mIdx: number, dir: -1 | 1) => {
    const members = [...combos[cIdx].members];
    const j = mIdx + dir;
    if (j < 0 || j >= members.length) return;
    [members[mIdx], members[j]] = [members[j], members[mIdx]];
    updateCombo(cIdx, { members });
  };

  const addCombo = () => {
    let n = combos.length + 1;
    let name = `combo-${n}`;
    while (combos.some((c) => c.name === name)) {
      n += 1;
      name = `combo-${n}`;
    }
    const first = providers[0];
    mutate([
      ...combos,
      {
        name,
        members: first ? [`${first.id}/${first.models[0] ?? ""}`] : [""],
        strategy: "fallback",
      },
    ]);
  };

  const save = async () => {
    setSaving(true);
    setError(null);
    try {
      await saveCombos(combos);
      setDirty(false);
      markSaved();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };

  const modelsFor = useMemo(() => {
    const map = new Map<string, string[]>();
    for (const p of providers) map.set(p.id, p.models);
    return map;
  }, [providers]);

  if (!loaded) {
    return <p className="text-sm text-[var(--muted)]">{t("common.loading")}</p>;
  }

  return (
    <div className="space-y-4">
      <p className="text-sm leading-relaxed text-[var(--muted)]">{t("combos.intro")}</p>

      {combos.length === 0 && (
        <p className="rounded-lg border border-dashed border-[var(--border)] px-4 py-6 text-center text-sm text-[var(--muted)]">
          {t("combos.empty")}
        </p>
      )}

      {combos.map((combo, cIdx) => (
        <section
          key={cIdx}
          className="space-y-3 rounded-xl border border-[var(--border)] bg-[var(--surface)] p-4"
        >
          <div className="flex flex-wrap items-center gap-2">
            <input
              value={combo.name}
              onChange={(e) => updateCombo(cIdx, { name: e.target.value })}
              placeholder={t("combos.namePlaceholder")}
              className="min-w-40 flex-1 rounded-lg border border-[var(--border)] bg-[var(--bg)] px-3 py-1.5 text-sm font-medium text-[var(--text)] outline-none focus:border-[var(--accent)]"
              aria-label={t("combos.name")}
            />
            <select
              value={combo.strategy || "fallback"}
              onChange={(e) => updateCombo(cIdx, { strategy: e.target.value })}
              className="rounded-lg border border-[var(--border)] bg-[var(--bg)] px-2 py-1.5 text-sm text-[var(--text)] outline-none focus:border-[var(--accent)]"
              aria-label={t("combos.strategy")}
            >
              <option value="fallback">{t("combos.fallback")}</option>
              <option value="round_robin">{t("combos.roundRobin")}</option>
            </select>
            <button
              type="button"
              onClick={() => mutate(combos.filter((_, i) => i !== cIdx))}
              className="rounded-lg p-2 text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-red-400"
              aria-label={t("combos.delete")}
              title={t("combos.delete")}
            >
              <Trash2 size={16} aria-hidden="true" />
            </button>
          </div>

          <div className="space-y-2">
            {combo.members.map((member, mIdx) => {
              const { provider, model } = splitMember(member);
              const datalistId = `combo-models-${cIdx}-${provider}`;
              return (
                <div key={mIdx} className="flex items-center gap-2">
                  <span className="w-5 shrink-0 text-center text-xs text-[var(--muted)]">
                    {mIdx + 1}
                  </span>
                  <select
                    value={provider}
                    onChange={(e) => updateMember(cIdx, mIdx, e.target.value, model)}
                    className="w-44 shrink-0 rounded-lg border border-[var(--border)] bg-[var(--bg)] px-2 py-1.5 text-sm text-[var(--text)] outline-none focus:border-[var(--accent)]"
                    aria-label={t("combos.provider")}
                  >
                    {provider && !providers.some((p) => p.id === provider) && (
                      <option value={provider}>{provider}</option>
                    )}
                    {providers.map((p) => (
                      <option key={p.id} value={p.id}>
                        {p.name}
                      </option>
                    ))}
                  </select>
                  <input
                    value={model}
                    onChange={(e) => updateMember(cIdx, mIdx, provider, e.target.value)}
                    placeholder={t("combos.modelPlaceholder")}
                    list={datalistId}
                    className="min-w-0 flex-1 rounded-lg border border-[var(--border)] bg-[var(--bg)] px-3 py-1.5 text-sm text-[var(--text)] outline-none focus:border-[var(--accent)]"
                    aria-label={t("combos.model")}
                  />
                  <datalist id={datalistId}>
                    {(modelsFor.get(provider) ?? []).map((m) => (
                      <option key={m} value={m} />
                    ))}
                  </datalist>
                  <button
                    type="button"
                    onClick={() => moveMember(cIdx, mIdx, -1)}
                    disabled={mIdx === 0}
                    className="rounded-md p-1.5 text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)] disabled:opacity-30"
                    aria-label={t("combos.moveUp")}
                  >
                    <ArrowUp size={14} aria-hidden="true" />
                  </button>
                  <button
                    type="button"
                    onClick={() => moveMember(cIdx, mIdx, 1)}
                    disabled={mIdx === combo.members.length - 1}
                    className="rounded-md p-1.5 text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)] disabled:opacity-30"
                    aria-label={t("combos.moveDown")}
                  >
                    <ArrowDown size={14} aria-hidden="true" />
                  </button>
                  <button
                    type="button"
                    onClick={() =>
                      updateCombo(cIdx, {
                        members: combo.members.filter((_, i) => i !== mIdx),
                      })
                    }
                    disabled={combo.members.length <= 1}
                    className="rounded-md p-1.5 text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-red-400 disabled:opacity-30"
                    aria-label={t("combos.removeMember")}
                  >
                    <Trash2 size={14} aria-hidden="true" />
                  </button>
                </div>
              );
            })}
          </div>

          <button
            type="button"
            onClick={() =>
              updateCombo(cIdx, {
                members: [
                  ...combo.members,
                  providers[0] ? `${providers[0].id}/${providers[0].models[0] ?? ""}` : "/",
                ],
              })
            }
            className="inline-flex items-center gap-1.5 rounded-lg px-2 py-1 text-xs font-medium text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
          >
            <Plus size={14} aria-hidden="true" />
            {t("combos.addMember")}
          </button>
        </section>
      ))}

      <div className="flex flex-wrap items-center gap-3">
        <button
          type="button"
          onClick={addCombo}
          className="inline-flex items-center gap-1.5 rounded-lg border border-[var(--border)] bg-[var(--surface)] px-3 py-1.5 text-sm font-medium text-[var(--text)] transition-colors hover:bg-[var(--surface-2)]"
        >
          <Plus size={15} aria-hidden="true" />
          {t("combos.add")}
        </button>
        <button
          type="button"
          onClick={() => void save()}
          disabled={!dirty || saving}
          className="inline-flex items-center gap-1.5 rounded-lg bg-[var(--accent)] px-4 py-1.5 text-sm font-medium text-white transition-opacity hover:opacity-90 disabled:opacity-40"
        >
          {saved && (
            <Check size={15} className="dias-tick-icon" aria-hidden="true" />
          )}
          {saved ? t("combos.saved") : t("combos.save")}
        </button>
        {error && (
          <span className="text-xs text-red-400" role="alert">
            {error}
          </span>
        )}
      </div>
    </div>
  );
}
