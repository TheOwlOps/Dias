// MessageParts.tsx — chat message rendering primitives for Boom desktop UI.
// Staged: message-parts/components/MessageParts.tsx  |  Mirrors: boom-desktop/src/components/MessageParts.tsx
// Integration: pnpm add react-markdown remark-gfm
// Animation classes (keyframes live in shared animations.css, NOT defined here):
//   msg-appear (message mount), toolcall-pulse (tool running state)
// Team-chat skin: row/avatar/name/time classes live in ../styles/teamchat.css
//   (prefix `tc-`). MessageBubble renders content only — the row chrome
//   (avatar, sender name, timestamp) is owned by ChatView.
// Security: no dangerouslySetInnerHTML. react-markdown runs without rehype-raw,
// so raw HTML in model output is escaped, never injected.

import { createContext, memo, useCallback, useContext, useEffect, useRef, useState } from 'react';
import ReactMarkdown, { type Components } from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { Check, Copy, Download, RotateCcw, XCircle } from 'lucide-react';
import { MermaidDiagram } from './MermaidDiagram';
import type { ChatMessage } from '../lib/types';
import { useLanguage } from '../lib/language';
import { PageLinkCards } from './PageCard';
import { isAudioAttachment, VoiceMemoPlayer } from './VoiceMemoPlayer';

const MONO = "'JetBrains Mono', monospace";
const BODY = "'Work Sans', sans-serif";

const ghostBtn: React.CSSProperties = {
  display: 'inline-flex', alignItems: 'center', gap: 6, background: 'transparent',
  border: '1px solid var(--border)', borderRadius: 8, padding: '4px 10px',
  fontSize: 12, fontFamily: BODY, color: 'var(--muted)', cursor: 'pointer',
};

/**
 * When true, code blocks rendered below this provider hide their
 * copy/download actions. `mdComponents` is a static object, so it cannot
 * receive MessageBubble's `streaming` prop directly — MessageBubble
 * provides this context from `streaming` and CodeBlock consumes it, so a
 * half-streamed block shows its header strip (language label only) and
 * gains its actions once the message settles.
 */
export const CodeActionsHiddenContext = createContext(false);

/** Code blocks longer than this many lines gain a line-number gutter. */
const LINE_NUMBER_THRESHOLD = 20;

/** Copied feedback ("Copied" text + check) stays visible this long. */
const COPIED_REVERT_MS = 2000;

/**
 * Code-block background resolves through --im-code-bg so older skins can
 * darken code inside bot messages; falls back to --surface-2 everywhere
 * else (callers that never set it).
 */
