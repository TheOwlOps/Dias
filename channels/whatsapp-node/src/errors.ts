// Shared error types for the WhatsApp bridge.

/** HTTP-layer error (status + message), Zalo actions.ts convention. */
export class HttpError extends Error {
  status: number;
  code?: number;
  constructor(status: number, message: string, code?: number) {
    super(message);
    this.status = status;
    this.code = code;
  }
}

/**
 * Thrown when a NEW login (QR or pairing) is started before the
 * user has acknowledged the unofficial-route risk. The BBP surface
 * maps it to retcode 3003 (RETCODE_RISK_NOT_ACKNOWLEDGED) with
 * data.code "RISK_NOT_ACKNOWLEDGED". A restored (already-paired)
 * session never raises this — the gate guards starting a login.
 */
export class RiskNotAcknowledgedError extends Error {
  code = "RISK_NOT_ACKNOWLEDGED" as const;
  constructor() {
    super("risk_not_acknowledged");
    this.name = "RiskNotAcknowledgedError";
  }
}
