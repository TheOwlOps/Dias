/**
 * SshHosts — the Connections → SSH segment: the owner's SSH host book.
 *
 * Hosts are managed here (add/edit/delete, staged connection test,
 * host-key trust) and nowhere else: credentials go straight to the
 * core secret store via the API and are never rendered back (the API
 * only ever returns `has_secret` + fingerprints). Bots get access per
 * host from the BotPanel's "SSH hosts" row — this segment is the
 * book itself.
 *
 * The Test button renders the core's staged diagnostics
 * (dns → tcp → handshake → auth → exec) as a checklist so a broken
 * host says WHICH stage failed. A host-key mismatch surfaces here
 * with a "trust new key" action — trust is an owner decision made on
 * this screen, never a chat approval card (payments-only policy).
 */

import { useCallback, useEffect, useRef, useState } from "react";
import {
  CheckCircle2,
  Download,
  KeyRound,
  Loader2,
  Pencil,
  Plus,
  ShieldAlert,
  Terminal,
  Trash2,
  X,
  XCircle,
} from "lucide-react";
import { useLanguage } from "../lib/language";
import {
  createSshHost,
  deleteSshHost,
  importSshConfig,
  listSshHosts,
  testSshHost,
  trustSshHostKey,
  updateSshHost,
} from "../lib/api";
import type { SshDiagReport, SshHost, SshHostDraft } from "../lib/types";
import { SshLogo } from "./BrandLogo";

/** Shorten a SHA256 fingerprint for card display (full value in title). */
function shortFp(fp: string | null): string {
  if (!fp) return "";
  return fp.length > 22 ? `${fp.slice(0, 15)}…${fp.slice(-6)}` : fp;
}

function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/* ------------------------------------------------------------------ */
/* Diagnostics checklist                                               */
/* ------------------------------------------------------------------ */

function DiagChecklist({
  report,
  onTrust,
  trusting,
}: {
  report: SshDiagReport;
  onTrust: () => void;
  trusting: boolean;
}) {
  const { t } = useLanguage();
  const mismatch = report.host_key_state === "mismatch";
  return (
    <div className="mt-3 rounded-xl border border-[var(--border)] bg-[var(--surface-2)] p-3.5">
      <ul className="space-y-1.5">
        {report.stages.map((s) => (
          <li key={s.stage} className="flex items-start gap-2 text-[13px]">
            {s.ok ? (
              <CheckCircle2 size={15} className="mt-0.5 flex-none text-emerald-500" aria-hidden="true" />
            ) : (
              <XCircle size={15} className="mt-0.5 flex-none text-red-500" aria-hidden="true" />
            )}
            <span className="min-w-0">
              <span className="font-medium text-[var(--text)]">
                {t(`marketplace.ssh.stage.${s.stage}`)}
              </span>
              <span className="text-[var(--muted)]"> — {s.detail}</span>
              {!s.ok && s.kind && (
                <span className="block text-[12px] text-[var(--muted)]">
                  {t(`marketplace.ssh.kind.${s.kind}`)}
                </span>
              )}
            </span>
          </li>
        ))}
      </ul>
      {report.ok && report.detected_shell && (
        <p className="mt-2 text-[12px] text-[var(--muted)]">
          {t("marketplace.ssh.diagShell")}: {report.detected_shell}
          {report.server_version ? ` · ${report.server_version}` : ""}
        </p>
      )}
      {mismatch && (
        <div className="mt-3 rounded-lg border border-amber-500/40 bg-amber-500/10 p-3">
          <p className="flex items-center gap-1.5 text-[13px] font-medium text-[var(--text)]">
            <ShieldAlert size={15} className="text-amber-500" aria-hidden="true" />
            {t("marketplace.ssh.mismatchTitle")}
          </p>
          <p className="mt-1 text-[12px] leading-relaxed text-[var(--muted)]">
            {t("marketplace.ssh.mismatchHint")}
          </p>
          {report.stages.map(
            (s) =>
              s.expected_fingerprint && (
                <p key="exp" className="mt-1.5 break-all font-mono text-[11px] text-[var(--muted)]">
                  {t("marketplace.ssh.mismatchExpected")}: {s.expected_fingerprint}
                </p>
              ),
          )}
          {report.host_key_fingerprint && (
            <p className="mt-0.5 break-all font-mono text-[11px] text-[var(--muted)]">
              {t("marketplace.ssh.mismatchPresented")}: {report.host_key_fingerprint}
            </p>
          )}
          <button
            type="button"
            onClick={onTrust}
            disabled={trusting}
            className="mt-2.5 rounded-full bg-[var(--accent)] px-3.5 py-1.5 text-[13px] font-medium text-[var(--accent-fg)] transition hover:opacity-90 disabled:opacity-50"
          >
            {trusting ? t("marketplace.ssh.trusting") : t("marketplace.ssh.trustNewKey")}
          </button>
        </div>
      )}
    </div>
  );
}

