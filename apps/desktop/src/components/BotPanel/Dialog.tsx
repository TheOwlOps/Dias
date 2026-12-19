import { useLanguage } from "../../lib/language";
import { useEffect } from "react";
import { X } from "lucide-react";

/**
 * Lightweight dialog for the panel's heavy blocks (the panel
 * seats this content behind rows; with no page stack, a dialog
 * is the equivalent seat). Follows the app's dialog
 * idiom (ShareTemplateDialog): overlay click and Escape close,
 * an X in the head, the title carried by the head — inner section
 * titles are suppressed by CSS inside the body.
 */
export function BotPanelDialog({
  label,
  onClose,
  children,
}: {
  label: string;
  onClose(): void;
  children: React.ReactNode;
}) {
  const { t } = useLanguage();
  useEffect(() => {
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);
  return (
    <div className="botpanel-dialog-overlay" onClick={onClose}>
      <div
        className="botpanel-dialog"
        role="dialog"
        aria-modal="true"
        aria-label={label}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="botpanel-dialog-head">
          <h3 className="botpanel-dialog-title">{label}</h3>
          <button
            type="button"
            className="botpanel-close"
            onClick={onClose}
            aria-label={t("common.close")}
          >
            <X size={16} />
          </button>
        </div>
        <div className="botpanel-dialog-body">{children}</div>
      </div>
    </div>
  );
}
