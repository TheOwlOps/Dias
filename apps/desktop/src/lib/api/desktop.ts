import { getJson, isRecord, sendJson } from "./http";

export interface DesktopStatus {
  paused: boolean;
  permissions: Record<string, 'allow' | 'deny'>;
}

export interface DesktopPreview {
  image_base64: string;
  mime: string;
  width: number;
  height: number;
  bytes: number;
  paused: boolean;
}

export interface DesktopElementInfo {
  element_id: string;
  name: string;
  control_type: string;
  automation_id: string;
  bounds: [number, number, number, number];
  center: [number, number];
}

/** GET /api/desktop/elements — accessibility snapshot for the Skydive overlay. */
export function getDesktopElements(): Promise<DesktopElementInfo[]> {
  return getJson('/api/desktop/elements', (v) => {
    if (!isRecord(v) || !isRecord(v.snapshot) || !Array.isArray(v.snapshot.elements)) {
      return [];
    }
    return v.snapshot.elements.filter(isRecord).map((e) => ({
      element_id: typeof e.element_id === 'string' ? e.element_id : '',
      name: typeof e.name === 'string' ? e.name : '',
      control_type: typeof e.control_type === 'string' ? e.control_type : '',
      automation_id: typeof e.automation_id === 'string' ? e.automation_id : '',
      bounds: (Array.isArray(e.bounds) ? e.bounds : [0, 0, 0, 0]) as [number, number, number, number],
      center: (Array.isArray(e.center) ? e.center : [0, 0]) as [number, number],
    }));
  });
}

export interface SkydiveSessionInfo {
  app?: { name: string; index: number; total: number; status: string; at: number };
  paused?: boolean;
  pointer?: [number, number, number];
  active: boolean;
  teach: boolean;
  actions: number;
  blocked: number;
}

function parseAppProgress(v: unknown): SkydiveSessionInfo["app"] {
  if (!isRecord(v)) return;
  const { name, index, total, status, at } = v;
  if (typeof name === "string" && typeof index === "number" && typeof total === "number" &&
      index >= 1 && index <= total && total <= 8 && typeof status === "string" && typeof at === "number") {
    return { name, index, total, status, at };
  }
}

function parseSkydiveSession(v: unknown): SkydiveSessionInfo {
  const s = isRecord(v) && isRecord(v.session) ? v.session : {};
  return {
    app: parseAppProgress(s.app_progress),
    paused: s.paused === true,
    pointer: Array.isArray(s.pointer) && s.pointer.length === 3 && s.pointer.every(Number.isFinite)
      ? [s.pointer[0], s.pointer[1], s.pointer[2]] : undefined,
    active: s.active === true,
    teach: s.teach === true,
    actions: typeof s.actions === 'number' ? s.actions : 0,
    blocked: typeof s.blocked === 'number' ? s.blocked : 0,
  };
}

export function skydiveStart(botId: string, teach: boolean, badge?: string, animate?: boolean): Promise<SkydiveSessionInfo> {
  return sendJson('POST', '/api/desktop/skydive/start', parseSkydiveSession, { bot_id: botId, teach, badge, animate });
}

export function skydiveStop(): Promise<SkydiveSessionInfo> {
  return sendJson('POST', '/api/desktop/skydive/stop', parseSkydiveSession, {});
}

export function skydiveSetTeach(teach: boolean): Promise<SkydiveSessionInfo> {
  return sendJson('POST', '/api/desktop/skydive/teach', parseSkydiveSession, { teach });
}

export function skydiveStatus(): Promise<SkydiveSessionInfo> {
  return getJson('/api/desktop/skydive/status', parseSkydiveSession);
}

export function getDesktopStatus(): Promise<DesktopStatus> {
  return getJson('/api/desktop/status', (v) => {
    if (!isRecord(v)) throw new Error('malformed response: /api/desktop/status');
    const perms: Record<string, 'allow' | 'deny'> = {};
    if (isRecord(v.permissions)) {
      for (const [k, val] of Object.entries(v.permissions)) {
        perms[k] = val === 'deny' ? 'deny' : 'allow';
      }
    }
    return { paused: v.paused === true, permissions: perms };
  });
}

export function setDesktopKillSwitch(paused: boolean): Promise<{ paused: boolean }> {
  return sendJson(
    'POST',
    '/api/desktop/kill-switch',
    (v) => ({ paused: isRecord(v) && v.paused === true }),
    { paused },
  );
}

export function updateDesktopPermissions(
  permissions: Record<string, 'allow' | 'deny'>,
): Promise<Record<string, 'allow' | 'deny'>> {
  return sendJson(
    'PUT',
    '/api/desktop/permissions',
    (v) => {
      const perms: Record<string, 'allow' | 'deny'> = {};
      if (isRecord(v) && isRecord(v.permissions)) {
        for (const [k, val] of Object.entries(v.permissions)) {
          perms[k] = val === 'deny' ? 'deny' : 'allow';
        }
      }
      return perms;
    },
    { permissions },
  );
}

