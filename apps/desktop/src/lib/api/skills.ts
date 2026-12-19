import { getJson, isRecord, reqString, stringList, sendJson, isStringArray } from "./http";

/* ---------------- Skill marketplace (DiasMarketplace skills.json) ------ */
export interface SkillMarketEntry {
  name: string;
  publisher: string;
  description: string;
  license: string;
  category: string;
  source: string;
  kind: 'skill' | 'pack';
}

/** GET /api/skills/marketplace — the catalog repo's skills section. */
export function getSkillMarketplace(): Promise<{ skills: SkillMarketEntry[]; error?: string }> {
  return getJson('/api/skills/marketplace', (v) => {
    if (!isRecord(v) || !Array.isArray(v.skills)) throw new Error('malformed response: /api/skills/marketplace');
    return {
      skills: v.skills.filter(isRecord).map((s) => ({
        name: reqString(s.name, 'skills.marketplace.name'),
        publisher: typeof s.publisher === 'string' ? s.publisher : '',
        description: typeof s.description === 'string' ? s.description : '',
        license: typeof s.license === 'string' ? s.license : '',
        category: typeof s.category === 'string' ? s.category : '',
        source: reqString(s.source, 'skills.marketplace.source'),
        kind: (s.kind === 'pack' ? 'pack' : 'skill') as 'skill' | 'pack',
      })),
      ...(typeof v.error === 'string' ? { error: v.error } : {}),
    };
  });
}

/* ------------------------------------------------------------------ */
/* Per-bot custom skills ("add a skill from anywhere")                 */
/* ------------------------------------------------------------------ */
export interface BotCustomSkill {
  name: string;
  description: string;
  source: string;
  installed_at: number;
  enabled: boolean;
  file_count: number;
}

export interface SkillReviewFinding {
  severity: 'block' | 'warn';
  label: string;
  file: string | null;
}

export interface SkillReview {
  name: string;
  description: string;
  license: string | null;
  compatibility: string | null;
  allowed_tools: string | null;
  file_paths: string[];
  notes: string[];
  findings: SkillReviewFinding[];
  skipped: string[];
}

export interface RejectedSkillCandidate {
  name: string | null;
  folder: string | null;
  errors: string[];
  findings: SkillReviewFinding[];
}

export interface SkillPreview {
  preview_id: string | null;
  source: string;
  candidates: SkillReview[];
  rejected: RejectedSkillCandidate[];
}

function parseSkillFinding(v: unknown): SkillReviewFinding {
  if (!isRecord(v)) throw new Error('malformed response: skill finding');
  return {
    severity: v.severity === 'block' ? 'block' : 'warn',
    label: reqString(v.label, 'skill.finding.label'),
    file: typeof v.file === 'string' ? v.file : null,
  };
}

function parseBotCustomSkill(v: unknown): BotCustomSkill {
  if (!isRecord(v)) throw new Error('malformed response: custom skill');
  return {
    name: reqString(v.name, 'customSkill.name'),
    description: typeof v.description === 'string' ? v.description : '',
    source: typeof v.source === 'string' ? v.source : '',
    installed_at: typeof v.installed_at === 'number' ? v.installed_at : 0,
    enabled: v.enabled === true,
    file_count: typeof v.file_count === 'number' ? v.file_count : 0,
  };
}

function parseSkillPreview(v: unknown): SkillPreview {
  if (!isRecord(v)) throw new Error('malformed response: skill preview');
  const candidates = Array.isArray(v.candidates)
    ? v.candidates.map((c) => {
        if (!isRecord(c)) throw new Error('malformed response: skill candidate');
        return {
          name: reqString(c.name, 'skill.candidate.name'),
          description: typeof c.description === 'string' ? c.description : '',
          license: typeof c.license === 'string' ? c.license : null,
          compatibility: typeof c.compatibility === 'string' ? c.compatibility : null,
          allowed_tools: typeof c.allowed_tools === 'string' ? c.allowed_tools : null,
          file_paths: Array.isArray(c.files)
            ? c.files
                .filter(isRecord)
                .map((f) => reqString(f.path, 'skill.candidate.file.path'))
            : [],
          notes: stringList(c.notes),
          findings: Array.isArray(c.findings) ? c.findings.map(parseSkillFinding) : [],
          skipped: stringList(c.skipped),
        } as SkillReview;
      })
    : [];
  const rejected = Array.isArray(v.rejected)
    ? v.rejected.map((r) => {
        if (!isRecord(r)) throw new Error('malformed response: rejected candidate');
        return {
          name: typeof r.name === 'string' ? r.name : null,
          folder: typeof r.folder === 'string' ? r.folder : null,
          errors: stringList(r.errors),
          findings: Array.isArray(r.findings) ? r.findings.map(parseSkillFinding) : [],
        } as RejectedSkillCandidate;
      })
    : [];
  return {
    preview_id: typeof v.preview_id === 'string' ? v.preview_id : null,
    source: typeof v.source === 'string' ? v.source : '',
    candidates,
    rejected,
  };
}

