/**
 * StudioDrawer — split-pane interactive Canvas & Code Runner beside the chat
 * stream. Lets the user edit/run Python, JavaScript, or Shell snippets through
 * Dias's `code_exec` tool (host jail or Docker container sandbox), inspect
 * generated workspace artifacts, and live-preview HTML/SVG documents.
 */
import { useState } from "react";
import { Code2, Copy, Download, Eye, Play, Terminal, X } from "lucide-react";
import { useLanguage } from "../lib/language";
import { runStudioCode, type CodeExecResult } from "../lib/api";

interface Props {
  initialCode?: string;
  initialLang?: "python" | "javascript" | "shell" | "html";
  onClose: () => void;
  onSendToChat?: (snippet: string) => void;
}

const DEFAULT_SNIPPETS: Record<"python" | "javascript" | "shell" | "html", string> = {
  python: "import json, math\nprint(json.dumps({'pi': round(math.pi, 5), 'status': 'ok'}))\n",
  javascript: "const now = new Date().toISOString();\nconsole.log('Dias Studio JS OK:', now);\n",
  shell: "Write-Output 'Dias Studio Shell OK'\n",
  html: "<!doctype html>\n<html><body style=\"font-family:sans-serif;padding:24px\">\n  <h2>Dias Studio Live Preview</h2>\n  <p>Edit HTML/SVG and preview it instantly.</p>\n</body></html>\n",
};

