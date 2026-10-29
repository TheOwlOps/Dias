/**
 * Tests for connectorLabels: labels/descriptions resolve through the
 * caller's `t` against the real locale trees (F-2 — the strings used
 * to be hardcoded Vietnamese in the module). The stub mirrors
 * lib/language's lookup: dot-path into the nested JSON, key itself
 * when missing.
 */
import { describe, expect, it } from "vitest";
import en from "../../public/locales/en.json";
import vi from "../../public/locales/vi.json";
import { CONNECTOR_IDS, connectorLabel } from "./connectorLabels";

function tFrom(dict: unknown) {
  return (key: string): string => {
    const v = key
      .split(".")
      .reduce<unknown>((acc, part) =>
        acc && typeof acc === "object" ? (acc as Record<string, unknown>)[part] : undefined,
      dict);
    return typeof v === "string" ? v : key;
  };
}

const tEn = tFrom(en);
const tVi = tFrom(vi);

describe("connectorLabel", () => {
  it("resolves a known connector through t (en)", () => {
    expect(connectorLabel("gmail", tEn)).toEqual({
      label: "Gmail",
      description: "Read, search and send email",
    });
    expect(connectorLabel("gcalendar", tEn).label).toBe("Google Calendar");
  });

  it("resolves the same connector differently per locale (vi keeps the original strings)", () => {
    expect(connectorLabel("gcalendar", tVi)).toEqual({
      label: "Lịch Google",
      description: "Xem và tạo sự kiện lịch",
    });
    expect(connectorLabel("meta_ads", tVi).label).toBe("Quảng cáo Meta");
  });

  it("is case-insensitive on the id", () => {
    expect(connectorLabel("Gmail", tEn).label).toBe("Gmail");
  });

  it("every known connector id has a real en label and description (not the raw key)", () => {
    expect(CONNECTOR_IDS).toHaveLength(18);
    for (const id of CONNECTOR_IDS) {
      const { label, description } = connectorLabel(id, tEn);
      expect(label, id).not.toBe(`connectors.items.${id}.label`);
      expect(description, id).not.toBe(`connectors.items.${id}.description`);
      expect(label.length, id).toBeGreaterThan(0);
      expect(description.length, id).toBeGreaterThan(0);
    }
  });

  it("unknown ids prettify the id and use the localized fallback description", () => {
    expect(connectorLabel("my_service", tEn)).toEqual({
      label: "My Service",
      description: "Connected service",
    });
    expect(connectorLabel("my_service", tVi).description).toBe("Dịch vụ kết nối");
  });
});