/* ------------------------------------------------------------------ */
/* Add / edit dialog                                                   */
/* ------------------------------------------------------------------ */

function SshHostDialog({
  host,
  hosts,
  onClose,
  onSaved,
}: {
  /** null = create a new host. */
  host: SshHost | null;
  hosts: SshHost[];
  onClose: () => void;
  onSaved: (h: SshHost) => void;
}) {
  const { t } = useLanguage();
  const [label, setLabel] = useState(host?.label ?? "");
  const [hostname, setHostname] = useState(host?.hostname ?? "");
  const [port, setPort] = useState(String(host?.port ?? 22));
  const [username, setUsername] = useState(host?.username ?? "");
  const [auth, setAuth] = useState<"key" | "password" | "agent">(host?.auth ?? "key");
  const [secret, setSecret] = useState("");
  const [passphrase, setPassphrase] = useState("");
  const [jumpHostId, setJumpHostId] = useState<string>(host?.jump_host_id ?? "");
  const [shell, setShell] = useState(host?.shell ?? "auto");
  const [note, setNote] = useState(host?.note ?? "");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [closing, setClosing] = useState(false);
  const closingRef = useRef(false);
  const closeTimer = useRef<number | null>(null);
  useEffect(
    () => () => {
      if (closeTimer.current !== null) window.clearTimeout(closeTimer.current);
    },
    [],
  );
  const requestClose = () => {
    if (closingRef.current) return;
    closingRef.current = true;
    setClosing(true);
    closeTimer.current = window.setTimeout(onClose, 140);
  };

  const jumpOptions = hosts.filter((h) => h.id !== host?.id);

  const onKeyFile = (file: File) => {
    void file.text().then((text) => setSecret(text));
  };

  const save = async () => {
    setError(null);
    const portNum = Number.parseInt(port, 10);
    if (!label.trim()) return setError(t("marketplace.ssh.errorLabel"));
    if (!hostname.trim()) return setError(t("marketplace.ssh.errorHostname"));
    if (!username.trim()) return setError(t("marketplace.ssh.errorUsername"));
    if (!Number.isFinite(portNum) || portNum < 1 || portNum > 65535) {
      return setError(t("marketplace.ssh.errorPort"));
    }
    if (!host && auth !== "agent" && !secret.trim()) {
      return setError(t("marketplace.ssh.errorSecret"));
    }
    const draft: SshHostDraft = {
      label: label.trim(),
      hostname: hostname.trim(),
      port: portNum,
      username: username.trim(),
      auth,
      jump_host_id: jumpHostId === "" ? null : jumpHostId,
      shell,
      note: note.trim() === "" ? null : note.trim(),
    };
    if (secret.trim() !== "") draft.secret = secret;
    if (auth === "key" && passphrase !== "") draft.passphrase = passphrase;
    setSaving(true);
    try {
      const saved = host
        ? await updateSshHost(host.id, draft)
        : await createSshHost(draft);
      onSaved(saved);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setSaving(false);
    }
  };

  const inputCls =
    "w-full rounded-lg bg-[var(--surface-2)] px-3 py-2 text-sm text-[var(--text)] outline-none placeholder:text-[var(--muted)]";
  const labelCls = "mb-1 block text-[12px] font-medium text-[var(--muted)]";

  return (
    <div
      className={`fixed inset-0 z-[60] flex items-stretch justify-center bg-black/70 p-4 sm:items-center ${closing ? "fade-out" : "fade-in"}`}
      role="dialog"
      aria-modal="true"
      aria-label={host ? t("marketplace.ssh.editTitle") : t("marketplace.ssh.addTitle")}
      onClick={requestClose}
    >
      <div
        className={`flex max-h-full w-full max-w-[560px] flex-col overflow-hidden rounded-[var(--radius-modal)] border border-[var(--border)] bg-[var(--surface)] shadow-2xl ${closing ? "dialog-pop-out" : "dialog-pop-in"}`}
        onClick={(e) => e.stopPropagation()}
      >
        <header className="flex items-center gap-2.5 px-6 pt-5 pb-3">
          <SshLogo size={20} className="flex-none text-[var(--text)]" />
          <h2 className="min-w-0 flex-1 truncate text-base font-semibold text-[var(--text)]">
            {host ? t("marketplace.ssh.editTitle") : t("marketplace.ssh.addTitle")}
          </h2>
          <button
            type="button"
            onClick={requestClose}
            aria-label={t("common.close")}
            className="rounded-full p-1.5 text-[var(--muted)] transition hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
          >
            <X className="h-5 w-5" />
          </button>
        </header>

        <div className="min-h-0 flex-1 overflow-y-auto px-6 pb-4">
          <div className="grid grid-cols-2 gap-3">
            <div>
              <label className={labelCls} htmlFor="ssh-label">{t("marketplace.ssh.labelField")}</label>
              <input id="ssh-label" className={inputCls} value={label} onChange={(e) => setLabel(e.target.value)} placeholder="prod-web" />
            </div>
            <div>
              <label className={labelCls} htmlFor="ssh-username">{t("marketplace.ssh.usernameField")}</label>
              <input id="ssh-username" className={inputCls} value={username} onChange={(e) => setUsername(e.target.value)} placeholder="deploy" />
            </div>
            <div className="col-span-2 sm:col-span-1">
              <label className={labelCls} htmlFor="ssh-hostname">{t("marketplace.ssh.hostnameField")}</label>
              <input id="ssh-hostname" className={inputCls} value={hostname} onChange={(e) => setHostname(e.target.value)} placeholder="203.0.113.10" />
            </div>
            <div>
              <label className={labelCls} htmlFor="ssh-port">{t("marketplace.ssh.portField")}</label>
              <input id="ssh-port" className={inputCls} value={port} inputMode="numeric" onChange={(e) => setPort(e.target.value)} />
            </div>
          </div>

          <div className="mt-4">
            <span className={labelCls}>{t("marketplace.ssh.authField")}</span>
            <div className="flex gap-2" role="radiogroup" aria-label={t("marketplace.ssh.authField")}>
              {(["key", "password", "agent"] as const).map((kind) => (
                <button
                  key={kind}
                  type="button"
                  role="radio"
                  aria-checked={auth === kind}
                  onClick={() => setAuth(kind)}
                  className={`rounded-full border px-3.5 py-1.5 text-[13px] font-medium transition ${
                    auth === kind
                      ? "border-transparent bg-[var(--accent)] text-[var(--accent-fg)]"
                      : "border-[var(--border)] text-[var(--text)] hover:bg-[var(--surface-2)]"
                  }`}
                >
                  {t(`marketplace.ssh.auth.${kind}`)}
                </button>
              ))}
            </div>
          </div>

          {auth === "key" && (
            <div className="mt-4">
              <label className={labelCls} htmlFor="ssh-key">
                {host?.has_secret ? t("marketplace.ssh.keyFieldReplace") : t("marketplace.ssh.keyField")}
              </label>
              <textarea
                id="ssh-key"
                className={`${inputCls} font-mono text-[12px]`}
                rows={5}
                value={secret}
                onChange={(e) => setSecret(e.target.value)}
                placeholder={"-----BEGIN OPENSSH PRIVATE KEY-----\n…"}
              />
              <div className="mt-1.5 flex items-center gap-3">
                <label className="cursor-pointer text-[12px] font-medium text-[var(--accent)] hover:underline">
                  {t("marketplace.ssh.keyFromFile")}
                  <input
                    type="file"
                    className="hidden"
                    onChange={(e) => {
                      const f = e.target.files?.[0];
                      if (f) onKeyFile(f);
                    }}
                  />
                </label>
                {host?.key_fingerprint && (
                  <span className="font-mono text-[11px] text-[var(--muted)]" title={host.key_fingerprint}>
                    {shortFp(host.key_fingerprint)}
                  </span>
                )}
              </div>
              <label className={`${labelCls} mt-3`} htmlFor="ssh-passphrase">{t("marketplace.ssh.passphraseField")}</label>
              <input
                id="ssh-passphrase"
                type="password"
                className={inputCls}
                value={passphrase}
                onChange={(e) => setPassphrase(e.target.value)}
                autoComplete="off"
              />
            </div>
          )}

          {auth === "password" && (
            <div className="mt-4">
              <label className={labelCls} htmlFor="ssh-password">
                {host?.has_secret ? t("marketplace.ssh.passwordFieldReplace") : t("marketplace.ssh.passwordField")}
              </label>
              <input
                id="ssh-password"
                type="password"
                className={inputCls}
                value={secret}
                onChange={(e) => setSecret(e.target.value)}
                autoComplete="off"
              />
            </div>
          )}

          {auth === "agent" && (
            <p className="mt-4 text-[12px] leading-relaxed text-[var(--muted)]">
              {t("marketplace.ssh.agentHint")}
            </p>
          )}

          <div className="mt-4 grid grid-cols-2 gap-3">
            <div>
              <label className={labelCls} htmlFor="ssh-jump">{t("marketplace.ssh.jumpField")}</label>
              <select id="ssh-jump" className={inputCls} value={jumpHostId} onChange={(e) => setJumpHostId(e.target.value)}>
                <option value="">{t("marketplace.ssh.jumpNone")}</option>
                {jumpOptions.map((h) => (
                  <option key={h.id} value={h.id}>
                    {h.label} ({h.username}@{h.hostname}:{h.port})
                  </option>
                ))}
              </select>
            </div>
            <div>
              <label className={labelCls} htmlFor="ssh-shell">{t("marketplace.ssh.shellField")}</label>
              <select id="ssh-shell" className={inputCls} value={shell} onChange={(e) => setShell(e.target.value as SshHost["shell"])}>
                {(["auto", "sh", "powershell", "cmd"] as const).map((s) => (
                  <option key={s} value={s}>
                    {t(`marketplace.ssh.shell.${s}`)}
                  </option>
                ))}
              </select>
            </div>
          </div>
          <p className="mt-2 text-[12px] leading-relaxed text-[var(--muted)]">
            {t("marketplace.ssh.windowsNote")}
          </p>

          <div className="mt-4">
            <label className={labelCls} htmlFor="ssh-note">{t("marketplace.ssh.noteField")}</label>
            <input id="ssh-note" className={inputCls} value={note} onChange={(e) => setNote(e.target.value)} />
          </div>

          {host?.note && host.note.includes("ProxyCommand") && (
            <p className="mt-3 rounded-lg border border-amber-500/40 bg-amber-500/10 p-2.5 text-[12px] leading-relaxed text-[var(--text)]">
              {host.note}
            </p>
          )}

          {error && (
            <p className="mt-3 text-[13px] text-red-500" role="alert">
              {error}
            </p>
          )}
        </div>

        <footer className="flex justify-end gap-2 px-6 pb-5">
          <button
            type="button"
            onClick={requestClose}
            className="rounded-full border border-[var(--border)] px-4 py-2 text-sm font-medium text-[var(--text)] transition hover:bg-[var(--surface-2)]"
          >
            {t("common.cancel")}
          </button>
          <button
            type="button"
            onClick={() => void save()}
            disabled={saving}
            className="rounded-full bg-[var(--accent)] px-4 py-2 text-sm font-medium text-[var(--accent-fg)] transition hover:opacity-90 disabled:opacity-50"
          >
            {saving ? t("marketplace.ssh.saving") : t("providers.save")}
          </button>
        </footer>
      </div>
    </div>
  );
}