export function CodeBlock({ code, lang }: { code: string; lang?: string }) {
  const { t } = useLanguage();
  const hideActions = useContext(CodeActionsHiddenContext);
  const [copied, setCopied] = useState(false);
  const [selectHint, setSelectHint] = useState(false);
  const timer = useRef<number | null>(null);
  const codeRef = useRef<HTMLElement | null>(null);
  useEffect(() => () => { if (timer.current !== null) window.clearTimeout(timer.current); }, []);

  const lines = code.split('\n');
  const showLineNumbers = lines.length > LINE_NUMBER_THRESHOLD;

  const copy = useCallback(async () => {
    // Any new copy attempt is the "next interaction" that retires a
    // stale select-to-copy hint from a previous failure.
    setSelectHint(false);
    let ok = false;
    try {
      await navigator.clipboard.writeText(code);
      ok = true;
    } catch {
      // Clipboard API unavailable/denied (e.g. non-secure context):
      // fall through to the execCommand path below.
    }
    if (!ok) {
      try {
        const ta = document.createElement('textarea'); // fallback for non-secure contexts
        ta.value = code;
        document.body.appendChild(ta);
        ta.select();
        ok = document.execCommand('copy');
        document.body.removeChild(ta);
      } catch {
        ok = false;
      }
    }
    if (ok) {
      setCopied(true);
      if (timer.current !== null) window.clearTimeout(timer.current);
      timer.current = window.setTimeout(() => setCopied(false), COPIED_REVERT_MS);
      return;
    }
    // Both programmatic paths failed: select the rendered code text so
    // the user can copy it manually, and say so in the header + live
    // region. The selection targets the <code> element only, so the
    // line-number gutter (a sibling, aria-hidden) is never included.
    try {
      const el = codeRef.current;
      const selection = typeof window !== 'undefined' ? window.getSelection() : null;
      if (el && selection) {
        const range = document.createRange();
        range.selectNodeContents(el);
        selection.removeAllRanges();
        selection.addRange(range);
      }
    } catch {
      // Selection is best-effort; the hint below still explains the state.
    }
    setCopied(false);
    setSelectHint(true);
  }, [code]);

  const download = useCallback(() => {
    setSelectHint(false);
    const ext = (lang ?? 'txt').replace(/[^a-z0-9]/gi, '') || 'txt';
    const url = URL.createObjectURL(new Blob([code], { type: 'text/plain' }));
    const a = document.createElement('a');
    a.href = url;
    a.download = `code.${ext}`;
    a.click();
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
  }, [code, lang]);

  const iconBtn: React.CSSProperties = {
    display: 'inline-flex', alignItems: 'center', justifyContent: 'center',
    width: 30, height: 30, minWidth: 30, background: 'transparent', border: 'none',
    borderRadius: 7, color: 'var(--muted)', cursor: 'pointer',
  };

  // chat-grok pattern: an outer soft card holds the language label and
  // icon actions; the code itself sits on an inner white card.
  return (
    <div
      className="cb-block"
      // The select-to-copy hint lives "until the next interaction": any
      // further click inside the block retires it. The copy handler sets
      // the hint asynchronously (after its awaits), so this synchronous
      // bubble-phase clear never eats a freshly-set hint.
      onClick={() => { if (selectHint) setSelectHint(false); }}
      style={{ background: 'var(--im-code-bg, var(--surface-2))', borderRadius: 14, padding: 10, margin: '10px 0' }}
    >
      <div
        className="cb-header"
        style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', height: 34, boxSizing: 'border-box', padding: '0 4px', gap: 8, position: 'relative' }}
      >
        <span style={{ fontSize: 11, fontFamily: MONO, color: 'var(--muted)', flexShrink: 0 }}>{lang ?? 'code'}</span>
        {selectHint && !hideActions && (
          <span style={{ fontSize: 11, fontFamily: BODY, color: 'var(--muted)', flex: 1, minWidth: 0 }}>
            {t('chat.codeSelectToCopy')}
          </span>
        )}
        {/* Screen-reader announcements for the copy outcome: the visible
            "Copied" label / select hint are transient or easy to miss. */}
        <span aria-live="polite" aria-atomic="true" style={{ position: 'absolute', width: 1, height: 1, overflow: 'hidden', clip: 'rect(0 0 0 0)', whiteSpace: 'nowrap' }}>
          {copied ? t('chat.copied') : selectHint ? t('chat.codeSelectToCopy') : ''}
        </span>
        {!hideActions && (
          <span className="cb-actions" style={{ display: 'inline-flex', gap: 2, alignItems: 'center', flexShrink: 0 }}>
            <button type="button" onClick={download} aria-label={t('chat.downloadCode')} style={iconBtn}>
              <Download size={15} />
            </button>
            <button
              type="button" onClick={copy}
              aria-label={copied ? t('chat.copiedCode') : t('chat.copyCode')}
              style={{ ...iconBtn, width: copied ? 'auto' : 30, padding: copied ? '0 8px 0 6px' : 0, gap: 4, color: copied ? 'var(--success)' : 'var(--muted)' }}
            >
              {copied ? <Check size={15} /> : <Copy size={15} />}
              {copied && <span style={{ fontSize: 12, fontFamily: BODY }}>{t('chat.copied')}</span>}
            </button>
          </span>
        )}
      </div>
      <div style={{ background: 'var(--surface)', borderRadius: 10, overflow: 'hidden' }}>
        <div style={{ display: 'flex', alignItems: 'stretch' }}>
          {showLineNumbers && (
            <div
              className="cb-line-numbers"
              aria-hidden="true"
              style={{ fontFamily: MONO, fontSize: 13, lineHeight: 1.6, color: 'var(--muted)', textAlign: 'right', padding: '14px 0 14px 14px', userSelect: 'none', flexShrink: 0 }}
            >
              {lines.map((_, i) => (
                <div key={i} className="cb-line-number">{i + 1}</div>
              ))}
            </div>
          )}
          <pre style={{ margin: 0, padding: 14, overflowX: 'auto', fontFamily: MONO, fontSize: 13, lineHeight: 1.6, color: 'var(--text)', flex: 1, minWidth: 0 }}>
            <code ref={codeRef}>{code}</code>
          </pre>
        </div>
      </div>
    </div>
  );
}

