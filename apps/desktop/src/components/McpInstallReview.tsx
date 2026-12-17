/**
 * McpInstallReview — the MANDATORY review screen for every new MCP
 * server install (catalog card, paste-import, dias:// deeplink all end
 * here; there is no other code path that installs a new server).
 *
 * Security surface, deliberately un-summarized:
 *   - stdio: the FULL command + args, untruncated, in a wrapping mono
 *     block (no ellipsis, no line-clamp) — the user must be able to
 *     read exactly what will be executed. The ARGS are editable in
 *     place (one per line) and the preview always reflects the edit:
 *     some catalog servers (Filesystem) cannot run at all until the
 *     user supplies an argument.
 *   - http: the full URL, same treatment.
 *   - env / header entries are listed by KEY NAME ONLY, values masked;
 *     values the catalog declares as required secrets get a labelled
 *     input (name + description) whose value goes into the install
 *     payload — secret values are never rendered back.
 *   - risk notes and importer warnings are shown verbatim.
 *   - a blocked entry renders its reason and the Install button stays
 *     disabled — blocked servers never reach the install route.
 *   - on open (and on every args edit) the card preflights the config
 *     (hygiene + CVE verdict) and shows the verdict; a CVE-blocked or
 *     CVE-unchecked verdict also disables Install on this 1-click
 *     path, which installs via installMcpOneClick with the bot picked
 *     in the "enable for bot" select.
 */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AlertTriangle, ShieldAlert, X } from "lucide-react";
import { installMcpOneClick, listBots, preflightMcpInstall, validateMcpServer } from "../lib/api";
import type { McpPreflight, McpValidation } from "../lib/api";
import type { Bot, McpRequiredSecret, McpServerConfig } from "../lib/types";
import { useLanguage } from "../lib/language";

export interface McpInstallReviewProps {
  name: string;
  config: McpServerConfig;
  requiredSecrets?: McpRequiredSecret[];
  riskNotes?: string[];
  warnings?: string[];
  /** Set when the importer blocked this server: install is impossible. */
  blockedReason?: string;
  toolCountEstimate?: number;
  /** Catalog provenance, shown when the review came from a catalog card. */
  meta?: { publisher?: string; license?: string; licenseNote?: string; version?: string };
  /** Bot to enable the server for on install, when the caller knows
   *  which bot is open; otherwise the first bot in the roster is the
   *  default and the owner can change it in the card. */
  defaultBotId?: string;
  onCancel(): void;
  /** Install succeeded (or the user dismissed a blocked review). */
  onDone(name: string, installWarnings?: string[]): void;
}

const MASK = "••••••••";