/* ------------------------------------------------------------------ */
/* Segment                                                             */
/* ------------------------------------------------------------------ */

export function SshHosts() {
  const { t } = useLanguage();
  const [hosts, setHosts] = useState<SshHost[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [dialog, setDialog] = useState<{ host: SshHost | null } | null>(null);
  const [diag, setDiag] = useState<Record<string, SshDiagReport>>({});
  const [testingId, setTestingId] = useState<string | null>(null);
  const [trustingId, setTrustingId] = useState<string | null>(null);
  const [importNote, setImportNote] = useState<string | null>(null);
  const [importing, setImporting] = useState(false);

  const refresh = useCallback(async () => {
    try {
      setHosts(await listSshHosts());
      setError(null);
    } catch (e) {
      setError(errorText(e));
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const runTest = async (host: SshHost) => {
    setTestingId(host.id);
    try {
      const report = await testSshHost(host.id);
      setDiag((d) => ({ ...d, [host.id]: report }));
      void refresh();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setTestingId(null);
    }
  };

  const trust = async (host: SshHost) => {
    const report = diag[host.id];
    const fp = report?.host_key_fingerprint;
    if (!fp) return;
    setTrustingId(host.id);
    try {
      await trustSshHostKey(host.id, fp);
      await runTest(host);
      void refresh();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setTrustingId(null);
    }
  };

  const toggleEnabled = async (host: SshHost) => {
    try {
      const updated = await updateSshHost(host.id, { enabled: !host.enabled });
      setHosts((hs) => (hs ?? []).map((h) => (h.id === updated.id ? updated : h)));
    } catch (e) {
      setError(errorText(e));
    }
  };

  const remove = async (host: SshHost) => {
    try {
      await deleteSshHost(host.id);
      setHosts((hs) => (hs ?? []).filter((h) => h.id !== host.id));
    } catch (e) {
      setError(errorText(e));
    }
  };

  const doImport = async () => {
    setImporting(true);
    setImportNote(null);
    try {
      const report = await importSshConfig();
      const parts = [
        t("marketplace.ssh.importDone").replace("{count}", String(report.created.length)),
      ];
      if (report.skipped.length > 0) {
        parts.push(
          t("marketplace.ssh.importSkipped").replace("{labels}", report.skipped.join(", ")),
        );
      }
      for (const w of report.warnings) parts.push(w);
      setImportNote(parts.join(" · "));
      void refresh();
    } catch (e) {
      setImportNote(errorText(e));
    } finally {
      setImporting(false);
    }
  };

  return (
    <div>
      <div className="flex flex-wrap items-center gap-2">
        <h2 className="flex items-center gap-2 text-sm font-semibold uppercase tracking-wide text-[var(--muted)]">
          <KeyRound size={15} aria-hidden="true" />
          {t("marketplace.ssh.title")}
        </h2>
        <span className="flex-1" />
        <button
          type="button"
          onClick={() => void doImport()}
          disabled={importing}
          className="flex items-center gap-1.5 rounded-full border border-[var(--border)] px-3.5 py-1.5 text-[13px] font-medium text-[var(--text)] transition hover:bg-[var(--surface-2)] disabled:opacity-50"
        >
          <Download size={14} aria-hidden="true" />
          {importing ? t("marketplace.ssh.importing") : t("marketplace.ssh.importButton")}
        </button>
        <button
          type="button"
          onClick={() => setDialog({ host: null })}
          className="flex items-center gap-1.5 rounded-full bg-[var(--accent)] px-3.5 py-1.5 text-[13px] font-medium text-[var(--accent-fg)] transition hover:opacity-90"
        >
          <Plus size={14} aria-hidden="true" />
          {t("marketplace.ssh.addButton")}
        </button>
      </div>
      <p className="mt-1.5 max-w-[640px] text-[13px] leading-relaxed text-[var(--muted)]">
        {t("marketplace.ssh.intro")}
      </p>
      {importNote && (
        <p className="mt-2 text-[13px] text-[var(--muted)]" role="status">
          {importNote}
        </p>
      )}
      {error && (
        <p className="mt-2 text-[13px] text-red-500" role="alert">
          {error}
        </p>
      )}

      {hosts === null ? (
        <p className="py-8 text-sm text-[var(--muted)]">{t("mcp.catalog.loading")}</p>
      ) : hosts.length === 0 ? (
        <p className="py-8 text-sm text-[var(--muted)]">{t("marketplace.ssh.empty")}</p>
      ) : (
        <div className="mt-4 grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
          {hosts.map((host) => (
            <div
              key={host.id}
              className="rounded-[var(--radius-modal)] border border-[var(--border)] bg-[var(--surface)] p-4"
            >
              <div className="flex items-start gap-3">
                <span className="flex h-10 w-10 flex-none items-center justify-center rounded-xl bg-[var(--surface-2)] text-[var(--text)]">
                  <SshLogo size={20} />
                </span>
                <div className="min-w-0 flex-1">
                  <p className="truncate text-sm font-semibold text-[var(--text)]">{host.label}</p>
                  <p className="truncate font-mono text-[12px] text-[var(--muted)]">
                    {host.username}@{host.hostname}:{host.port}
                  </p>
                </div>
                <button
                  type="button"
                  role="switch"
                  aria-checked={host.enabled}
                  aria-label={t("marketplace.ssh.enabledField")}
                  onClick={() => void toggleEnabled(host)}
                  className={`relative h-6 w-11 flex-none rounded-full transition ${
                    host.enabled ? "bg-emerald-500" : "bg-[var(--surface-2)] border border-[var(--border)]"
                  }`}
                >
                  <span
                    className={`absolute left-0.5 top-1/2 h-5 w-5 -translate-y-1/2 rounded-full bg-white shadow transition-transform duration-150 ease-[cubic-bezier(0.23,1,0.32,1)] ${
                      host.enabled ? "translate-x-[20px]" : "translate-x-0"
                    }`}
                  />
                </button>
              </div>

              <div className="mt-3 flex flex-wrap gap-1.5 text-[11px] text-[var(--muted)]">
                <span className="rounded-full bg-[var(--surface-2)] px-2 py-0.5">
                  {t(`marketplace.ssh.auth.${host.auth}`)}
                </span>
                <span className="rounded-full bg-[var(--surface-2)] px-2 py-0.5">
                  {t("marketplace.ssh.shellChip")}: {host.detected_shell ?? host.shell}
                </span>
                {host.jump_host_id && (
                  <span className="rounded-full bg-[var(--surface-2)] px-2 py-0.5">
                    {t("marketplace.ssh.viaJump")}: {hosts.find((h) => h.id === host.jump_host_id)?.label ?? "…"}
                  </span>
                )}
                {host.host_key_fingerprint && (
                  <span
                    className="rounded-full bg-[var(--surface-2)] px-2 py-0.5 font-mono"
                    title={`${t("marketplace.ssh.hostKeyChip")}: ${host.host_key_fingerprint}`}
                  >
                    {shortFp(host.host_key_fingerprint)}
                  </span>
                )}
              </div>

              <div className="mt-3.5 flex items-center gap-1.5">
                <button
                  type="button"
                  onClick={() => void runTest(host)}
                  disabled={testingId === host.id}
                  className="flex items-center gap-1.5 rounded-full bg-[var(--accent)] px-3 py-1.5 text-[12px] font-medium text-[var(--accent-fg)] transition hover:opacity-90 disabled:opacity-50"
                >
                  {testingId === host.id ? (
                    <Loader2 size={13} className="animate-spin" aria-hidden="true" />
                  ) : (
                    <Terminal size={13} aria-hidden="true" />
                  )}
                  {testingId === host.id ? t("marketplace.ssh.testing") : t("marketplace.ssh.testButton")}
                </button>
                <span className="flex-1" />
                <button
                  type="button"
                  onClick={() => setDialog({ host })}
                  aria-label={t("marketplace.ssh.editButton")}
                  className="rounded-full p-1.5 text-[var(--muted)] transition hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
                >
                  <Pencil size={15} aria-hidden="true" />
                </button>
                <button
                  type="button"
                  onClick={() => void remove(host)}
                  aria-label={t("marketplace.ssh.deleteButton")}
                  className="rounded-full p-1.5 text-[var(--muted)] transition hover:bg-[var(--surface-2)] hover:text-red-500"
                >
                  <Trash2 size={15} aria-hidden="true" />
                </button>
              </div>

              {diag[host.id] && (
                <DiagChecklist
                  report={diag[host.id]}
                  trusting={trustingId === host.id}
                  onTrust={() => void trust(host)}
                />
              )}
            </div>
          ))}
        </div>
      )}

      {dialog && (
        <SshHostDialog
          host={dialog.host}
          hosts={hosts ?? []}
          onClose={() => setDialog(null)}
          onSaved={(saved) => {
            setHosts((hs) => {
              const list = hs ?? [];
              return list.some((h) => h.id === saved.id)
                ? list.map((h) => (h.id === saved.id ? saved : h))
                : [...list, saved];
            });
            setDialog(null);
          }}
        />
      )}
    </div>
  );
}
