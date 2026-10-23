/**
 * ApprovalPrompt — the in-chat side of the tool approval gate.
 *
 * Polls `GET /api/approvals`; when a bot's consequential tool call is
 * blocked by the gate, its pending request renders here as a card the
 * user decides in place (Allow once / Deny). The gate's rules are
 * fixed at the built-in defaults — there is no settings page for this
 * (Son's order, 2026-10-23: approvals ask in the chat). Backend logic:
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

export function ApprovalPrompt() {
  const { t } = useLanguage();
  const [pending, setPending] = useState<PendingApproval[]>([]);
  const [granted, setGranted] = useState(false);

  const refresh = useCallback(async () => {
    try {
      const res = await fetch(`${API_BASE}/api/approvals`);
      if (!res.ok) return;
      const data = await res.json();
      setPending(Array.isArray(data?.pending) ? data.pending : []);
    } catch {
      /* server not up yet — the next poll retries */
    }
  }, []);

  useEffect(() => {
    refresh();
    const iv = window.setInterval(refresh, 3000);
    return () => window.clearInterval(iv);
  }, [refresh]);

  const decide = async (id: string, decision: "allow_once" | "deny") => {
    try {
      const res = await fetch(`${API_BASE}/api/approvals/decide`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ id, decision }),
      });
      if (res.ok && decision === "allow_once") {
        setGranted(true);
        window.setTimeout(() => setGranted(false), 8000);
      }
    } catch {
      /* ignore — the next poll reflects the real state */
    }
    refresh();
  };

  if (pending.length === 0 && !granted) return null;
  const now = Math.floor(Date.now() / 1000);
  return (
    <div className="approval-prompt">
      {pending.map((p) => {
        const mins = Math.max(1, Math.round((p.expires_at - now) / 60));
        return (
          <div key={p.id} className="approval-prompt-card" role="alert">
            <ShieldCheck size={16} className="approval-prompt-icon" />
            <div className="approval-prompt-body">
              <div className="approval-prompt-title">
                {t("approvals.pendingTitle")} ·{" "}
                <span className="approval-prompt-tool">{p.tool}</span>
              </div>
              <div className="approval-prompt-hint">{t("approvals.promptHint")}</div>
              <div className="approval-prompt-args">{p.args_digest}</div>
              <div className="approval-prompt-exp">
                {t("approvals.expiresIn", { n: mins })}
              </div>
            </div>
            <div className="approval-prompt-actions">
              <button
                type="button"
                className="approval-prompt-allow"
                onClick={() => decide(p.id, "allow_once")}
              >
                {t("approvals.allowOnce")}
              </button>
              <button
                type="button"
                className="approval-prompt-deny"
                onClick={() => decide(p.id, "deny")}
              >
                {t("approvals.deny")}
              </button>
            </div>
          </div>
        );
      })}
      {granted && pending.length === 0 && (
        <div className="approval-prompt-granted">{t("approvals.grantedHint")}</div>
      )}
    </div>
  );
}
