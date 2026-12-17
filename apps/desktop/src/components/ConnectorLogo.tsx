/**
 * Re-export shim — the mark set lives in BrandLogo.tsx (the single
 * brand-mark source for channels + connectors). Kept so existing
 * import sites (`./ConnectorLogo`) keep working.
 */
export { ConnectorLogo as default, hasConnectorLogo, GENERIC_CONNECTOR_ICONS } from "./BrandLogo";
