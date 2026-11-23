/**
 * Per-bot custom skills ("add a skill from anywhere") — seated in
 * the BotPanel Library tab, next to the bot's other capabilities.
 *
 * Flow: Add skill → link / pasted text / picked files → the core
 * fetches, validates against the Agent Skills spec and scans
 * (secret shield blocks; heuristic findings inform) → a review
 * step → install lands the skill DISABLED on this bot only → the
 * owner enables it from the list; enabled skills join the bot's
 * prompt through the core's skill-guide mechanism.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { Plus, Trash2, X } from "lucide-react";

import {
  getBotCustomSkills,
  installBotCustomSkill,
  installCustomSkillOneClick,
  previewBotCustomSkill,
  removeBotCustomSkill,
  setBotCustomSkillEnabled,
  type BotCustomSkill,
  type SkillPreview,
  type SkillPreviewInput,
  type SkillReview,
} from "../lib/api";
import { useLanguage } from "../lib/language";
import type { Bot } from "../lib/types";

type AddMode = "link" | "paste" | "file";

const BINARY_EXTENSIONS = new Set([
  "png", "jpg", "jpeg", "gif", "webp", "ico", "pdf", "zip", "gz", "tar",
  "mp3", "mp4", "mov", "woff", "woff2", "ttf", "otf", "exe", "dll", "so",
  "dylib", "class", "jar",
]);
const MAX_PICKED_FILE_BYTES = 256 * 1024;

export function BotCustomSkills({ bot }: { bot: Bot }) {
  const { t } = useLanguage();
  const [skills, setSkills] = useState<BotCustomSkill[] | null>(null);
  const [loadError, setLoadError] = useState(false);
  const [dialogOpen, setDialogOpen] = useState(false);
  const [confirmRemove, setConfirmRemove] = useState<string | null>(null);
  const [busyName, setBusyName] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      const list = await getBotCustomSkills(bot.id);
      setSkills(list);
      setLoadError(false);
    } catch {
      setLoadError(true);
      setSkills([]);
    }
  }, [bot.id]);

  useEffect(() => {
    setSkills(null);
    setConfirmRemove(null);
    void load();
  }, [load]);

  const toggle = async (skill: BotCustomSkill) => {
    setBusyName(skill.name);
    try {
      const updated = await setBotCustomSkillEnabled(bot.id, skill.name, !skill.enabled);
      setSkills((prev) =>
        (prev ?? []).map((s) => (s.name === updated.name ? updated : s)),
      );
    } catch {
      setLoadError(true);
    } finally {
      setBusyName(null);
    }
  };

  const remove = async (skill: BotCustomSkill) => {
    if (confirmRemove !== skill.name) {
      setConfirmRemove(skill.name);
      return;
    }
    setBusyName(skill.name);
    try {
      await removeBotCustomSkill(bot.id, skill.name);
      setConfirmRemove(null);
      await load();
    } catch {
      setLoadError(true);
    } finally {
      setBusyName(null);
    }
  };

  return (
    <div className="botpanel-section">
      <h3 className="botpanel-section-title">
        {t("botPanel.customSkills.title")}
        <button
          type="button"
          className="botpanel-lib-refresh"
          onClick={() => setDialogOpen(true)}
          aria-label={t("botPanel.customSkills.add")}
        >
          <Plus size={13} aria-hidden="true" />
        </button>
      </h3>
      {skills === null ? (
        <p className="botpanel-note">{t("botPanel.library.loading")}</p>
      ) : (
        <>
          {loadError && (
            <p className="botpanel-note">{t("botPanel.library.loadError")}</p>
          )}
          {skills.length === 0 ? (
            <p className="botpanel-note">{t("botPanel.customSkills.empty")}</p>
          ) : (
            <div className="botpanel-card botpanel-card-padded">
              {skills.map((skill) => (
                <div key={skill.name} className="botpanel-skill-row">
                  <div className="botpanel-skill-main">
                    <span className="botpanel-skill-name">{skill.name}</span>
                    {skill.description && (
                      <span className="botpanel-skill-desc">{skill.description}</span>
                    )}
                    <span className="botpanel-skill-source">
                      {t("botPanel.customSkills.source")}: {skill.source}
                    </span>
                  </div>
                  <button
                    type="button"
                    role="switch"
                    aria-checked={skill.enabled}
                    aria-label={`${t("botPanel.customSkills.enabled")}: ${skill.name}`}
                    disabled={busyName === skill.name}
                    onClick={() => void toggle(skill)}
                    className={`botpanel-switch${skill.enabled ? " is-on" : ""}`}
                  >
                    <span className="botpanel-switch-knob" />
                  </button>
                  <button
                    type="button"
                    className={`botpanel-lib-delete${
                      confirmRemove === skill.name ? " is-confirm" : ""
                    }`}
                    disabled={busyName === skill.name}
                    onClick={() => void remove(skill)}
                    aria-label={`${t("botPanel.customSkills.remove")}: ${skill.name}`}
                  >
                    {confirmRemove === skill.name ? (
                      t("botPanel.library.confirmDelete")
                    ) : (
                      <Trash2 size={13} aria-hidden="true" />
                    )}
                  </button>
                </div>
              ))}
            </div>
          )}
        </>
      )}
      {dialogOpen && (
        <AddSkillDialog
          bot={bot}
          onClose={() => setDialogOpen(false)}
          onInstalled={() => void load()}
        />
      )}
    </div>
  );
}

function AddSkillDialog({
  bot,
  onClose,
  onInstalled,
}: {
  bot: Bot;
  onClose(): void;
  onInstalled(): void;
}) {
  const { t } = useLanguage();
  const [mode, setMode] = useState<AddMode>("link");
  const [url, setUrl] = useState("");
  const [text, setText] = useState("");
  const [picked, setPicked] = useState<Array<{ path: string; content: string }>>([]);
  const [pickedNote, setPickedNote] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [preview, setPreview] = useState<SkillPreview | null>(null);
  const [installedNames, setInstalledNames] = useState<Set<string>>(new Set());
  const [enabledNames, setEnabledNames] = useState<Set<string>>(new Set());
  const fileInputRef = useRef<HTMLInputElement>(null);
  const folderInputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const canFetch =
    !busy &&
    (mode === "link"
      ? url.trim().length > 0
      : mode === "paste"
        ? text.trim().length > 0
        : picked.length > 0);

  const fetchReview = async () => {
    const input: SkillPreviewInput =
      mode === "link"
        ? { url: url.trim() }
        : mode === "paste"
          ? { text }
          : { files: picked };
    setBusy(true);
    setError(null);
    try {
      const result = await previewBotCustomSkill(bot.id, input);
      if (result.candidates.length === 0 && result.rejected.length === 0) {
        setError(t("botPanel.customSkills.noSkillFound"));
      }
      setPreview(result);
    } catch (err) {
      setError(
        err instanceof Error && err.message
          ? err.message
          : t("botPanel.customSkills.fetchFailed"),
      );
      setPreview(null);
    } finally {
      setBusy(false);
    }
  };

  const pickFiles = async (list: FileList | null, folder: boolean) => {
    if (!list) return;
    const files: Array<{ path: string; content: string }> = [];
    let skipped = 0;
    for (const file of Array.from(list)) {
      const rel = folder
        ? (file as File & { webkitRelativePath?: string }).webkitRelativePath ||
          file.name
        : file.name;
      const ext = file.name.split(".").pop()?.toLowerCase() ?? "";
      if (BINARY_EXTENSIONS.has(ext) || file.size > MAX_PICKED_FILE_BYTES) {
        skipped += 1;
        continue;
      }
      try {
        files.push({ path: rel, content: await file.text() });
      } catch {
        skipped += 1;
      }
    }
    setPicked(files);
    setPickedNote(
      t("botPanel.customSkills.filesPicked", {
        count: files.length,
        skipped,
      }),
    );
    setPreview(null);
  };

  const install = async (candidate: SkillReview) => {
    if (!preview?.preview_id) return;
    setBusy(true);
    setError(null);
    try {
      await installBotCustomSkill(bot.id, preview.preview_id, candidate.name);
      setInstalledNames((prev) => new Set(prev).add(candidate.name));
      onInstalled();
    } catch (err) {
      setError(
        err instanceof Error && err.message
          ? err.message
          : t("botPanel.customSkills.installFailed"),
      );
    } finally {
      setBusy(false);
    }
  };

  /**
   * One-click path: install + enable straight from the source URL the
   * owner pasted (the preview response does not carry the URL back).
   * Only offered in link mode — paste/file previews have no URL for
   * the route to re-run its pipeline against. Shield-blocked
   * candidates still come back rejected and install nothing.
   */
  const installAndEnable = async (candidate: SkillReview) => {
    const sourceUrl = url.trim();
    if (sourceUrl === "") return;
    setBusy(true);
    setError(null);
    try {
      const result = await installCustomSkillOneClick(bot.id, sourceUrl);
      if (result.installed.includes(candidate.name)) {
        setEnabledNames((prev) => new Set(prev).add(candidate.name));
        onInstalled();
      } else {
        const rejected = result.rejected.find((r) => r.name === candidate.name);
        setError(
          rejected?.reason ? rejected.reason : t("botPanel.customSkills.installFailed"),
        );
      }
    } catch (err) {
      setError(
        err instanceof Error && err.message
          ? err.message
          : t("botPanel.customSkills.installFailed"),
      );
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="botpanel-dialog-overlay" onClick={onClose}>
      <div
        className="botpanel-dialog"
        role="dialog"
        aria-modal="true"
        aria-label={t("botPanel.customSkills.addTitle")}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="botpanel-dialog-head">
          <h3 className="botpanel-dialog-title">
            {t("botPanel.customSkills.addTitle")}
          </h3>
          <button
            type="button"
            className="botpanel-close"
            onClick={onClose}
            aria-label={t("common.close")}
          >
            <X size={16} />
          </button>
        </div>
        <div className="botpanel-dialog-body">
          {!preview && (
            <>
              <div
                className="botpanel-skill-modes"
                role="tablist"
                aria-label={t("botPanel.customSkills.addTitle")}
              >
                {(["link", "paste", "file"] as const).map((m) => (
                  <button
                    key={m}
                    type="button"
                    role="tab"
                    aria-selected={mode === m}
                    className={`botpanel-skill-mode${mode === m ? " is-active" : ""}`}
                    onClick={() => setMode(m)}
                  >
                    {t(`botPanel.customSkills.mode${m.charAt(0).toUpperCase()}${m.slice(1)}`)}
                  </button>
                ))}
              </div>

              {mode === "link" && (
                <div className="botpanel-field">
                  <input
                    className="botpanel-input"
                    type="url"
                    value={url}
                    onChange={(e) => setUrl(e.target.value)}
                    placeholder={t("botPanel.customSkills.linkPlaceholder")}
                    aria-label={t("botPanel.customSkills.modeLink")}
                  />
                  <p className="botpanel-field-hint">
                    {t("botPanel.customSkills.linkHint")}
                  </p>
                  <p className="botpanel-field-hint">
                    {t("botPanel.customSkills.trustNote")}
                  </p>
                </div>
              )}
              {mode === "paste" && (
                <div className="botpanel-field">
                  <textarea
                    className="botpanel-textarea"
                    rows={10}
                    value={text}
                    onChange={(e) => setText(e.target.value)}
                    placeholder={t("botPanel.customSkills.pastePlaceholder")}
                    aria-label={t("botPanel.customSkills.modePaste")}
                  />
                </div>
              )}
              {mode === "file" && (
                <div className="botpanel-field">
                  <div className="botpanel-skill-pickrow">
                    <button
                      type="button"
                      className="botpanel-edit-btn"
                      onClick={() => fileInputRef.current?.click()}
                    >
                      {t("botPanel.customSkills.pickFile")}
                    </button>
                    <button
                      type="button"
                      className="botpanel-edit-btn"
                      onClick={() => folderInputRef.current?.click()}
                    >
                      {t("botPanel.customSkills.pickFolder")}
                    </button>
                  </div>
                  <input
                    ref={fileInputRef}
                    type="file"
                    accept=".md,text/markdown,text/plain"
                    hidden
                    onChange={(e) => {
                      void pickFiles(e.target.files, false);
                      e.target.value = "";
                    }}
                  />
                  <input
                    ref={folderInputRef}
                    type="file"
                    hidden
                    {...({ webkitdirectory: "" } as Record<string, string>)}
                    onChange={(e) => {
                      void pickFiles(e.target.files, true);
                      e.target.value = "";
                    }}
                  />
                  {pickedNote && (
                    <p className="botpanel-field-hint">{pickedNote}</p>
                  )}
                </div>
              )}

              {error && <p className="botpanel-note">{error}</p>}
              <div className="botpanel-dialog-edit">
                <button
                  type="button"
                  className="botpanel-save-btn"
                  disabled={!canFetch}
                  onClick={() => void fetchReview()}
                >
                  {busy
                    ? t("botPanel.customSkills.fetching")
                    : t("botPanel.customSkills.fetchReview")}
                </button>
              </div>
            </>
          )}

          {preview && (
            <>
              <p className="botpanel-note">
                {t("botPanel.customSkills.reviewFrom")}: {preview.source}
              </p>
              <p className="botpanel-field-hint">
                {t("botPanel.customSkills.reviewNote")}
              </p>
              {preview.candidates.map((candidate) => (
                <div key={candidate.name} className="botpanel-skill-review">
                  <div className="botpanel-skill-main">
                    <span className="botpanel-skill-name">{candidate.name}</span>
                    {candidate.description && (
                      <span className="botpanel-skill-desc">
                        {candidate.description}
                      </span>
                    )}
                  </div>
                  <SkillReviewDetails review={candidate} t={t} />
                  {enabledNames.has(candidate.name) ? (
                    <p className="botpanel-note">
                      {t("botPanel.customSkills.installedEnabled")}
                    </p>
                  ) : installedNames.has(candidate.name) ? (
                    <p className="botpanel-note">
                      {t("botPanel.customSkills.installedDisabled")}
                    </p>
                  ) : (
                    <>
                      <button
                        type="button"
                        className="botpanel-save-btn"
                        disabled={busy || !preview.preview_id}
                        onClick={() => void install(candidate)}
                      >
                        {t("botPanel.customSkills.install")}
                      </button>
                      {mode === "link" && url.trim() !== "" && (
                        <button
                          type="button"
                          className="botpanel-save-btn"
                          disabled={busy}
                          onClick={() => void installAndEnable(candidate)}
                        >
                          {t("botPanel.customSkills.installAndEnable")}
                        </button>
                      )}
                    </>
                  )}
                </div>
              ))}
              {preview.rejected.map((rej, i) => (
                <div
                  key={`${rej.folder ?? rej.name ?? "x"}-${i}`}
                  className="botpanel-skill-review is-rejected"
                >
                  <div className="botpanel-skill-main">
                    <span className="botpanel-skill-name">
                      {rej.name ?? rej.folder ?? t("botPanel.customSkills.unknownSkill")}
                    </span>
                    <span className="botpanel-skill-desc">
                      {t("botPanel.customSkills.rejected")}
                    </span>
                  </div>
                  {rej.errors.map((e) => (
                    <p key={e} className="botpanel-skill-finding is-block">
                      {e}
                    </p>
                  ))}
                  {rej.findings.map((f, j) => (
                    <p
                      key={`${f.label}-${j}`}
                      className={`botpanel-skill-finding is-${f.severity}`}
                    >
                      {f.label}
                      {f.file ? ` — ${f.file}` : ""}
                    </p>
                  ))}
                </div>
              ))}
              {error && <p className="botpanel-note">{error}</p>}
              <div className="botpanel-dialog-edit">
                <button
                  type="button"
                  className="botpanel-edit-btn"
                  onClick={() => {
                    setPreview(null);
                    setInstalledNames(new Set());
                    setEnabledNames(new Set());
                  }}
                >
                  {t("botPanel.customSkills.back")}
                </button>
              </div>
            </>
          )}
        </div>
      </div>
    </div>
  );
}

