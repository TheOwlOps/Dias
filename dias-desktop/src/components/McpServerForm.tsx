/**
 * McpServerForm — add / edit one MCP server (Wave 1).
 *
 * Add mode collects the fields every mainstream MCP client asks
 * for (name, transport, command + args or URL + headers, env) and
 * hands the built config to the parent's MANDATORY
 * `McpInstallReview` queue — this form never installs anything
 * itself, so a hand-built server gets exactly the scrutiny of a
 * catalog or paste-import one (full command display, live test,
 * install gate server-side).
 *
 * Edit mode is prefilled from a status row: env/header values never
 * leave the backend, so their lines start as `KEY=` — blank keeps
 * the stored secret, a typed value replaces it, a deleted line
 * deletes the key (the semantics locale key `mcp.envHint` states).
 * Save goes through the per-server PUT (install gate applies); the
 * manager restarts just that server, and any config/tool drift
 * lands in the existing hash-approval review on the server row.
 * Transport and name are identity, not settings: shown, not edited.
 */
import { useEffect, useRef, useState } from "react";
import { X } from "lucide-react";
import { saveMcpServer, validateMcpServer } from "../lib/api";
import type { McpValidation } from "../lib/api";
import type { McpServerConfig, McpServerStatus } from "../lib/types";
import {
  buildFromForm,
  emptyMcpForm,
  formFromStatus,
  type McpFormState,
  type McpFormTransport,
} from "../lib/mcpForm";
import { useLanguage } from "../lib/language";

export interface McpServerFormProps {
  /** Present in edit mode: the status row being edited. */
  server?: McpServerStatus;
  onCancel(): void;
  /** Add mode: hand the built config to the review queue. */
  onReview(name: string, config: McpServerConfig): void;
  /** Edit mode: the save landed; the parent reloads the list. */
  onSaved(): void;
}

const TRANSPORTS: McpFormTransport[] = ["stdio", "http", "sse"];

