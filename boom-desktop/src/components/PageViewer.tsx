import { useEffect, useState } from "react";
import { ExternalLink, X } from "lucide-react";
import { getApiToken, pageUrl } from "../lib/api";
import { useLanguage } from "../lib/language";

/**
 * PageViewer — modal rendering a bot-created HTML report page in a
 * sandboxed iframe. Source: `${API_BASE}/api/pages/<slug>`.
 *
 * Security: `sandbox="allow-scripts"` without `allow-same-origin` —
 * page JS runs but cannot touch the app, its origin, or credentials.
 * No `allow-top-navigation`: links open in a new tab via the header
 * button instead.
 */
export function PageViewer({
  slug,
  title,
  onClose,
}: {
  slug: string;
  title: string;
  onClose: () => void;
}) {
  const { t } = useLanguage();
  // An iframe cannot set headers, so the page URL carries the
  // scoped ?token= parameter the core accepts on this GET shape
  // (auth-tighten). The frame renders only once the token has
  // resolved — a token-less first load would just 401.
  const [src, setSrc] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    void (async () => {
      const token = await getApiToken().catch(() => "");
      if (live) setSrc(pageUrl(slug, token));
    })();
    return () => {
      live = false;
    };
  }, [slug]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label={title}
      data-testid="page-viewer"
      onClick={onClose}
      style={{
        position: "fixed", inset: 0, zIndex: 100,
        background: "rgba(0,0,0,0.6)",
        display: "flex", alignItems: "center", justifyContent: "center",
        padding: 24,
      }}
    >
      <div
        onClick={(e) => e.stopPropagation()}
        style={{
          width: "min(1000px, 100%)", height: "min(90vh, 860px)",
          background: "var(--surface)", border: "1px solid var(--border)",
          borderRadius: "var(--radius-modal)", overflow: "hidden",
          display: "flex", flexDirection: "column",
          boxShadow: "0 24px 64px rgba(0,0,0,0.5)",
        }}
      >
        <div
          style={{
            display: "flex", alignItems: "center", gap: 10,
            padding: "10px 14px", borderBottom: "1px solid var(--border)",
            flexShrink: 0,
          }}
        >
          <span style={{ fontSize: 18 }} aria-hidden="true">📄</span>
          <span
            style={{
              flex: 1, fontWeight: 600, fontSize: 14,
              overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap",
            }}
          >
            {title}
          </span>
          <a
            href={src ?? undefined}
            target="_blank"
            rel="noopener noreferrer"
            title={t("pages.openInBrowser")}
            style={{
              display: "inline-flex", alignItems: "center", gap: 6,
              color: "var(--muted)", fontSize: 12, textDecoration: "none",
              padding: "4px 10px", border: "1px solid var(--border)", borderRadius: 8,
            }}
          >
            <ExternalLink size={13} />
            {t("pages.openInBrowser")}
          </a>
          <button
            type="button"
            onClick={onClose}
            aria-label={t("common.close")}
            style={{
              display: "inline-flex", alignItems: "center", justifyContent: "center",
              width: 28, height: 28, borderRadius: 8,
              background: "transparent", border: "1px solid var(--border)",
              color: "var(--muted)", cursor: "pointer",
            }}
          >
            <X size={15} />
          </button>
        </div>
        {src !== null && (
          <iframe
            title={title}
            src={src}
            sandbox="allow-scripts"
            style={{ flex: 1, border: 0, background: "#fff" }}
          />
        )}
      </div>
    </div>
  );
}
