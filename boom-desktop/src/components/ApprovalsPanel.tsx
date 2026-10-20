/**
 * ApprovalsPanel — the user's side of the tool approval gate.
 *
 * Polls `GET /api/approvals`: pending consequential tool calls the
 * agent tried to run (Allow once / Always allow / Deny) plus the
 * persisted rule lists (`PUT /api/approvals/rules`). Backend logic:
 * crates/boom-core/src/server/approvals.rs.
 */
import { useCallback, useEffect, useState } from "react";
import { ShieldCheck } from "lucide-react";
import { useLanguage } from "../lib/language";
import { API_BASE } from "../lib/api";

interface PendingApproval {
  id: string;
  tool: string;
  args_digest: string;
  created_at: number;
  expires_at: number;
}

interface ApprovalsState {
  enabled: boolean;
  allow_always: string[];
  ask_first: string[];
  pending: PendingApproval[];
  window_secs: number;
}

export function ApprovalsPanel() {
  const { t } = useLanguage();
  const [state, setState] = useState<ApprovalsState | null>(null);
  const [allowText, setAllowText] = useState("");
  const [askText, setAskText] = useState("");
  const [rulesDirty, setRulesDirty] = useState(false);
  const [savedNote, setSavedNote] = useState(false);

  const load = useCallback(async () => {
    try {
      const res = await fetch(`${API_BASE}/api/approvals`);
      if (!res.ok) return;
      const data = (await res.json()) as ApprovalsState;
      setState(data);
      if (!rulesDirty) {
        setAllowText(data.allow_always.join(", "));
        setAskText(data.ask_first.join(", "));
      }
    } catch {
      // Backend unreachable — keep the last state on screen.
    }
  }, [rulesDirty]);

  useEffect(() => {
    void load();
    const id = setInterval(load, 3000);
    return () => clearInterval(id);
  }, [load]);

  const decide = async (id: string, decision: "allow_once" | "always" | "deny") => {
    try {
      await fetch(`${API_BASE}/api/approvals/decide`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ id, decision }),
      });
    } catch {
      // The next poll will show the true state.
    }
    void load();
  };

  const saveRules = async (enabled: boolean) => {
    const parse = (s: string) =>
      s
        .split(",")
        .map((x) => x.trim())
        .filter(Boolean);
    try {
      await fetch(`${API_BASE}/api/approvals/rules`, {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          enabled,
          allow_always: parse(allowText),
          ask_first: parse(askText),
        }),
      });
      setRulesDirty(false);
      setSavedNote(true);
      setTimeout(() => setSavedNote(false), 2000);
    } catch {
      // Keep editing state; the user can retry.
    }
    void load();
  };

  const minsLeft = (expiresAt: number) =>
    Math.max(0, Math.ceil((expiresAt * 1000 - Date.now()) / 60000));

  return (
    <div className="mx-auto max-w-2xl space-y-6">
      <div className="flex items-start justify-between gap-4">
        <div>
          <h3 className="flex items-center gap-2 text-base font-semibold text-[var(--text)]">
            <ShieldCheck className="h-5 w-5" aria-hidden="true" />
            {t("approvals.title")}
          </h3>
          <p className="mt-1 text-sm text-[var(--muted)]">{t("approvals.hint")}</p>
        </div>
        <label className="flex shrink-0 items-center gap-2 text-sm text-[var(--text)]">
          <input
            type="checkbox"
            checked={state?.enabled ?? true}
            onChange={(e) => void saveRules(e.target.checked)}
            className="h-4 w-4 accent-[var(--text)]"
          />
          {t("approvals.enabled")}
        </label>
      </div>

      <section>
        <h4 className="mb-2 text-sm font-medium text-[var(--text)]">
          {t("approvals.pendingTitle")}
        </h4>
        {!state || state.pending.length === 0 ? (
          <p className="rounded-xl border border-[var(--border)] bg-[var(--surface)] px-4 py-3 text-sm text-[var(--muted)]">
            {t("approvals.none")}
          </p>
        ) : (
          <ul className="space-y-2">
            {state.pending.map((p) => (
              <li
                key={p.id}
                className="rounded-xl border border-[var(--border)] bg-[var(--surface)] px-4 py-3"
              >
                <div className="flex flex-wrap items-center gap-2">
                  <code className="rounded bg-[var(--surface-2)] px-1.5 py-0.5 text-xs text-[var(--text)]">
                    {p.tool}
                  </code>
                  <span className="text-xs text-[var(--muted)]">
                    {p.id} · {t("approvals.expiresIn").replace("{n}", String(minsLeft(p.expires_at)))}
                  </span>
                </div>
                <p className="mt-1.5 break-all text-xs text-[var(--muted)]">{p.args_digest}</p>
                <div className="mt-2.5 flex flex-wrap gap-2">
                  <button
                    onClick={() => void decide(p.id, "allow_once")}
                    className="rounded-full bg-[var(--text)] px-3 py-1.5 text-xs font-medium text-[var(--bg)]"
                  >
                    {t("approvals.allowOnce")}
                  </button>
                  <button
                    onClick={() => void decide(p.id, "always")}
                    className="rounded-full border border-[var(--border)] px-3 py-1.5 text-xs font-medium text-[var(--text)]"
                  >
                    {t("approvals.always")}
                  </button>
                  <button
                    onClick={() => void decide(p.id, "deny")}
                    className="rounded-full border border-[var(--border)] px-3 py-1.5 text-xs font-medium text-[var(--muted)]"
                  >
                    {t("approvals.deny")}
                  </button>
                </div>
              </li>
            ))}
          </ul>
        )}
      </section>

      <section className="space-y-3">
        <h4 className="text-sm font-medium text-[var(--text)]">{t("approvals.rulesTitle")}</h4>
        <label className="block">
          <span className="mb-1 block text-xs text-[var(--muted)]">{t("approvals.allowList")}</span>
          <input
            value={allowText}
            onChange={(e) => {
              setAllowText(e.target.value);
              setRulesDirty(true);
            }}
            placeholder="shell_run, gmail_send, mcp_demo_*"
            className="w-full rounded-lg border border-[var(--border)] bg-[var(--surface)] px-3 py-2 text-sm text-[var(--text)] outline-none"
          />
        </label>
        <label className="block">
          <span className="mb-1 block text-xs text-[var(--muted)]">{t("approvals.askList")}</span>
          <input
            value={askText}
            onChange={(e) => {
              setAskText(e.target.value);
              setRulesDirty(true);
            }}
            placeholder="web_fetch"
            className="w-full rounded-lg border border-[var(--border)] bg-[var(--surface)] px-3 py-2 text-sm text-[var(--text)] outline-none"
          />
        </label>
        <div className="flex items-center gap-3">
          <button
            onClick={() => void saveRules(state?.enabled ?? true)}
            disabled={!rulesDirty}
            className="rounded-full bg-[var(--text)] px-4 py-2 text-sm font-medium text-[var(--bg)] disabled:opacity-40"
          >
            {t("common.save")}
          </button>
          {savedNote && <span className="text-sm text-[var(--muted)]">{t("approvals.saved")}</span>}
        </div>
      </section>
    </div>
  );
}
