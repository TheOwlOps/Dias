/**
 * BrowserLoginsSettings — saved site logins for bot browsers.
 *
 * The API only ever returns host + username (`GET /api/browser/logins`);
 * passwords are write-only: typed into the add form, POSTed once, and
 * never read back. Stored encrypted server-side and used solely to fill
 * that site's login form inside a bot's own browser.
 */

import { useCallback, useEffect, useState } from "react";
import { KeyRound, Loader2, Trash2 } from "lucide-react";
import {
  deleteBrowserLogin,
  listBrowserLogins,
  saveBrowserLogin,
  type BrowserLogin,
} from "../lib/api";
import { useLanguage } from "../lib/language";

const inputClass =
  "w-full rounded-lg border border-[var(--border)] bg-[var(--bg)] px-3 py-1.5 text-sm text-[var(--text)] placeholder:text-[var(--muted)] focus:border-[var(--accent)] focus:outline-none";

export function BrowserLoginsSettings() {
  const { t } = useLanguage();
  const [logins, setLogins] = useState<BrowserLogin[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [host, setHost] = useState("");
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [saving, setSaving] = useState(false);
  const [deletingHost, setDeletingHost] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    try {
      setLogins(await listBrowserLogins());
      setError(null);
    } catch {
      setError(t("settings.browserLogins.error"));
    } finally {
      setLoading(false);
    }
  }, [t]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const canSave =
    !saving && host.trim().length > 0 && username.trim().length > 0 && password.length > 0;

  const handleSave = async () => {
    if (!canSave) return;
    setSaving(true);
    setError(null);
    try {
      await saveBrowserLogin(host.trim(), username.trim(), password);
      // The password lived only in this form; drop it before anything else.
      setHost("");
      setUsername("");
      setPassword("");
      await refresh();
    } catch {
      setPassword("");
      setError(t("settings.browserLogins.error"));
    } finally {
      setSaving(false);
    }
  };

  const handleDelete = async (target: string) => {
    if (deletingHost) return;
    setDeletingHost(target);
    setError(null);
    try {
      await deleteBrowserLogin(target);
      await refresh();
    } catch {
      setError(t("settings.browserLogins.error"));
    } finally {
      setDeletingHost(null);
    }
  };

  return (
    <div className="mx-auto max-w-2xl">
      <section className="rounded-xl border border-[var(--border)] bg-[var(--surface)] p-5">
        <h3 className="flex items-center gap-2 text-sm font-semibold text-[var(--text)]">
          <KeyRound size={15} aria-hidden="true" />
          {t("settings.browserLogins.title")}
        </h3>
        <p className="mt-1 text-xs text-[var(--muted)]">
          {t("settings.browserLogins.desc")}
        </p>

        <div className="mt-4 space-y-4">
          {/* Saved logins */}
          {loading ? (
            <p className="flex items-center gap-2 text-xs text-[var(--muted)]">
              <Loader2 size={13} className="animate-spin" aria-hidden="true" />
              {t("common.loading")}
            </p>
          ) : logins.length === 0 ? (
            <p className="text-xs text-[var(--muted)]">
              {t("settings.browserLogins.empty")}
            </p>
          ) : (
            <ul className="divide-y divide-[var(--border)] rounded-lg border border-[var(--border)]">
              {logins.map((login) => (
                <li
                  key={login.host}
                  className="flex items-center gap-3 px-3 py-2"
                >
                  <span className="min-w-0 flex-1 truncate font-mono text-xs text-[var(--text)]">
                    {login.host}
                  </span>
                  <span className="min-w-0 max-w-48 truncate text-xs text-[var(--muted)]">
                    {login.username}
                  </span>
                  <button
                    type="button"
                    onClick={() => void handleDelete(login.host)}
                    disabled={deletingHost === login.host}
                    aria-label={`${t("common.delete")} ${login.host}`}
                    className="rounded-lg p-1.5 text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)] disabled:cursor-not-allowed disabled:opacity-50"
                  >
                    {deletingHost === login.host ? (
                      <Loader2 size={14} className="animate-spin" aria-hidden="true" />
                    ) : (
                      <Trash2 size={14} aria-hidden="true" />
                    )}
                  </button>
                </li>
              ))}
            </ul>
          )}

          {/* Add form */}
          <form
            onSubmit={(e) => {
              e.preventDefault();
              void handleSave();
            }}
            className="space-y-2"
          >
            <div className="grid gap-2 sm:grid-cols-3">
              <input
                type="text"
                value={host}
                onChange={(e) => setHost(e.target.value)}
                placeholder={t("settings.browserLogins.hostPlaceholder")}
                aria-label={t("settings.browserLogins.host")}
                autoComplete="off"
                className={inputClass}
              />
              <input
                type="text"
                value={username}
                onChange={(e) => setUsername(e.target.value)}
                placeholder={t("settings.browserLogins.username")}
                aria-label={t("settings.browserLogins.username")}
                autoComplete="off"
                className={inputClass}
              />
              <input
                type="password"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                placeholder={t("settings.browserLogins.password")}
                aria-label={t("settings.browserLogins.password")}
                autoComplete="new-password"
                className={inputClass}
              />
            </div>
            <div className="flex items-center gap-3">
              <button
                type="submit"
                disabled={!canSave}
                className="btn-hover flex items-center gap-1.5 rounded-lg bg-[var(--accent)] px-3 py-1.5 text-xs font-semibold text-[var(--bg)] disabled:cursor-not-allowed disabled:opacity-50"
              >
                {saving && <Loader2 size={13} className="animate-spin" aria-hidden="true" />}
                {t("common.save")}
              </button>
              {error && (
                <p role="alert" className="text-xs text-[var(--muted)]">
                  {error}
                </p>
              )}
            </div>
          </form>

          <p className="text-xs text-[var(--muted)]">
            {t("settings.browserLogins.note")}
          </p>
        </div>
      </section>
    </div>
  );
}
