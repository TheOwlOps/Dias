import { useState } from "react";
import { FileText } from "lucide-react";
import { PageViewer } from "./PageViewer";
import { useLanguage } from "../lib/language";

/**
 * PageCard — renders a `dias-page://<slug>` link produced by the
 * `create_page` tool as an openable card. The bot is instructed to emit
 * `📄 Xem trang: dias-page://<slug>`; we render one card per slug found
 * in the message text.
 */

/** Find all `dias-page://<slug>` references in text. */
export function extractPageSlugs(text: string): string[] {
  const out: string[] = [];
  const re = /dias-page:\/\/([a-z0-9_-]{1,64})/gi;
  let m: RegExpExecArray | null;
  while ((m = re.exec(text)) !== null) {
    const slug = m[1].toLowerCase();
    if (!out.includes(slug)) out.push(slug);
  }
  return out;
}

/**
 * Derive a display title for the card. The bot usually writes the title
 * near the link ("📄 Xem trang: <title> dias-page://slug" is not
 * guaranteed), so fall back to the slug.
 */
function deriveTitle(text: string, slug: string): string {
  // Look for "title ... dias-page://slug" on the same line, take up to 80 chars before.
  const idx = text.toLowerCase().indexOf(`dias-page://${slug}`);
  if (idx > 0) {
    const before = text.slice(Math.max(0, idx - 80), idx).trim();
    const cleaned = before.replace(/📄/g, "").replace(/^[:\s\-–—]+/, "").trim();
    if (cleaned.length >= 3) return cleaned.slice(-80);
  }
  return slug;
}

function PageCardInner({ slug, title }: { slug: string; title: string }) {
  const { t } = useLanguage();
  const [open, setOpen] = useState(false);

  return (
    <>
      <button
        type="button"
        onClick={() => setOpen(true)}
        data-testid={`page-card-${slug}`}
        style={{
          display: "flex", alignItems: "center", gap: 10,
          width: "100%", textAlign: "left",
          background: "var(--surface-2)", border: "1px solid var(--border)",
          borderRadius: 10, padding: "10px 14px", margin: "8px 0",
          cursor: "pointer", color: "var(--text)",
          fontFamily: "inherit", fontSize: 14,
        }}
      >
        <FileText size={18} style={{ color: "var(--accent)", flexShrink: 0 }} />
        <span style={{ flex: 1, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
          <span style={{ marginRight: 6 }} aria-hidden="true">📄</span>
          {title}
        </span>
        <span style={{ fontSize: 12, color: "var(--accent)", flexShrink: 0 }}>
          {t("pages.viewPage")}
        </span>
      </button>
      {open && <PageViewer slug={slug} title={title} onClose={() => setOpen(false)} />}
    </>
  );
}

/** Render one card per `dias-page://` link found in `text`. */
export function PageLinkCards({ text }: { text: string }) {
  const slugs = extractPageSlugs(text);
  if (slugs.length === 0) return null;
  return (
    <>
      {slugs.map((slug) => (
        <PageCardInner key={slug} slug={slug} title={deriveTitle(text, slug)} />
      ))}
    </>
  );
}
