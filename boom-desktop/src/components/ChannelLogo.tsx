/**
 * Re-export shim — the mark set lives in BrandLogo.tsx (the single
 * brand-mark source for channels + connectors). Kept so existing
 * import sites (`./ChannelLogo`) keep working.
 */
export { default, CHANNEL_LABELS, hasChannelLogo } from "./BrandLogo";
