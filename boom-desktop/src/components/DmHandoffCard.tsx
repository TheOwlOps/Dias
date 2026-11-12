import { useEffect, useId, useRef, useState } from "react";
import {
  AlertTriangle,
  ChevronDown,
  ChevronRight,
  Loader2,
  MessagesSquare,
} from "lucide-react";
import { apiGetGroupDms } from "../lib/botGroups";
import type { BotDM } from "../lib/botGroups";
import { formatFullTime, formatSmartTime } from "../lib/formatTime";
import { useLanguage } from "../lib/language";
import { DmStatusPill } from "./DmStatusPill";
import "./DmHandoffCard.css";

/**
 * Quiet coordination row for a bot-to-bot DM handoff event in the group
 * transcript (`bot_id === "__dm__"`). Wave 2: no longer a card — it reads
 * as a muted transcript citizen ("<From> messaged <To>") and expands on
 * click to show the task, reply and status.
 *
 * The DM id is embedded in the message text as `[dm:<id>]` by the backend;
 * we parse it out and fetch the full DM record on expand.
 *
 * Load state machine: idle → loading → ready | error | not-found, plus
 * no-id for messages without a `[dm:<id>]` marker (expanding those only
 * ever shows the preview text — nothing to fetch). Re-opening a card
 * whose DM is still pending fetches fresh (no polling); any other
 * already-fetched record is kept as-is, including while collapsed, so
 * the collapsed status pill only ever reflects a real fetch.
 */

type DmLoadState = "idle" | "loading" | "ready" | "error" | "not-found" | "no-id";

/**
 * In-flight dedupe for `apiGetGroupDms`, keyed by groupId: cards in the
 * same group expanding at once share one request. Only the flying
 * promise is kept — the entry is dropped as soon as it settles, so no
 * result is ever cached here and a later expand can fetch fresh.
 */
const inFlightGroupDms = new Map<string, Promise<BotDM[]>>();

function fetchGroupDmsDeduped(groupId: string): Promise<BotDM[]> {
  const existing = inFlightGroupDms.get(groupId);
  if (existing) return existing;
  const promise = apiGetGroupDms(groupId).then(
    (dms) => {
      if (inFlightGroupDms.get(groupId) === promise) {
        inFlightGroupDms.delete(groupId);
      }
      return dms;
    },
    (err: unknown) => {
      if (inFlightGroupDms.get(groupId) === promise) {
        inFlightGroupDms.delete(groupId);
      }
      throw err;
    },
  );
  inFlightGroupDms.set(groupId, promise);
  return promise;
}

/**
 * Narrow an untrusted runtime status to the closed `BotDM` union.
 * Unknown values render no pill at all — never coerced to "pending"
 * (the old inline ternary labelled every unknown status Pending).
 */
function isDmStatus(value: unknown): value is BotDM["status"] {
  return (
    value === "pending" ||
    value === "replied" ||
    value === "timeout" ||
    value === "failed"
  );
}

