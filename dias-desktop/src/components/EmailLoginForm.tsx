import { useState } from "react";
import { API_BASE, apiAuthHeaders } from "../lib/api";
import { useLanguage } from "../lib/language";

interface EmailLoginFormProps {
  onConnected?: () => void;
}

/**
 * Email login form — email + password (or App Password for Gmail).
 * Password is encrypted server-side (OS keychain or AES-256-GCM fallback).
 */
export default function EmailLoginForm({ onConnected }: EmailLoginFormProps) {
  const { t } = useLanguage();
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!email.trim() || !password) return;
    setBusy(true);
    setError(null);
    try {
      const res = await fetch(`${API_BASE}/api/connectors/email/connect`, {
        method: "POST",
        headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
        body: JSON.stringify({ email: email.trim(), password }),
      });
      const data = await res.json();
      if (!res.ok || !data.ok) {
        throw new Error(data.error || t("connectors.emailLogin.loginFailed"));
      }
      setPassword("");
      onConnected?.();
    } catch (err) {
      setError(err instanceof Error ? err.message : t("connectors.emailLogin.loginFailed"));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form onSubmit={handleSubmit} className="space-y-2.5">
      <p className="text-xs text-[var(--muted)]">
        {t("connectors.emailLogin.instruction")}
        <br />
        <span className="opacity-80">
          {t("connectors.emailLogin.gmailHintPrefix")}{" "}
          <strong>App Password</strong>
          {t("connectors.emailLogin.gmailHintSuffix")}
        </span>
      </p>
      <input
        type="email"
        value={email}
        onChange={(e) => setEmail(e.target.value)}
        placeholder={t("connectors.emailLogin.emailPlaceholder")}
        required
        disabled={busy}
        className="w-full rounded-md border border-[var(--border)] bg-[var(--surface)] px-2.5 py-1.5 text-sm text-[var(--text)] placeholder:text-[var(--muted)] focus:outline-none focus:ring-1 focus:ring-[var(--text)] disabled:opacity-50"
      />
      <input
        type="password"
        value={password}
        onChange={(e) => setPassword(e.target.value)}
        placeholder={t("connectors.emailLogin.passwordPlaceholder")}
        required
        disabled={busy}
        autoComplete="current-password"
        className="w-full rounded-md border border-[var(--border)] bg-[var(--surface)] px-2.5 py-1.5 text-sm text-[var(--text)] placeholder:text-[var(--muted)] focus:outline-none focus:ring-1 focus:ring-[var(--text)] disabled:opacity-50"
      />
      {error && (
        <p className="text-xs text-red-500" role="alert">
          {error}
        </p>
      )}
      <button
        type="submit"
        disabled={busy || !email.trim() || !password}
        className="inline-flex w-full items-center justify-center gap-1.5 rounded-md bg-[var(--text)] px-3 py-2 text-sm font-medium text-[var(--bg)] hover:opacity-90 disabled:opacity-50"
      >
        {busy ? t("connectors.emailLogin.signingIn") : t("connectors.emailLogin.signIn")}
      </button>
    </form>
  );
}
