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

import { memo, useCallback, useEffect, useRef, useState } from 'react';
import ReactMarkdown, { type Components } from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { Check, Copy, Download, RotateCcw, XCircle } from 'lucide-react';
import type { ChatMessage } from '../lib/types';
import { useLanguage } from '../lib/language';
import { PageLinkCards } from './PageCard';

const MONO = "'JetBrains Mono', monospace";
const BODY = "'Work Sans', sans-serif";

const ghostBtn: React.CSSProperties = {
  display: 'inline-flex', alignItems: 'center', gap: 6, background: 'transparent',
  border: '1px solid var(--border)', borderRadius: 8, padding: '4px 10px',
  fontSize: 12, fontFamily: BODY, color: 'var(--muted)', cursor: 'pointer',
};

/**
 * Code-block background resolves through --im-code-bg so older skins can
 * darken code inside bot messages; falls back to --surface-2 everywhere
 * else (callers that never set it).
 */
export function CodeBlock({ code, lang }: { code: string; lang?: string }) {
  const { t } = useLanguage();
  const [copied, setCopied] = useState(false);
  const timer = useRef<number | null>(null);
  useEffect(() => () => { if (timer.current !== null) window.clearTimeout(timer.current); }, []);

  const copy = useCallback(async () => {
    try {
      await navigator.clipboard.writeText(code);
    } catch {
      const ta = document.createElement('textarea'); // fallback for non-secure contexts
      ta.value = code;
      document.body.appendChild(ta);
      ta.select();
      document.execCommand('copy');
      document.body.removeChild(ta);
    }
    setCopied(true);
    if (timer.current !== null) window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => setCopied(false), 1500);
  }, [code]);

  const download = useCallback(() => {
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
    width: 26, height: 26, background: 'transparent', border: 'none',
    borderRadius: 7, color: 'var(--muted)', cursor: 'pointer',
  };

  // chat-grok pattern: an outer soft card holds the language label and
  // icon actions; the code itself sits on an inner white card.
  return (
    <div style={{ background: 'var(--im-code-bg, var(--surface-2))', borderRadius: 14, padding: 10, margin: '10px 0' }}>
      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', padding: '0 4px 8px' }}>
        <span style={{ fontSize: 12, fontFamily: MONO, color: 'var(--muted)' }}>{lang ?? 'code'}</span>
        <span style={{ display: 'inline-flex', gap: 2 }}>
          <button type="button" onClick={download} aria-label={t('chat.downloadCode')} style={iconBtn}>
            <Download size={15} />
          </button>
          <button
            type="button" onClick={copy}
            aria-label={copied ? t('chat.copiedCode') : t('chat.copyCode')}
            style={{ ...iconBtn, color: copied ? 'var(--success)' : 'var(--muted)' }}
          >
            {copied ? <Check size={15} /> : <Copy size={15} />}
          </button>
        </span>
      </div>
      <div style={{ background: 'var(--surface)', borderRadius: 10, overflow: 'hidden' }}>
        <pre style={{ margin: 0, padding: 14, overflowX: 'auto', fontFamily: MONO, fontSize: 13, lineHeight: 1.6, color: 'var(--text)' }}>
          <code>{code}</code>
        </pre>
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
  return isUser ? (
    <div className="tc-user-text gc-user-text">{message.text}</div>
  ) : (
    <>
      <div className="tc-md gc-md">
        <ReactMarkdown remarkPlugins={[remarkGfm]} components={mdComponents}>
          {message.text}
        </ReactMarkdown>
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