export function StudioDrawer({
  initialCode,
  initialLang = "python",
  onClose,
  onSendToChat,
}: Props) {
  const { t } = useLanguage();
  const [lang, setLang] = useState<"python" | "javascript" | "shell" | "html">(initialLang);
  const [sandbox, setSandbox] = useState<"host" | "docker" | "auto">("host");
  const [code, setCode] = useState(initialCode ?? DEFAULT_SNIPPETS[initialLang]);
  const [tab, setTab] = useState<"code" | "preview">(initialLang === "html" ? "preview" : "code");
  const [running, setRunning] = useState(false);
  const [result, setResult] = useState<CodeExecResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  const handleLangChange = (next: "python" | "javascript" | "shell" | "html") => {
    const isDefault = Object.values(DEFAULT_SNIPPETS).includes(code);
    setLang(next);
    if (isDefault) setCode(DEFAULT_SNIPPETS[next]);
    if (next === "html") setTab("preview");
    else setTab("code");
  };

  const handleRun = async () => {
    if (lang === "html") {
      setTab("preview");
      return;
    }
    setRunning(true);
    setError(null);
    try {
      const res = await runStudioCode(lang, code, sandbox);
      setResult(res);
      if (res.error) setError(res.error);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setRunning(false);
    }
  };

  const handleCopy = async () => {
    try {
      await navigator.clipboard.writeText(code);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1200);
    } catch {
      // ignore clipboard denial in headless tests
    }
  };

  const handleDownload = () => {
    const ext = lang === "python" ? "py" : lang === "javascript" ? "mjs" : lang === "html" ? "html" : "ps1";
    const blob = new Blob([code], { type: "text/plain;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `dias-studio.${ext}`;
    a.click();
    URL.revokeObjectURL(url);
  };

  return (
    <aside
      aria-label={t("studio.title")}
      className="flex h-full w-[min(480px,46vw)] shrink-0 flex-col border-l border-[var(--border)] bg-[var(--surface)]"
    >
      <header className="flex items-center gap-2 border-b border-[var(--border)] px-4 py-2.5">
        <Code2 className="h-4 w-4 text-[var(--accent)]" aria-hidden="true" />
        <h2 className="flex-1 text-sm font-semibold text-[var(--text)]">{t("studio.title")}</h2>
        <select
          aria-label={t("studio.language")}
          value={lang}
          onChange={(e) => handleLangChange(e.target.value as typeof lang)}
          className="rounded-lg border border-[var(--border)] bg-[var(--surface-2)] px-2 py-1 text-xs text-[var(--text)]"
        >
          <option value="python">Python</option>
          <option value="javascript">JavaScript</option>
          <option value="shell">Shell</option>
          <option value="html">HTML / SVG</option>
        </select>
        {lang !== "html" && (
          <select
            aria-label={t("studio.sandbox")}
            value={sandbox}
            onChange={(e) => setSandbox(e.target.value as typeof sandbox)}
            className="rounded-lg border border-[var(--border)] bg-[var(--surface-2)] px-2 py-1 text-xs text-[var(--text)]"
          >
            <option value="host">Host</option>
            <option value="auto">Auto</option>
            <option value="docker">Docker</option>
          </select>
        )}
        <button
          type="button"
          onClick={onClose}
          aria-label={t("common.close")}
          className="rounded-lg p-1 text-[var(--muted)] hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
        >
          <X className="h-4 w-4" aria-hidden="true" />
        </button>
      </header>

      <div className="flex items-center gap-1.5 border-b border-[var(--border)] px-4 py-2">
        <button
          type="button"
          onClick={() => setTab("code")}
          className={`inline-flex items-center gap-1 rounded-full px-2.5 py-1 text-xs font-medium ${
            tab === "code" ? "bg-[var(--surface-2)] text-[var(--text)]" : "text-[var(--muted)]"
          }`}
        >
          <Terminal className="h-3.5 w-3.5" aria-hidden="true" /> {t("studio.codeTab")}
        </button>
        {lang === "html" && (
          <button
            type="button"
            onClick={() => setTab("preview")}
            className={`inline-flex items-center gap-1 rounded-full px-2.5 py-1 text-xs font-medium ${
              tab === "preview" ? "bg-[var(--surface-2)] text-[var(--text)]" : "text-[var(--muted)]"
            }`}
          >
            <Eye className="h-3.5 w-3.5" aria-hidden="true" /> {t("studio.previewTab")}
          </button>
        )}
        <div className="ml-auto flex items-center gap-1">
          <button
            type="button"
            onClick={() => void handleCopy()}
            className="rounded-lg border border-[var(--border)] px-2 py-1 text-xs text-[var(--muted)] hover:text-[var(--text)]"
          >
            <Copy className="inline h-3.5 w-3.5" aria-hidden="true" /> {copied ? t("studio.copied") : t("studio.copy")}
          </button>
          <button
            type="button"
            onClick={handleDownload}
            aria-label={t("studio.download")}
            className="rounded-lg border border-[var(--border)] p-1 text-[var(--muted)] hover:text-[var(--text)]"
          >
            <Download className="h-3.5 w-3.5" aria-hidden="true" />
          </button>
          <button
            type="button"
            disabled={running}
            onClick={() => void handleRun()}
            className="inline-flex items-center gap-1 rounded-lg bg-[var(--accent)] px-2.5 py-1 text-xs font-medium text-[var(--accent-fg)] disabled:opacity-50"
          >
            <Play className="h-3.5 w-3.5" aria-hidden="true" /> {running ? t("studio.running") : t("studio.run")}
          </button>
        </div>
      </div>

      <div className="flex min-h-0 flex-1 flex-col">
        {tab === "preview" && lang === "html" ? (
          <iframe
            title={t("studio.previewTab")}
            sandbox="allow-scripts"
            srcDoc={code}
            className="min-h-0 flex-1 bg-white"
          />
        ) : (
          <textarea
            aria-label={t("studio.editorLabel")}
            value={code}
            onChange={(e) => setCode(e.target.value)}
            spellCheck={false}
            className="min-h-[200px] flex-1 resize-none bg-[var(--surface-2)] p-3 font-mono text-xs leading-relaxed text-[var(--text)] outline-none"
          />
        )}

        {(result || error) && (
          <div className="max-h-[42%] overflow-y-auto border-t border-[var(--border)] bg-[var(--surface)] p-3 text-xs">
            <div className="mb-1.5 flex items-center justify-between text-[11px] text-[var(--muted)]">
              <span>
                {result
                  ? `${result.success ? "OK" : `EXIT ${result.exit_code}`} · ${result.duration_ms}ms${result.sandbox_used ? ` · ${result.sandbox_used}` : ""}`
                  : "Error"}
              </span>
              {onSendToChat && result && (
                <button
                  type="button"
                  onClick={() =>
                    onSendToChat(
                      `\`\`\`${lang}\n${code.trim()}\n\`\`\`\nOutput:\n\`\`\`\n${(result.stdout || result.stderr).slice(0, 2000)}\n\`\`\``,
                    )
                  }
                  className="text-[var(--accent)] hover:underline"
                >
                  {t("studio.sendToChat")}
                </button>
              )}
            </div>
            {error && <pre className="whitespace-pre-wrap text-rose-400">{error}</pre>}
            {result?.stdout && (
              <pre className="whitespace-pre-wrap font-mono text-[var(--text)]">{result.stdout}</pre>
            )}
            {result?.stderr && (
              <pre className="mt-1 whitespace-pre-wrap font-mono text-amber-400">{result.stderr}</pre>
            )}
            {result && result.artifacts.length > 0 && (
              <div className="mt-2 border-t border-[var(--border)] pt-1.5">
                <div className="mb-1 text-[11px] font-semibold text-[var(--muted)]">
                  {t("studio.artifacts")} ({result.artifacts.length})
                </div>
                <ul className="space-y-0.5">
                  {result.artifacts.map((a) => (
                    <li key={a.path} className="font-mono text-[11px] text-[var(--text)]">
                      {a.path} ({a.bytes} B)
                    </li>
                  ))}
                </ul>
              </div>
            )}
          </div>
        )}
      </div>
    </aside>
  );
}
