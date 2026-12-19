import { type Bot } from "../../lib/types";
import { useLanguage } from "../../lib/language";
import { useState, useCallback, useEffect } from "react";
import {
  type LibraryResult,
  type KnowledgeResultRaw,
  type MemoryResultRaw,
  mergeLibraryResults,
  groupResults,
} from "../../lib/botLibrary";
import { apiAuthHeaders, API_BASE, listPages, deletePage } from "../../lib/api";
import { RotateCw, Trash2 } from "lucide-react";
import { formatSmartTime } from "../../lib/formatTime";
import { BotCustomSkills } from "../BotSkillInstall";
import { PageViewer } from "../PageViewer";

function Chip({ label }: { label: string }) {
  return <span className="botpanel-chip">{label}</span>;
}

export function BotLibrary({ bot }: { bot: Bot }) {
  const { t } = useLanguage();
  const skills = bot.skill_names ?? [];
  const deniedTools = bot.denied_tools ?? [];
  const [results, setResults] = useState<LibraryResult[] | null>(null);
  const [loadError, setLoadError] = useState(false);
  const [confirmKey, setConfirmKey] = useState<string | null>(null);
  const [expandedKey, setExpandedKey] = useState<string | null>(null);
  const [openPage, setOpenPage] = useState<LibraryResult | null>(null);
  const [deleting, setDeleting] = useState(false);

  const load = useCallback(async () => {
    const headers = await apiAuthHeaders().catch(() => ({}) as Record<string, string>);
    const getJson = async (url: string): Promise<unknown> => {
      const r = await fetch(`${API_BASE}${url}`, { headers: { ...headers } });
      if (!r.ok) throw new Error(`HTTP ${r.status}`);
      return r.json();
    };
    const [pagesR, knowledgeR, memoryR] = await Promise.allSettled([
      listPages(),
      getJson("/api/knowledge"),
      getJson(`/api/bots/${encodeURIComponent(bot.id)}/memory`),
    ]);
    let failed = false;
    let pages: Awaited<ReturnType<typeof listPages>> = [];
    if (pagesR.status === "fulfilled") pages = pagesR.value;
    else failed = true;
    let docs: KnowledgeResultRaw[] = [];
    if (knowledgeR.status === "fulfilled") {
      const d = knowledgeR.value as { documents?: KnowledgeResultRaw[] };
      docs = Array.isArray(d?.documents) ? d.documents : [];
    } else failed = true;
    let facts: MemoryResultRaw[] = [];
    if (memoryR.status === "fulfilled") {
      const d = memoryR.value as { facts?: MemoryResultRaw[] };
      facts = Array.isArray(d?.facts) ? d.facts : [];
    } else failed = true;
    setLoadError(failed);
    setResults(mergeLibraryResults(pages, docs, facts));
  }, [bot.id]);

  useEffect(() => {
    setResults(null);
    setLoadError(false);
    setConfirmKey(null);
    setExpandedKey(null);
    setOpenPage(null);
    void load();
  }, [load]);

  const remove = async (item: LibraryResult) => {
    setDeleting(true);
    try {
      if (item.kind === "page") {
        await deletePage(item.id);
      } else {
        const url =
          item.kind === "knowledge"
            ? `/api/knowledge/${encodeURIComponent(item.id)}`
            : `/api/bots/${encodeURIComponent(bot.id)}/memory/${encodeURIComponent(item.id)}`;
        const r = await fetch(`${API_BASE}${url}`, {
          method: "DELETE",
          headers: { ...(await apiAuthHeaders()) },
        });
        if (!r.ok) throw new Error(`HTTP ${r.status}`);
      }
      setConfirmKey(null);
      await load();
    } catch {
      setLoadError(true);
    } finally {
      setDeleting(false);
    }
  };

  const groups = results === null ? [] : groupResults(results);
  const kindLabel = (item: LibraryResult) =>
    t(`botPanel.library.kind${item.kind.charAt(0).toUpperCase()}${item.kind.slice(1)}`);

  return (
    <>
      <div className="botpanel-section">
        <h3 className="botpanel-section-title">
          {t("botPanel.library.resultsTitle")}
          <button
            type="button"
            className="botpanel-lib-refresh"
            onClick={() => void load()}
            aria-label={t("botPanel.library.refresh")}
          >
            <RotateCw size={13} aria-hidden="true" />
          </button>
        </h3>
        {results === null ? (
          <p className="botpanel-note">{t("botPanel.library.loading")}</p>
        ) : (
          <>
            {loadError && (
              <p className="botpanel-note">{t("botPanel.library.loadError")}</p>
            )}
            {results.length === 0 && !loadError && (
              <p className="botpanel-note">{t("botPanel.library.empty")}</p>
            )}
            {groups.map((group) => (
              <div key={group.id} className="botpanel-lib-group">
                <h4 className="botpanel-lib-group-title">
                  {t(`botPanel.library.group${group.id.charAt(0).toUpperCase()}${group.id.slice(1)}`)}
                </h4>
                <div className="botpanel-card">
                {group.items.map((item) => {
                  const key = `${item.kind}:${item.id}`;
                  const expanded = expandedKey === key;
                  return (
                    <div
                      key={key}
                      className={`botpanel-lib-item is-${item.kind}`}
                    >
                      <button
                        type="button"
                        className="botpanel-lib-main"
                        aria-expanded={item.kind === "page" ? undefined : expanded}
                        onClick={() => {
                          if (item.kind === "page") setOpenPage(item);
                          else setExpandedKey(expanded ? null : key);
                        }}
                      >
                        <span
                          className={`botpanel-lib-text${expanded ? " is-expanded" : ""}`}
                        >
                          {item.title}
                        </span>
                        {item.excerpt && (
                          <span className="botpanel-lib-excerpt">{item.excerpt}</span>
                        )}
                        <span className="botpanel-lib-meta">
                          <span className="botpanel-lib-kind">{kindLabel(item)}</span>
                          {item.timestamp > 0 && (
                            <span className="botpanel-lib-time">
                              {formatSmartTime(item.timestamp * 1000)}
                            </span>
                          )}
                        </span>
                      </button>
                      {confirmKey === key ? (
                        <button
                          type="button"
                          className="botpanel-lib-delete is-confirm"
                          disabled={deleting}
                          onClick={() => void remove(item)}
                        >
                          {t("botPanel.library.confirmDelete")}
                        </button>
                      ) : (
                        <button
                          type="button"
                          className="botpanel-lib-delete"
                          aria-label={`${t("botPanel.library.delete")}: ${item.title}`}
                          onClick={() => setConfirmKey(key)}
                        >
                          <Trash2 size={13} aria-hidden="true" />
                        </button>
                      )}
                    </div>
                  );
                })}
                </div>
              </div>
            ))}
          </>
        )}
      </div>

      <BotCustomSkills bot={bot} />

      <div className="botpanel-section">
        <h3 className="botpanel-section-title">{t("botPanel.library.capabilities")}</h3>
        <div className="botpanel-card botpanel-card-padded">
        <div className="botpanel-lib-caps">
          <div>
            <h4 className="botpanel-lib-cap-title">{t("botPanel.skills")}</h4>
            {skills.length === 0 ? (
              <p className="botpanel-note">{t("botPanel.noSkills")}</p>
            ) : (
              <div className="botpanel-chips" role="list" aria-label={t("botPanel.skills")}>
                {skills.map((s) => (
                  <Chip key={s} label={s} />
                ))}
              </div>
            )}
          </div>
          <div>
            <h4 className="botpanel-lib-cap-title">{t("bot.allowedTools")}</h4>
            <p className="botpanel-note">{t("bot.allToolsAllowed")}</p>
            {deniedTools.length > 0 && (
              <>
                <h4 className="botpanel-lib-cap-title">{t("bot.deniedTools")}</h4>
                <div className="botpanel-chips" role="list" aria-label={t("bot.deniedTools")}>
                  {deniedTools.map((x) => (
                    <Chip key={x} label={x} />
                  ))}
                </div>
              </>
            )}
          </div>
        </div>
        </div>
      </div>

      {openPage && (
        <PageViewer
          slug={openPage.id}
          title={openPage.title}
          onClose={() => setOpenPage(null)}
        />
      )}
    </>
  );
}