export function DmHandoffCard({
  groupId,
  message,
}: {
  groupId: string;
  message: { id: string; bot_name: string; text: string; created_at: string };
}) {
  const { t } = useLanguage();
  const detailId = useId();
  const [open, setOpen] = useState(false);
  const [dm, setDm] = useState<BotDM | null>(null);

  // Backend format: "[dm:<id>] 💬 Private DM (depth N): <task preview>"
  const dmIdMatch = message.text.match(/^\[dm:([^\]]+)\]\s*/);
  const dmId = dmIdMatch?.[1] ?? null;

  const [loadState, setLoadState] = useState<DmLoadState>(() =>
    dmId ? "idle" : "no-id",
  );

  // Monotonic request counter: only the newest fetch may setState.
  // Bumped on unmount too, so a late resolution is dropped silently.
  const requestSeqRef = useRef(0);
  useEffect(() => {
    return () => {
      requestSeqRef.current += 1;
    };
  }, []);

  // Preview text: the message text minus the [dm:<id>] marker and,
  // best-effort, the backend's "💬 Private DM (depth N):" prefix.
  const previewText = (
    dmIdMatch ? message.text.slice(dmIdMatch[0].length) : message.text
  ).replace(/^\s*(?:💬\s*)?Private DM \(depth \d+\):\s*/i, "");

  // Collapsed route from bot_name: strip the 🤖 prefix, then split on
  // "→" into from/to; if it doesn't split, keep the name as-is.
  const cleanBotName = message.bot_name.replace(/^🤖\s*/, "").trim();
  const routeParts = cleanBotName
    .split("→")
    .map((part) => part.trim())
    .filter(Boolean);
  const routeLabel =
    routeParts.length >= 2 ? routeParts.join(" → ") : cleanBotName;

  const ts = formatSmartTime(message.created_at);
  const fullTs = formatFullTime(message.created_at);

  const loadDm = () => {
    if (!dmId) {
      setLoadState("no-id");
      return;
    }
    const seq = ++requestSeqRef.current;
    setLoadState("loading");
    fetchGroupDmsDeduped(groupId)
      .then((dms) => {
        if (seq !== requestSeqRef.current) return;
        const found = dms.find((d) => d.id === dmId);
        if (found) {
          setDm(found);
          setLoadState("ready");
        } else {
          setLoadState("not-found");
        }
      })
      .catch(() => {
        if (seq !== requestSeqRef.current) return;
        setLoadState("error");
      });
  };

  const toggle = () => {
    const next = !open;
    setOpen(next);
    if (!next) return;
    if (!dmId) {
      setLoadState("no-id");
      return;
    }
    if (loadState === "loading") return;
    if (!dm) {
      // First expand only: error / not-found stay as they are on
      // re-open (error has its own retry button, not-found must not
      // turn into a retry loop).
      if (loadState === "idle") loadDm();
      return;
    }
    // A still-pending DM may have moved on — fetch fresh on each open.
    if (dm.status === "pending") loadDm();
  };

  return (
    <div className="dm-handoff-card" data-testid="dm-handoff-card">
      <button
        type="button"
        className="dm-handoff-toggle"
        onClick={toggle}
        aria-expanded={open}
        aria-controls={detailId}
      >
        <MessagesSquare size={14} aria-hidden="true" />
        <span className="dm-handoff-title">
          {routeParts.length >= 2
            ? t("group.coordinationMessaged", {
                from: routeParts[0],
                to: routeParts.slice(1).join(" → "),
              })
            : `${routeLabel} ${t("dm.collaborating")}`}
        </span>
        {/* Only after a real fetch — never a guessed Pending. The record
            is kept while collapsed, so the pill survives close/re-open. */}
        {dm && isDmStatus(dm.status) && <DmStatusPill status={dm.status} />}
        {ts && (
          <time
            className="group-time"
            dateTime={message.created_at}
            title={fullTs}
          >
            {ts}
          </time>
        )}
        {open ? (
          <ChevronDown size={14} aria-hidden="true" />
        ) : (
          <ChevronRight size={14} aria-hidden="true" />
        )}
      </button>
      {open && (
        <div className="dm-handoff-detail" id={detailId} role="region">
          {loadState === "loading" && (
            <div className="dm-handoff-loading" role="status">
              <Loader2 size={14} className="animate-spin" aria-hidden="true" />{" "}
              {t("dm.loading")}
            </div>
          )}
          {loadState === "error" && (
            <div role="alert">
              <AlertTriangle size={14} aria-hidden="true" />
              <div className="dm-handoff-preview">{previewText}</div>
              <button type="button" onClick={loadDm}>
                {t("common.retry")}
              </button>
            </div>
          )}
          {loadState === "not-found" && (
            <div className="dm-handoff-preview">{previewText}</div>
          )}
          {loadState === "no-id" && (
            <div className="dm-handoff-preview">{previewText}</div>
          )}
          {loadState === "ready" && dm && (
            <>
              <div className="dm-handoff-meta">
                <span>
                  {dm.from_bot_name} → {dm.to_bot_name}
                </span>
                <span>
                  {t("dm.depth")}: {dm.depth}
                </span>
                {isDmStatus(dm.status) && (
                  <DmStatusPill status={dm.status} />
                )}
              </div>
              <div className="dm-handoff-row">
                <span className="dm-handoff-label">{t("dm.task")}</span>
                <span>{dm.task}</span>
              </div>
              {dm.context && (
                <div className="dm-handoff-row">
                  <span className="dm-handoff-label">{t("dm.context")}</span>
                  <span>{dm.context}</span>
                </div>
              )}
              {dm.reply && (
                <div className="dm-handoff-row">
                  <span className="dm-handoff-label">{t("dm.reply")}</span>
                  <span className="dm-handoff-reply">{dm.reply}</span>
                </div>
              )}
            </>
          )}
        </div>
      )}
    </div>
  );
}
