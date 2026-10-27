import { DisconnectReason } from "@whiskeysockets/baileys";
const NAME_BY_CODE = new Map(Object.entries(DisconnectReason)
    .filter(([, v]) => typeof v === "number")
    .map(([name, v]) => [v, name]));
/** Extract the numeric WA status code from a Boom/disconnect error, if any. */
export function statusCodeOf(error) {
    if (error && typeof error === "object") {
        const e = error;
        const code = e.output?.statusCode ?? e.statusCode;
        if (typeof code === "number")
            return code;
    }
    return undefined;
}
export function classifyClose(error) {
    const statusCode = statusCodeOf(error);
    const reasonName = statusCode !== undefined ? (NAME_BY_CODE.get(statusCode) ?? "unknown") : "no-status-code";
    if (statusCode === DisconnectReason.loggedOut) {
        return { verdict: "logged_out", statusCode, reasonName, stateDead: true };
    }
    if (statusCode === DisconnectReason.restartRequired) {
        return { verdict: "restart", statusCode, reasonName, stateDead: false };
    }
    return { verdict: "reconnect", statusCode, reasonName, stateDead: false };
}