/** GET /api/bots/{id}/custom-skills — skills installed on THIS bot only. */
export function getBotCustomSkills(botId: string): Promise<BotCustomSkill[]> {
  return getJson(`/api/bots/${encodeURIComponent(botId)}/custom-skills`, (v) => {
    if (!isRecord(v) || !Array.isArray(v.skills)) {
      throw new Error('malformed response: /custom-skills');
    }
    return v.skills.map(parseBotCustomSkill);
  });
}

export type SkillPreviewInput =
  | { url: string }
  | { text: string }
  | { local_path: string }
  | { files: Array<{ path: string; content: string }>; folder?: string };

/** POST /api/bots/{id}/custom-skills/preview — fetch + validate + scan. */
export function previewBotCustomSkill(
  botId: string,
  input: SkillPreviewInput,
): Promise<SkillPreview> {
  return sendJson(
    'POST',
    `/api/bots/${encodeURIComponent(botId)}/custom-skills/preview`,
    parseSkillPreview,
    input,
  );
}

/** POST /api/bots/{id}/custom-skills/install — installs DISABLED. */
export function installBotCustomSkill(
  botId: string,
  previewId: string,
  name: string,
): Promise<BotCustomSkill> {
  return sendJson(
    'POST',
    `/api/bots/${encodeURIComponent(botId)}/custom-skills/install`,
    parseBotCustomSkill,
    { preview_id: previewId, name },
  );
}

/** Result of the skill 1-click install route. */
export interface CustomSkillOneClickResult {
  installed: string[];
  rejected: Array<{ name?: string; reason: string }>;
}

/**
 * Install + enable every passing candidate from a skill source URL in
 * one step (same preview/stage/scan pipeline as the staged flow —
 * shield-blocked candidates still come back rejected):
 * POST /api/bots/{id}/custom-skills/install-oneclick.
 */
export function installCustomSkillOneClick(
  botId: string,
  url: string,
): Promise<CustomSkillOneClickResult> {
  return sendJson(
    'POST',
    `/api/bots/${encodeURIComponent(botId)}/custom-skills/install-oneclick`,
    (v) => {
      if (!isRecord(v)) throw new Error('malformed response: /custom-skills/install-oneclick');
      return {
        installed: Array.isArray(v.installed)
          ? v.installed
              .map((s) => (typeof s === "string" ? s : isRecord(s) && typeof s.name === "string" ? s.name : null))
              .filter((s): s is string => s !== null)
          : [],
        rejected: Array.isArray(v.rejected)
          ? v.rejected.filter(isRecord).map((r) => ({
              ...(typeof r.name === "string" ? { name: r.name } : {}),
              reason:
                typeof r.reason === "string"
                  ? r.reason
                  : Array.isArray(r.errors) && isStringArray(r.errors)
                    ? r.errors.join("; ")
                    : "",
            }))
          : [],
      };
    },
    { url },
  );
}

/** POST /api/bots/{id}/custom-skills/{name}/enabled */
export function setBotCustomSkillEnabled(
  botId: string,
  name: string,
  enabled: boolean,
): Promise<BotCustomSkill> {
  return sendJson(
    'POST',
    `/api/bots/${encodeURIComponent(botId)}/custom-skills/${encodeURIComponent(name)}/enabled`,
    parseBotCustomSkill,
    { enabled },
  );
}

/** DELETE /api/bots/{id}/custom-skills/{name} */
export function removeBotCustomSkill(botId: string, name: string): Promise<void> {
  return sendJson(
    'DELETE',
    `/api/bots/${encodeURIComponent(botId)}/custom-skills/${encodeURIComponent(name)}`,
    () => undefined,
  );
}

/**
 * Stage a marketplace skill through the EXISTING pipeline
 * (POST /api/skills/install or /install-pack): clone → security
 * scan → staging. Nothing is installed until approveStagedSkill.
 * Returns the staged skill names.
 */
export function stageMarketplaceSkill(entry: SkillMarketEntry): Promise<string[]> {
  const path = entry.kind === 'pack' ? '/api/skills/install-pack' : '/api/skills/install';
  return sendJson('POST', path, (v) => {
    if (!isRecord(v) || v.ok !== true) throw new Error(`malformed response: ${path}`);
    if (entry.kind === 'pack') {
      return Array.isArray(v.staged_skills)
        ? v.staged_skills.filter(isRecord).map((s) => reqString(s.name, 'skills.pack.staged.name'))
        : [];
    }
    return [reqString(v.name, 'skills.install.name')];
  }, { source: entry.source });
}

/** Approve one staged skill (the pipeline's human gate): POST /api/skills/staging/{name}/approve. */
export function approveStagedSkill(name: string): Promise<void> {
  return sendJson('POST', `/api/skills/staging/${encodeURIComponent(name)}/approve`, (v) => {
    if (!isRecord(v)) throw new Error('malformed response: skills staging approve');
  }, {});
}

/** One skill waiting in the staging area (GET /api/skills/staging). */
export interface StagedSkillInfo {
  name: string;
  source: string;
  staged_at: number;
  scan_verdict: string;
  scan_findings: string[];
}

