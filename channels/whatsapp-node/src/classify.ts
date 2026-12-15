import { DisconnectReason } from "@whiskeysockets/baileys";

/**
 * Close-reason classifier — ported verbatim from the P2 spike
 * (channels/whatsapp-node/spike/src/classify.ts, where it was proven
 * against synthetic Dias errors):
 *
 *   logged_out → the saved auth state is DEAD. Never retry with it;
 *                the bridge marks the session logged_out and goes
 *                back to the (ack-gated) login flow.
 *   restart    → Baileys asks for an immediate socket restart
 *                (515 restartRequired, normal right after pairing).
 *                Recreate the socket with the SAME auth state.
 *   reconnect  → transient drop (408 timedOut / connectionLost,
 *                428 connectionClosed, network errors, anything
 *                else): reconnect with backoff, auth untouched.
 */
export type CloseVerdict = "logged_out" | "restart" | "reconnect";

export interface CloseClassification {
  verdict: CloseVerdict;
  statusCode: number | undefined;
  reasonName: string;
  /** true only for logged_out: the on-disk auth state is dead. */
  stateDead: boolean;
}

const NAME_BY_CODE = new Map<number, string>(
  Object.entries(DisconnectReason)
    .filter(([, v]) => typeof v === "number")
    .map(([name, v]) => [v as number, name]),
);

/** Extract the numeric WA status code from a Dias/disconnect error, if any. */
export function statusCodeOf(error: unknown): number | undefined {
  if (error && typeof error === "object") {
    const e = error as { output?: { statusCode?: unknown }; statusCode?: unknown };
    const code = e.output?.statusCode ?? e.statusCode;
    if (typeof code === "number") return code;
  }
  return undefined;
}

export function classifyClose(error: unknown): CloseClassification {
  const statusCode = statusCodeOf(error);
  const reasonName =
    statusCode !== undefined ? (NAME_BY_CODE.get(statusCode) ?? "unknown") : "no-status-code";

  if (statusCode === DisconnectReason.loggedOut) {
    return { verdict: "logged_out", statusCode, reasonName, stateDead: true };
  }
  if (statusCode === DisconnectReason.restartRequired) {
    return { verdict: "restart", statusCode, reasonName, stateDead: false };
  }
  return { verdict: "reconnect", statusCode, reasonName, stateDead: false };
}