export function captureDesktopPreview(): Promise<DesktopPreview> {
  return sendJson('POST', '/api/desktop/screenshot', (v) => {
    if (!isRecord(v) || !isRecord(v.preview)) throw new Error('malformed response: /api/desktop/screenshot');
    const p = v.preview;
    return {
      image_base64: typeof p.image_base64 === 'string' ? p.image_base64 : '',
      mime: typeof p.mime === 'string' ? p.mime : 'image/png',
      width: typeof p.width === 'number' ? p.width : 0,
      height: typeof p.height === 'number' ? p.height : 0,
      bytes: typeof p.bytes === 'number' ? p.bytes : 0,
      paused: p.paused === true,
    };
  }, {});
}

export interface CuaStatusInfo {
  reachable: boolean;
  docker_available: boolean;
  config: {
    endpoint: string;
    docker_image: string;
    container_name: string | null;
    has_api_key: boolean;
    vnc_url: string | null;
  };
}

export function getCuaStatus(): Promise<CuaStatusInfo> {
  return getJson('/api/cua/status', (v) => {
    if (!isRecord(v)) throw new Error('malformed response: /api/cua/status');
    const c = isRecord(v.config) ? v.config : {};
    return {
      reachable: v.reachable === true,
      docker_available: v.docker_available === true,
      config: {
        endpoint: typeof c.endpoint === 'string' ? c.endpoint : 'http://127.0.0.1:3211',
        docker_image: typeof c.docker_image === 'string' ? c.docker_image : 'trycua/cua-xfce:latest',
        container_name: typeof c.container_name === 'string' ? c.container_name : null,
        has_api_key: c.has_api_key === true,
        vnc_url: typeof c.vnc_url === 'string' ? c.vnc_url : null,
      },
    };
  });
}

export function saveCuaConfig(patch: {
  endpoint?: string;
  docker_image?: string;
  container_name?: string | null;
  api_key?: string | null;
  vnc_url?: string | null;
}): Promise<CuaStatusInfo['config']> {
  return sendJson(
    'PUT',
    '/api/cua/config',
    (v) => {
      const c = isRecord(v) && isRecord(v.config) ? v.config : {};
      return {
        endpoint: typeof c.endpoint === 'string' ? c.endpoint : 'http://127.0.0.1:3211',
        docker_image: typeof c.docker_image === 'string' ? c.docker_image : 'trycua/cua-xfce:latest',
        container_name: typeof c.container_name === 'string' ? c.container_name : null,
        has_api_key: c.has_api_key === true,
        vnc_url: typeof c.vnc_url === 'string' ? c.vnc_url : null,
      };
    },
    patch,
  );
}

export function startCuaSandbox(dockerImage?: string): Promise<{ ok: boolean; vnc_url: string | null }> {
  return sendJson(
    'POST',
    '/api/cua/sandbox/start',
    (v) => {
      const sb = isRecord(v) && isRecord(v.sandbox) ? v.sandbox : null;
      return {
        ok: isRecord(v) && v.ok === true,
        vnc_url: sb && typeof sb.vnc_url === 'string' ? sb.vnc_url : null,
      };
    },
    dockerImage ? { docker_image: dockerImage } : {},
  );
}

export function stopCuaSandbox(): Promise<{ ok: boolean }> {
  return sendJson(
    'POST',
    '/api/cua/sandbox/stop',
    (v) => ({ ok: isRecord(v) && v.ok === true }),
    {},
  );
}

export interface CodeExecResult {
  language: string;
  sandbox_used?: string;
  exit_code: number;
  success: boolean;
  duration_ms: number;
  stdout: string;
  stderr: string;
  artifacts: Array<{ path: string; bytes: number }>;
  error?: string;
}

/** POST /api/tools/run — invoke `code_exec` directly from the Studio drawer. */
export function runStudioCode(
  language: 'python' | 'javascript' | 'shell',
  code: string,
  sandbox: 'host' | 'docker' | 'auto' = 'host',
): Promise<CodeExecResult> {
  return sendJson(
    'POST',
    '/api/tools/run',
    (v) => {
      if (!isRecord(v)) throw new Error('malformed response: /api/tools/run');
      const r = isRecord(v.result) ? v.result : v;
      const arts = Array.isArray(r.artifacts)
        ? r.artifacts.filter(isRecord).map((a) => ({
            path: typeof a.path === 'string' ? a.path : '',
            bytes: typeof a.bytes === 'number' ? a.bytes : 0,
          }))
        : [];
      return {
        language: typeof r.language === 'string' ? r.language : language,
        sandbox_used: typeof r.sandbox_used === 'string' ? r.sandbox_used : undefined,
        exit_code: typeof r.exit_code === 'number' ? r.exit_code : -1,
        success: r.success === true,
        duration_ms: typeof r.duration_ms === 'number' ? r.duration_ms : 0,
        stdout: typeof r.stdout === 'string' ? r.stdout : '',
        stderr: typeof r.stderr === 'string' ? r.stderr : '',
        artifacts: arts,
        error: typeof r.error === 'string' ? r.error : typeof v.error === 'string' ? v.error : undefined,
      };
    },
    { name: 'code_exec', args: { language, code, sandbox } },
  );
}