export function McpServerForm({ server, onCancel, onReview, onSaved }: McpServerFormProps) {
  const { t } = useLanguage();
  const editing = server !== undefined;
  const [state, setState] = useState<McpFormState>(() =>
    server ? formFromStatus(server) : emptyMcpForm(),
  );
  const [error, setError] = useState<string | null>(null);
  const [testing, setTesting] = useState(false);
  const [validation, setValidation] = useState<McpValidation | null>(null);
  const [saving, setSaving] = useState(false);
  // Exit motion (house pattern, cf. CreateBotDialog): closing plays
  // the fade/pop-out pair, then the parent's onCancel unmounts us.
  // Submit paths (onReview / onSaved) still close immediately.
  const [closing, setClosing] = useState(false);
  const closeTimer = useRef<number | null>(null);
  useEffect(
    () => () => {
      if (closeTimer.current !== null) window.clearTimeout(closeTimer.current);
    },
    [],
  );
  const requestClose = () => {
    if (closing) return;
    setClosing(true);
    closeTimer.current = window.setTimeout(onCancel, 140);
  };

  const set = (patch: Partial<McpFormState>) =>
    setState((prev) => ({ ...prev, ...patch }));

  const build = () =>
    buildFromForm(state, {
      requireName: !editing,
      disabledTools: server?.disabled_tools,
    });

  const describeError = (code: string): string => {
    switch (code) {
      case "name-required":
        return t("mcp.nameRequired");
      case "command-required":
        return t("mcp.commandRequired");
      case "url-required":
      case "url-invalid":
        return t("mcp.form.urlInvalid");
      default:
        return code; // KEY=value parse diagnostics name the line verbatim.
    }
  };

  /** Live check of the form's current config; installs nothing. */
  const testConnection = async () => {
    const built = build();
    if (!built.ok) {
      setError(describeError(built.error));
      return;
    }
    setError(null);
    setTesting(true);
    setValidation(null);
    try {
      setValidation(
        await validateMcpServer(built.name || "custom-server", built.config),
      );
    } catch (e) {
      setValidation({
        ok: false,
        transport: state.transport,
        tools: [],
        tool_count: 0,
        warnings: [],
        error: e instanceof Error ? e.message : String(e),
      });
    } finally {
      setTesting(false);
    }
  };

  const submit = async () => {
    const built = build();
    if (!built.ok) {
      setError(describeError(built.error));
      return;
    }
    setError(null);
    if (!editing) {
      onReview(built.name, built.config);
      return;
    }
    setSaving(true);
    try {
      await saveMcpServer(server.name, built.config);
      onSaved();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };

  const inputCls =
    "mt-1.5 w-full rounded-xl bg-[var(--surface-2)] px-3 py-2 text-sm text-[var(--text)] outline-none placeholder:text-[var(--muted)]";
  const monoCls = `${inputCls} font-mono text-[13px]`;
  const labelCls =
    "mt-5 block text-xs font-semibold uppercase tracking-wide text-[var(--muted)]";

  return (
    <div
      className={`${closing ? "fade-out" : "fade-in"} fixed inset-0 z-[60] flex items-stretch justify-center bg-black/70 p-4 sm:items-center`}
      role="dialog"
      aria-modal="true"
      aria-label={editing ? t("mcp.editTitle") : t("mcp.addTitle")}
      onClick={requestClose}
    >
      <div
        className={`${closing ? "dialog-pop-out" : "dialog-pop-in"} flex max-h-full w-full max-w-[640px] flex-col overflow-hidden rounded-[var(--radius-modal)] border border-[var(--border)] bg-[var(--surface)] shadow-2xl`}
        onClick={(e) => e.stopPropagation()}
      >
        <header className="flex items-center gap-2.5 px-6 pt-5 pb-3">
          <h2 className="min-w-0 flex-1 truncate text-base font-semibold text-[var(--text)]">
            {editing ? t("mcp.editTitle") : t("mcp.addTitle")}
            {editing && <span className="font-mono">: {server.name}</span>}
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
          {!editing && (
            <>
              <label className={`${labelCls} mt-1`}>
                {t("mcp.name")}
                <input
                  value={state.name}
                  onChange={(e) => set({ name: e.target.value })}
                  placeholder="my-server"
                  autoComplete="off"
                  className={`${monoCls} normal-case tracking-normal`}
                />
              </label>

              <span className={labelCls}>{t("mcp.review.transport")}</span>
              <div className="mt-1.5 flex gap-1.5" role="radiogroup" aria-label={t("mcp.review.transport")}>
                {TRANSPORTS.map((tr) => (
                  <button
                    key={tr}
                    type="button"
                    role="radio"
                    aria-checked={state.transport === tr}
                    onClick={() => set({ transport: tr })}
                    className={`rounded-full border px-3.5 py-1.5 font-mono text-[13px] transition ${
                      state.transport === tr
                        ? "border-transparent bg-[var(--accent)] font-semibold text-[var(--accent-fg)]"
                        : "border-[var(--border)] text-[var(--text)] hover:bg-[var(--surface-2)]"
                    }`}
                  >
                    {tr}
                  </button>
                ))}
              </div>
            </>
          )}

          {state.transport === "stdio" ? (
            <>
              <label className={`${labelCls} ${editing ? "mt-1" : ""}`}>
                {t("mcp.command")}
                <input
                  value={state.command}
                  onChange={(e) => set({ command: e.target.value })}
                  placeholder="npx"
                  autoComplete="off"
                  className={monoCls}
                />
              </label>
              <label className={labelCls}>
                {t("mcp.args")}
                <textarea
                  value={state.argsText}
                  onChange={(e) => set({ argsText: e.target.value })}
                  rows={4}
                  spellCheck={false}
                  placeholder={"-y\n@modelcontextprotocol/server-filesystem@2.2.0\n/path/to/dir"}
                  className={monoCls}
                />
              </label>
              <p className="mt-1 text-xs text-[var(--muted)]">{t("mcp.argsHint")}</p>
              <label className={labelCls}>
                {t("mcp.env")}
                <textarea
                  value={state.envText}
                  onChange={(e) => set({ envText: e.target.value })}
                  rows={3}
                  spellCheck={false}
                  placeholder={"API_KEY="}
                  className={monoCls}
                />
              </label>
              <p className="mt-1 text-xs text-[var(--muted)]">{t("mcp.envHint")}</p>
            </>
          ) : (
            <>
              <label className={`${labelCls} ${editing ? "mt-1" : ""}`}>
                {t("mcp.review.url")}
                <input
                  value={state.url}
                  onChange={(e) => set({ url: e.target.value })}
                  placeholder="https://example.com/mcp"
                  autoComplete="off"
                  className={monoCls}
                />
              </label>
              <label className={labelCls}>
                {t("mcp.headers")}
                <textarea
                  value={state.headersText}
                  onChange={(e) => set({ headersText: e.target.value })}
                  rows={3}
                  spellCheck={false}
                  placeholder={"Authorization="}
                  className={monoCls}
                />
              </label>
              <p className="mt-1 text-xs text-[var(--muted)]">{t("mcp.headersHint")}</p>
            </>
          )}

          {editing && (
            <label className="mt-5 flex cursor-pointer items-center gap-2.5 text-sm text-[var(--text)]">
              <input
                type="checkbox"
                checked={state.disabled}
                onChange={(e) => set({ disabled: e.target.checked })}
                className="h-4 w-4 accent-[var(--accent)]"
              />
              {t("mcp.disabledLabel")}
            </label>
          )}

          {validation !== null && (
            <div
              className={`mt-5 rounded-xl px-3.5 py-2.5 text-[13px] ${
                validation.ok
                  ? "bg-emerald-500/10 text-emerald-300"
                  : "bg-red-500/10 text-red-300"
              }`}
            >
              <p className="font-medium">
                {validation.ok
                  ? t("mcp.review.testOk", { count: validation.tool_count })
                  : t("mcp.review.testFailed")}
                {validation.ok && validation.era && (
                  <span className="ml-2 rounded-full border border-current/30 px-2 py-0.5 text-[11px]">
                    {validation.era === "modern"
                      ? t("mcp.era.modern")
                      : t("mcp.era.legacy")}
                  </span>
                )}
              </p>
              {validation.ok && validation.tools.length > 0 && (
                <p className="mt-1 break-words font-mono text-xs">
                  {validation.tools.join(", ")}
                </p>
              )}
              {validation.warnings.map((w, i) => (
                <p key={i} className="mt-1 text-amber-300">{w}</p>
              ))}
              {!validation.ok && validation.error && (
                <p className="mt-1 break-words">{validation.error}</p>
              )}
            </div>
          )}

          {error !== null && (
            <p className="mt-5 rounded-xl bg-red-500/10 px-3.5 py-2.5 text-[13px] text-red-300">
              {error}
            </p>
          )}
        </div>

        <footer className="flex items-center justify-end gap-2 px-6 pb-5 pt-2">
          <button
            type="button"
            disabled={testing}
            onClick={() => void testConnection()}
            className="mr-auto rounded-full border border-[var(--border)] px-4 py-2 text-sm font-medium text-[var(--text)] transition hover:bg-[var(--surface-2)] disabled:opacity-40"
          >
            {testing ? t("mcp.review.testing") : t("mcp.review.testConnection")}
          </button>
          <button
            type="button"
            onClick={requestClose}
            className="rounded-full border border-[var(--border)] px-4 py-2 text-sm font-medium text-[var(--text)] transition hover:bg-[var(--surface-2)]"
          >
            {t("common.cancel")}
          </button>
          <button
            type="button"
            disabled={saving}
            onClick={() => void submit()}
            className="rounded-full bg-[var(--accent)] px-5 py-2 text-sm font-semibold text-[var(--accent-fg)] transition hover:opacity-90 disabled:opacity-40"
          >
            {editing
              ? saving
                ? t("common.loading")
                : t("common.save")
              : t("mcp.form.reviewInstall")}
          </button>
        </footer>
      </div>
    </div>
  );
}