function SkillReviewDetails({
  review,
  t,
}: {
  review: SkillReview;
  t: (key: string, params?: Record<string, string | number>) => string;
}) {
  return (
    <div className="botpanel-skill-details">
      {review.license && (
        <p className="botpanel-skill-meta">
          {t("botPanel.customSkills.license")}: {review.license}
        </p>
      )}
      {review.compatibility && (
        <p className="botpanel-skill-meta">
          {t("botPanel.customSkills.compatibility")}: {review.compatibility}
        </p>
      )}
      {review.allowed_tools && (
        <p className="botpanel-skill-meta">
          {t("botPanel.customSkills.allowedTools")}: {review.allowed_tools}
        </p>
      )}
      {review.file_paths.length > 0 && (
        <p className="botpanel-skill-meta">
          {t("botPanel.customSkills.files")}: {review.file_paths.join(", ")}
        </p>
      )}
      {review.skipped.map((s) => (
        <p key={s} className="botpanel-skill-meta">
          {t("botPanel.customSkills.skipped")}: {s}
        </p>
      ))}
      {review.notes.map((n) => (
        <p key={n} className="botpanel-skill-finding is-note">
          {n}
        </p>
      ))}
      {review.findings.length === 0 ? (
        <p className="botpanel-skill-finding is-clear">
          {t("botPanel.customSkills.noFindings")}
        </p>
      ) : (
        review.findings.map((f, j) => (
          <p
            key={`${f.label}-${j}`}
            className={`botpanel-skill-finding is-${f.severity}`}
          >
            {f.label}
            {f.file ? ` — ${f.file}` : ""}
          </p>
        ))
      )}
    </div>
  );
}
