/**
 * toolToConnectorId — the Connections dialog groups each connector's
 * tools under its card from this mapping alone. The contract pinned
 * here: every connector the backend ships resolves its tools,
 * including the ones a stale hardcoded prefix list used to drop
 * (Search Console, Analytics, Ads, QuickBooks, email), the explicit
 * exceptions keep working, live registry ids resolve even when the
 * fallback list has never heard of them, and non-connector tools
 * stay ungrouped.
 */
import { describe, expect, it } from "vitest";
import { toolToConnectorId } from "./ToolManager";

describe("toolToConnectorId", () => {
  it("resolves the newest connectors' tools", () => {
    expect(toolToConnectorId("gsearchconsole_sites")).toBe("gsearchconsole");
    expect(toolToConnectorId("gsearchconsole_search_analytics")).toBe("gsearchconsole");
    expect(toolToConnectorId("ganalytics_report")).toBe("ganalytics");
    expect(toolToConnectorId("gads_accounts")).toBe("gads");
    expect(toolToConnectorId("gads_report")).toBe("gads");
    expect(toolToConnectorId("qbooks_company")).toBe("qbooks");
    expect(toolToConnectorId("qbooks_query")).toBe("qbooks");
  });

  it("resolves the long-standing connectors' tools", () => {
    expect(toolToConnectorId("gmail_search")).toBe("gmail");
    expect(toolToConnectorId("gcalendar_list_events")).toBe("gcalendar");
    expect(toolToConnectorId("gdrive_list")).toBe("gdrive");
    expect(toolToConnectorId("github_search_repos")).toBe("github");
    expect(toolToConnectorId("spotify_search")).toBe("spotify");
    expect(toolToConnectorId("meta_ads_insights")).toBe("meta_ads");
    expect(toolToConnectorId("email_send")).toBe("email");
  });

  it("keeps the explicit exceptions", () => {
    expect(toolToConnectorId("flight_search")).toBe("duffel");
    expect(toolToConnectorId("flight_status")).toBe("flightaware");
    expect(toolToConnectorId("plaid_accounts")).toBe("finances");
    expect(toolToConnectorId("finance_overview")).toBe("finances");
    expect(toolToConnectorId("events_search")).toBe("ticketmaster");
  });

  it("resolves ids that only exist in the live registry", () => {
    const live = new Set(["newservice"]);
    expect(toolToConnectorId("newservice_do_thing", live)).toBe("newservice");
    expect(toolToConnectorId("newservice_do_thing")).toBeNull();
  });

  it("leaves non-connector tools ungrouped", () => {
    expect(toolToConnectorId("web_search")).toBeNull();
    expect(toolToConnectorId("shell_run")).toBeNull();
    expect(toolToConnectorId("memory_save")).toBeNull();
  });

  it("prefers the longest matching id", () => {
    const live = new Set(["meta", "meta_ads"]);
    expect(toolToConnectorId("meta_ads_insights", live)).toBe("meta_ads");
  });
});