function parseStagedSkills(v: unknown): StagedSkillInfo[] {
  if (!isRecord(v) || !Array.isArray(v.skills)) throw new Error('malformed response: /api/skills/staging');
  return v.skills.filter(isRecord).map((s) => ({
    name: reqString(s.name, 'staging.name'),
    source: typeof s.source === 'string' ? s.source : '',
    staged_at: typeof s.staged_at === 'number' ? s.staged_at : 0,
    scan_verdict: typeof s.scan_verdict === 'string' ? s.scan_verdict : '',
    scan_findings: Array.isArray(s.scan_findings) ? s.scan_findings.filter((f): f is string => typeof f === 'string') : [],
  }));
}

/** GET /api/skills/staging — every staged skill awaiting the owner's review (the Learnings queue). */
export function getStagedSkills(): Promise<StagedSkillInfo[]> {
  return getJson('/api/skills/staging', parseStagedSkills);
}

/** Reject one staged skill (deletes the staged files): POST /api/skills/staging/{name}/reject. */
export function rejectStagedSkill(name: string): Promise<void> {
  return sendJson('POST', `/api/skills/staging/${encodeURIComponent(name)}/reject`, (v) => {
    if (!isRecord(v)) throw new Error('malformed response: skills staging reject');
  }, {});
}

/* ---------------- Learned lessons (closed learning loop) ---------------- */

/** One durable per-bot lesson, as served by GET /api/bots/{id}/lessons. */
export interface BotLesson {
  id: string;
  text: string;
  kind: string;
  status: 'draft' | 'active' | 'archived' | string;
  source: string;
  tags: string[];
  created_at: number;
  updated_at: number;
  last_used_at: number;
  use_count: number;
  confidence: number;
}

/** A bot's lessons plus its learning on/off state. */
export interface BotLessonsResult {
  bot_id: string;
  learning_enabled: boolean;
  lessons: BotLesson[];
}

function parseBotLessons(v: unknown): BotLessonsResult {
  if (!isRecord(v) || !Array.isArray(v.lessons)) throw new Error('malformed response: /api/bots/{id}/lessons');
  return {
    bot_id: typeof v.bot_id === 'string' ? v.bot_id : '',
    learning_enabled: v.learning_enabled !== false,
    lessons: v.lessons.filter(isRecord).map((l) => ({
      id: reqString(l.id, 'lessons.id'),
      text: typeof l.text === 'string' ? l.text : '',
      kind: typeof l.kind === 'string' ? l.kind : '',
      status: typeof l.status === 'string' ? l.status : '',
      source: typeof l.source === 'string' ? l.source : '',
      tags: Array.isArray(l.tags) ? l.tags.filter((t): t is string => typeof t === 'string') : [],
      created_at: typeof l.created_at === 'number' ? l.created_at : 0,
      updated_at: typeof l.updated_at === 'number' ? l.updated_at : 0,
      last_used_at: typeof l.last_used_at === 'number' ? l.last_used_at : 0,
      use_count: typeof l.use_count === 'number' ? l.use_count : 0,
      confidence: typeof l.confidence === 'number' ? l.confidence : 0,
    })),
  };
}

/** GET /api/bots/{id}/lessons — every lesson this bot has learned, plus its learning switch. */
export function getBotLessons(botId: string): Promise<BotLessonsResult> {
  return getJson(`/api/bots/${encodeURIComponent(botId)}/lessons`, parseBotLessons);
}

/** Approve a draft lesson so it can be injected into future turns. */
export function approveBotLesson(botId: string, lessonId: string): Promise<void> {
  return sendJson('POST', `/api/bots/${encodeURIComponent(botId)}/lessons/${encodeURIComponent(lessonId)}/approve`, (v) => {
    if (!isRecord(v)) throw new Error('malformed response: lesson approve');
  }, {});
}

/** Reject a draft lesson (deletes it; it can never be injected). */
export function rejectBotLesson(botId: string, lessonId: string): Promise<void> {
  return sendJson('POST', `/api/bots/${encodeURIComponent(botId)}/lessons/${encodeURIComponent(lessonId)}/reject`, (v) => {
    if (!isRecord(v)) throw new Error('malformed response: lesson reject');
  }, {});
}

/** Delete one lesson of any status. */
export function deleteBotLesson(botId: string, lessonId: string): Promise<void> {
  return sendJson('DELETE', `/api/bots/${encodeURIComponent(botId)}/lessons/${encodeURIComponent(lessonId)}`, (v) => {
    if (!isRecord(v)) throw new Error('malformed response: lesson delete');
  });
}

/** Switch learning on/off for one bot (POST /api/bots/{id}/learning). */
export function setBotLearning(botId: string, enabled: boolean): Promise<void> {
  return sendJson('POST', `/api/bots/${encodeURIComponent(botId)}/learning`, (v) => {
    if (!isRecord(v)) throw new Error('malformed response: bot learning');
  }, { enabled });
}