// react-markdown overrides: fenced blocks -> CodeBlock, inline code -> mono chip, external links -> new tab.
export const mdComponents: Components = {
  pre({ children }) { return <>{children}</>; }, // CodeBlock renders its own <pre>
  code({ className, children }) {
    const match = /language-([\w-]+)/.exec(className ?? '');
    const raw = String(children ?? '').replace(/\n$/, '');
    if (!match && !raw.includes('\n')) {
      return (
        <code className={className} style={{ fontFamily: MONO, fontSize: '0.85em', background: 'var(--im-code-bg, var(--surface-2))', padding: '2px 6px', borderRadius: 6 }}>
          {children}
        </code>
      );
    }
    // ```mermaid fences render as process diagrams (Q2); the
    // component owns lazy loading, sanitization and the code-block
    // fallback for anything malformed.
    if (match?.[1] === 'mermaid') {
      return <MermaidDiagram code={raw} />;
    }
    return <CodeBlock code={raw} lang={match?.[1]} />;
  },
  a({ href, children }) {
    return <a href={href} target="_blank" rel="noopener noreferrer" style={{ color: 'var(--link, #5ea2ff)' }}>{children}</a>;
  },
};

/**
 * Message content (no chrome).
 *  - user: plain pre-wrapped text.
 *  - assistant: markdown rendered inline.
 * Renders both `tc-md` (team-chat skin, used by GroupChatView) and
 * `gc-md` (bubble skin, used by ChatView) so either parent stylesheet
 * can refine typography.
 *
 * Memoized: while a reply streams ChatView re-renders on every
 * frame; without memo every message (including expensive
 * react-markdown renders) would re-render too.
 *
 * `streaming` renders the same markdown for a partial text (the
 * caller auto-closes open constructs); link cards wait for the
 * settled message so a half-typed URL can't flash a broken card.
 */
export const MessageBubble = memo(function MessageBubble({
  message,
  streaming,
}: {
  message: ChatMessage;
  streaming?: boolean;
}) {
  const isUser = message.role === 'user';
  // Voice memos: audio attachments render as inline players above
  // the text; the message text (the transcript, or the honest
  // no-transcript note) renders as ordinary message text below them.
  const audioAttachments = (message.attachments ?? []).filter(
    isAudioAttachment,
  );
  const players = audioAttachments.map((att, i) => (
    <VoiceMemoPlayer key={`${att.name}-${i}`} attachment={att} />
  ));
  return isUser ? (
    <>
      {players}
      <div className="tc-user-text gc-user-text">{message.text}</div>
    </>
  ) : (
    <>
      {players}
      <div className="tc-md gc-md">
        {/* mdComponents is static and cannot see `streaming`; CodeBlock
            reads it from this context to hide copy/download mid-stream. */}
        <CodeActionsHiddenContext.Provider value={!!streaming}>
          <ReactMarkdown remarkPlugins={[remarkGfm]} components={mdComponents}>
            {message.text}
          </ReactMarkdown>
        </CodeActionsHiddenContext.Provider>
      </div>
      {!streaming && <PageLinkCards text={message.text} />}
    </>
  );
});

export function ErrorCard({ message, onRetry }: { message: string; onRetry?: () => void }) {
  const { t } = useLanguage();
  return (
    <div role="alert"
      style={{ display: 'flex', alignItems: 'center', gap: 10, background: 'rgba(239, 68, 68, 0.08)', border: '1px solid rgba(239, 68, 68, 0.35)', borderRadius: 10, padding: '10px 14px', margin: '8px 0' }}>
      <XCircle size={16} style={{ color: 'var(--danger)', flexShrink: 0 }} />
      <span style={{ flex: 1, fontSize: 14, fontFamily: BODY, lineHeight: 1.5, color: 'var(--text)' }}>{message}</span>
      {onRetry && (
        <button type="button" onClick={onRetry}
          style={{ ...ghostBtn, borderColor: 'rgba(239, 68, 68, 0.5)', color: 'var(--danger)', fontSize: 13, padding: '6px 12px', flexShrink: 0 }}>
          <RotateCcw size={13} />
          {t('chat.retry')}
        </button>
      )}
    </div>
  );
}