export function McpInstallReview({
  name,
  config,
  requiredSecrets = [],
  riskNotes = [],
  warnings = [],
  blockedReason,
  toolCountEstimate,
  meta,
  defaultBotId,
  onCancel,
  onDone,
}: McpInstallReviewProps) {
  const { t } = useLanguage();
  const [secretValues, setSecretValues] = useState<Record<string, string>>({});
  const [installing, setInstalling] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [testing, setTesting] = useState(false);
  const [validation, setValidation] = useState<McpValidation | null>(null);
  // Exit motion: the same entrance/exit
  // pair the parent Marketplace dialog uses — overlay .fade-in /
  // .fade-out, card .dialog-pop-in / .dialog-pop-out. USER dismissals
  // (backdrop, X, Cancel) play a 140ms fade-out before onCancel fires,
  // mirroring CreateBotDialog's requestClose; a successful install
  // still fires onDone immediately, exactly as CreateBotDialog fires
  // onCreated (the settle test pins that timing). If an install
  // completes inside the 140ms cancel window, the pending done wins
  // over the cancel — the two callbacks can never both fire (today
  // they can, double-popping the parent's review queue).
  const [closing, setClosing] = useState(false);
  const closingRef = useRef(false);
  const closeTimer = useRef<number | null>(null);
  const pendingDoneRef = useRef<{ name: string; warnings?: string[] } | null>(null);
  useEffect(
    () => () => {
      if (closeTimer.current !== null) window.clearTimeout(closeTimer.current);
    },
    [],
  );
  const requestCancel = () => {
    if (closingRef.current) return;
    closingRef.current = true;
    setClosing(true);
    closeTimer.current = window.setTimeout(() => {
      const done = pendingDoneRef.current;
      if (done) onDone(done.name, done.warnings);
      else onCancel();
    }, 140);
  };

  const isHttp = (config.transport ?? "stdio") !== "stdio";
  // Stdio args are EDITABLE (one per line): some catalog servers
  // cannot run at all without a user-supplied argument — the
  // Filesystem server needs the folder it may access, and its
  // catalog note has always told users to add it here. The command
  // itself stays fixed (that is the trust surface); the args are
  // the user's to complete, and the command preview below always
  // shows exactly what will run.
  const [argsText, setArgsText] = useState(() => (config.args ?? []).join("\n"));
  const editedArgs = useMemo(
    () =>
      argsText
        .split("\n")
        .map((s) => s.trim())
        .filter((s) => s.length > 0),
    [argsText],
  );
  const commandLine = useMemo(
    () => [config.command, ...editedArgs].join(" ").trim(),
    [config.command, editedArgs],
  );
  const envKeys = Object.keys(config.env ?? {});
  const headerKeys = Object.keys(config.headers ?? {});

  // CVE preflight: runs when the card opens and again whenever the
  // args (hence the pinned package version) change. A failed
  // preflight call is reported as `unchecked` — never as clean — so
  // the strict 1-click gate below fails closed.
  const [preflight, setPreflight] = useState<McpPreflight | null>(null);
  const preflightSeq = useRef(0);
  const runPreflight = useCallback(
    async (cfg: McpServerConfig) => {
      const seq = ++preflightSeq.current;
      try {
        const result = await preflightMcpInstall(name, cfg);
        if (preflightSeq.current === seq) setPreflight(result);
      } catch (e) {
        if (preflightSeq.current === seq) {
          setPreflight({
            ok: false,
            blocked: false,
            warnings: [],
            cve: {
              status: "unchecked",
              reason: e instanceof Error ? e.message : String(e),
            },
          });
        }
      }
    },
    [name],
  );
  useEffect(() => {
    const timer = window.setTimeout(() => {
      void runPreflight({ ...config, ...(isHttp ? {} : { args: editedArgs }) });
    }, 350);
    return () => window.clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [runPreflight, config.command, config.url, config.transport, argsText]);

  // "Enable for bot" picker: roster from the existing bots API.
  const [bots, setBots] = useState<Bot[]>([]);
  const [selectedBotId, setSelectedBotId] = useState<string>(defaultBotId ?? "");
  useEffect(() => {
    let live = true;
    listBots()
      .then((list) => {
        if (!live) return;
        setBots(list);
        setSelectedBotId((prev) => prev || defaultBotId || list[0]?.id || "");
      })
      .catch(() => {
        if (live) setBots([]);
      });
    return () => {
      live = false;
    };
  }, [defaultBotId]);

  const cve = preflight?.cve;
  const cveBlocked = cve?.status === "blocked";
  const cveUnchecked = cve?.status === "unchecked";
  const gateBlocked = blockedReason !== undefined || (preflight?.blocked ?? false);
  const installDisabled = gateBlocked || cveBlocked || cveUnchecked || installing;
  const allWarnings = useMemo(() => {
    const merged = [...warnings];
    for (const w of preflight?.warnings ?? []) {
      if (!merged.includes(w)) merged.push(w);
    }
    return merged;
  }, [warnings, preflight]);

  /** Package name of the first pinned spec in the args, for the
   *  patched-release suggestion label (e.g. "lodash" from
   *  "lodash@4.17.20", "@scope/pkg" from "@scope/pkg@1.0.0"). */
  const specPackageName = useMemo(() => {
    for (const arg of editedArgs) {
      const m = /^(@[^/]+\/[^@]+|[^@\s]+)@[^@\s]+$/.exec(arg);
      if (m) return m[1];
    }
    return null;
  }, [editedArgs]);

  /** Swap the pinned version in the args for the patched release;
   *  the args change re-runs preflight via the effect above. Only
   *  possible when an arg actually carries that spec. */
  const applyFixedVersion = (fixedVersion: string) => {
    const next = editedArgs.map((arg) =>
      /^(@[^/]+\/[^@]+|[^@\s]+)@[^@\s]+$/.test(arg)
        ? arg.replace(/@[^@\s]+$/, `@${fixedVersion}`)
        : arg,
    );
    if (next.join("\n") !== argsText) setArgsText(next.join("\n"));
  };

  /** Build the config exactly as Install would (secrets folded in). */
  const finalConfig = (): McpServerConfig => {
    const cfg: McpServerConfig = {
      ...config,
      ...(isHttp ? {} : { args: editedArgs }),
      env: { ...config.env },
      ...(config.headers ? { headers: { ...config.headers } } : {}),
    };
    for (const secret of requiredSecrets) {
      const value = (secretValues[secret.name] ?? "").trim();
      if (value === "") continue;
      if (secret.in === "header") {
        cfg.headers = { ...(cfg.headers ?? {}), [secret.name]: value };
      } else {
        cfg.env[secret.name] = value;
      }
    }
    return cfg;
  };

  /** Live check: real connect + tools/list, installs nothing. */
  const testConnection = async () => {
    if (testing || blockedReason !== undefined) return;
    setTesting(true);
    setValidation(null);
    try {
      setValidation(await validateMcpServer(name, finalConfig()));
    } catch (e) {
      setValidation({
        ok: false,
        transport: config.transport ?? "stdio",
        tools: [],
        tool_count: 0,
        warnings: [],
        error: e instanceof Error ? e.message : String(e),
      });
    } finally {
      setTesting(false);
    }
  };

  const install = async () => {
    if (installDisabled) return;
    setInstalling(true);
    setError(null);
    try {
      const result = await installMcpOneClick(
        name,
        finalConfig(),
        selectedBotId !== "" ? selectedBotId : undefined,
      );
      const installWarnings = result.warnings;
      if (closingRef.current) {
        // A dismissal is already fading out: hand the result to the
        // pending exit so exactly one callback fires (see above).
        pendingDoneRef.current = { name, warnings: installWarnings };
      } else {
        onDone(name, installWarnings);
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setInstalling(false);
    }
  };

  return (
    <div
      className={`fixed inset-0 z-[60] flex items-stretch justify-center bg-black/70 p-4 sm:items-center ${closing ? "fade-out" : "fade-in"}`}
      role="dialog"
      aria-modal="true"
      aria-label={t("mcp.review.title")}
      onClick={requestCancel}
    >
      <div
        className={`flex max-h-full w-full max-w-[640px] flex-col overflow-hidden rounded-[var(--radius-modal)] border border-[var(--border)] bg-[var(--surface)] shadow-2xl ${closing ? "dialog-pop-out" : "dialog-pop-in"}`}
        onClick={(e) => e.stopPropagation()}
      >
        <header className="flex items-center gap-2.5 px-6 pt-5 pb-3">
          <ShieldAlert className="h-5 w-5 flex-none text-amber-400" aria-hidden="true" />
          <h2 className="min-w-0 flex-1 truncate text-base font-semibold text-[var(--text)]">
            {t("mcp.review.title")}: {name}
          </h2>
          <button
            type="button"
            onClick={requestCancel}
            aria-label={t("common.close")}
            className="rounded-full p-1.5 text-[var(--muted)] transition hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
          >
            <X className="h-5 w-5" />
          </button>
        </header>

        <div className="min-h-0 flex-1 overflow-y-auto px-6 pb-4">
          <p className="text-[13px] leading-relaxed text-[var(--muted)]">
            {t("mcp.review.intro")}
          </p>

          {meta && (meta.publisher || meta.version || meta.license) && (
            <p className="mt-3 text-[13px] text-[var(--muted)]">
              {meta.publisher && (
                <span>
                  {t("marketplace.by")} {meta.publisher}
                  {"  ·  "}
                </span>
              )}
              {meta.version && (
                <span>
                  v{meta.version}
                  {"  ·  "}
                </span>
              )}
              {meta.license && <span>{meta.license}</span>}
            </p>
          )}
          {meta?.licenseNote && (
            <p className="mt-2 rounded-xl bg-amber-500/10 px-3.5 py-2.5 text-[13px] font-medium text-amber-300">
              {meta.licenseNote}
            </p>
          )}

          <h3 className="mt-5 text-xs font-semibold uppercase tracking-wide text-[var(--muted)]">
            {isHttp ? t("mcp.review.url") : t("mcp.review.command")}
          </h3>
          {/* Full, untruncated, wrapping — a security surface, never clamped. */}
          <pre className="mt-1.5 whitespace-pre-wrap break-all rounded-xl border border-[var(--border)] bg-[var(--surface-2)] p-3.5 font-mono text-[13px] leading-relaxed text-[var(--text)]">
            {isHttp ? (config.url ?? "") : commandLine}
          </pre>
          <p className="mt-1.5 text-xs text-[var(--muted)]">
            {t("mcp.review.transport")}: {config.transport ?? "stdio"}
          </p>
          {!isHttp && (
            <>
              <h3 className="mt-5 text-xs font-semibold uppercase tracking-wide text-[var(--muted)]">
                {t("mcp.review.argsLabel")}
              </h3>
              <textarea
                value={argsText}
                onChange={(e) => setArgsText(e.target.value)}
                rows={Math.min(6, Math.max(2, editedArgs.length + 1))}
                spellCheck={false}
                className="mt-1.5 w-full rounded-xl bg-[var(--surface-2)] px-3 py-2 font-mono text-[13px] text-[var(--text)] outline-none placeholder:text-[var(--muted)]"
                placeholder={t("mcp.review.argsPlaceholder")}
              />
              <p className="mt-1.5 text-xs text-[var(--muted)]">{t("mcp.review.argsHint")}</p>
            </>
          )}

          {(envKeys.length > 0 || headerKeys.length > 0) && (
            <>
              <h3 className="mt-5 text-xs font-semibold uppercase tracking-wide text-[var(--muted)]">
                {t("mcp.review.envAndHeaders")}
              </h3>
              <ul className="mt-1.5 space-y-1">
                {envKeys.map((k) => (
                  <li key={`env-${k}`} className="font-mono text-[13px] text-[var(--text)]">
                    {k} = <span className="text-[var(--muted)]">{MASK}</span>
                  </li>
                ))}
                {headerKeys.map((k) => (
                  <li key={`hdr-${k}`} className="font-mono text-[13px] text-[var(--text)]">
                    {k} <span className="text-[var(--muted)]">(header)</span> ={" "}
                    <span className="text-[var(--muted)]">{MASK}</span>
                  </li>
                ))}
              </ul>
              <p className="mt-1.5 text-xs text-[var(--muted)]">{t("mcp.review.valuesHidden")}</p>
            </>
          )}

          {requiredSecrets.length > 0 && (
            <>
              <h3 className="mt-5 text-xs font-semibold uppercase tracking-wide text-[var(--muted)]">
                {t("mcp.review.secretsTitle")}
              </h3>
              <div className="mt-2 space-y-3">
                {requiredSecrets.map((secret) => (
                  <label key={`${secret.in}-${secret.name}`} className="block">
                    <span className="font-mono text-[13px] font-medium text-[var(--text)]">
                      {secret.name}
                    </span>
                    {secret.description && (
                      <span className="mt-0.5 block text-xs text-[var(--muted)]">
                        {secret.description}
                      </span>
                    )}
                    <input
                      type="password"
                      autoComplete="off"
                      value={secretValues[secret.name] ?? ""}
                      onChange={(e) =>
                        setSecretValues((prev) => ({ ...prev, [secret.name]: e.target.value }))
                      }
                      placeholder={t("mcp.review.secretOptional")}
                      className="mt-1.5 w-full rounded-xl bg-[var(--surface-2)] px-3 py-2 text-sm text-[var(--text)] outline-none placeholder:text-[var(--muted)]"
                    />
                  </label>
                ))}
              </div>
            </>
          )}

          {typeof toolCountEstimate === "number" && (
            <p className="mt-5 text-[13px] text-[var(--muted)]">
              {t("mcp.review.toolEstimate", { count: toolCountEstimate })}{" "}
              {t("mcp.review.toolNarrowing")}
            </p>
          )}

          {riskNotes.length > 0 && (
            <>
              <h3 className="mt-5 text-xs font-semibold uppercase tracking-wide text-amber-400">
                {t("mcp.review.riskNotes")}
              </h3>
              <ul className="mt-1.5 list-disc space-y-1 pl-5 text-[13px] leading-relaxed text-[var(--text)]">
                {riskNotes.map((note, i) => (
                  <li key={i}>{note}</li>
                ))}
              </ul>
            </>
          )}

          {allWarnings.length > 0 && (
            <>
              <h3 className="mt-5 text-xs font-semibold uppercase tracking-wide text-amber-400">
                {t("mcp.review.warnings")}
              </h3>
              <ul className="mt-1.5 list-disc space-y-1 pl-5 text-[13px] leading-relaxed text-[var(--text)]">
                {allWarnings.map((w, i) => (
                  <li key={i}>{w}</li>
                ))}
              </ul>
            </>
          )}

          {/* CVE verdict from preflight. Blocked and unchecked both
              disable Install on this 1-click path (fail closed);
              not_applicable states its reason instead of pretending
              a check ran. */}
          <h3 className="mt-5 text-xs font-semibold uppercase tracking-wide text-[var(--muted)]">
            {t("mcp.review.cveTitle")}
          </h3>
          {cve === undefined ? (
            <p className="mt-1.5 text-[13px] text-[var(--muted)]">{t("mcp.review.cveChecking")}</p>
          ) : cve.status === "clean" ? (
            <p className="mt-1.5 rounded-xl bg-emerald-500/10 px-3.5 py-2.5 text-[13px] font-medium text-emerald-300">
              {t("mcp.review.cveClean")}
            </p>
          ) : cve.status === "warnings" ? (
            <div className="mt-1.5 rounded-xl bg-amber-500/10 px-3.5 py-2.5 text-[13px] text-amber-300">
              <p className="font-medium">{t("mcp.review.cveWarnings")}</p>
              <ul className="mt-1 space-y-0.5">
                {(cve.findings ?? []).slice(0, 3).map((f) => (
                  <li key={f.id} className="font-mono text-xs">
                    {f.id} ({f.band})
                  </li>
                ))}
              </ul>
              {(cve.findings ?? []).length > 3 && (
                <p className="mt-1">+{(cve.findings ?? []).length - 3} {t("mcp.review.cveMore")}</p>
              )}
            </div>
          ) : cve.status === "blocked" ? (
            <div className="mt-1.5 rounded-xl bg-red-500/10 px-3.5 py-2.5 text-[13px] text-red-300">
              <p className="font-medium">{t("mcp.review.cveBlocked")}</p>
              <ul className="mt-1 space-y-0.5">
                {(cve.findings ?? []).map((f) => (
                  <li key={f.id} className="font-mono text-xs">
                    {f.id} ({f.band})
                  </li>
                ))}
              </ul>
              {(cve.findings ?? [])
                .filter((f) => f.fixed_version && specPackageName !== null)
                .map((f) => (
                  <button
                    key={`fix-${f.id}`}
                    type="button"
                    onClick={() => applyFixedVersion(f.fixed_version as string)}
                    className="mt-2 rounded-full border border-red-300/40 px-3 py-1 text-xs font-semibold text-red-200 transition hover:bg-red-500/20"
                  >
                    {t("mcp.review.cveFixed", {
                      spec: `${specPackageName}@${f.fixed_version}`,
                    })}
                  </button>
                ))}
            </div>
          ) : cve.status === "unchecked" ? (
            <p className="mt-1.5 rounded-xl bg-red-500/10 px-3.5 py-2.5 text-[13px] font-medium text-red-300">
              {t("mcp.review.cveUnchecked")}
            </p>
          ) : (
            <p className="mt-1.5 text-[13px] text-[var(--muted)]">
              {t("mcp.review.cveNotApplicable", { reason: cve.reason ?? "" })}
            </p>
          )}

          {bots.length > 0 && (
            <>
              <h3 className="mt-5 text-xs font-semibold uppercase tracking-wide text-[var(--muted)]">
                {t("mcp.review.enableForBot")}
              </h3>
              <select
                aria-label={t("mcp.review.enableForBot")}
                value={selectedBotId}
                onChange={(e) => setSelectedBotId(e.target.value)}
                className="mt-1.5 w-full rounded-xl bg-[var(--surface-2)] px-3 py-2 text-sm text-[var(--text)] outline-none"
              >
                {bots.map((bot) => (
                  <option key={bot.id} value={bot.id}>
                    {bot.name}
                  </option>
                ))}
              </select>
            </>
          )}

          {blockedReason !== undefined && (
            <p className="mt-5 flex items-start gap-2 rounded-xl bg-red-500/10 px-3.5 py-2.5 text-[13px] font-medium text-red-300">
              <AlertTriangle className="mt-0.5 h-4 w-4 flex-none" aria-hidden="true" />
              <span>
                {t("mcp.review.blocked")}: {blockedReason}
              </span>
            </p>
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
            disabled={testing || blockedReason !== undefined}
            onClick={() => void testConnection()}
            className="mr-auto rounded-full border border-[var(--border)] px-4 py-2 text-sm font-medium text-[var(--text)] transition hover:bg-[var(--surface-2)] disabled:opacity-40"
          >
            {testing ? t("mcp.review.testing") : t("mcp.review.testConnection")}
          </button>
          <button
            type="button"
            onClick={requestCancel}
            className="rounded-full border border-[var(--border)] px-4 py-2 text-sm font-medium text-[var(--text)] transition hover:bg-[var(--surface-2)]"
          >
            {t("mcp.review.cancel")}
          </button>
          <button
            type="button"
            disabled={installDisabled}
            onClick={() => void install()}
            className="rounded-full bg-[var(--accent)] px-5 py-2 text-sm font-semibold text-[var(--accent-fg)] transition hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-40"
          >
            {installing ? t("mcp.review.installing") : t("mcp.review.install")}
          </button>
        </footer>
      </div>
    </div>
  );
}
