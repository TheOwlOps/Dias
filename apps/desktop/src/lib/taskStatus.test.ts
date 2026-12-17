import { describe, expect, it } from "vitest";
import { taskStatusView } from "./taskStatus";

describe("taskStatusView", () => {
  it("maps the statuses the core actually emits", () => {
    expect(taskStatusView("running").bucket).toBe("working");
    expect(taskStatusView("watching").bucket).toBe("working");
    expect(taskStatusView("paused_payment")).toMatchObject({
      bucket: "waiting",
      labelKey: "tasks.statusPausedPayment",
    });
    expect(taskStatusView("scheduled").bucket).toBe("waiting");
    expect(taskStatusView("triggered").bucket).toBe("waiting");
    expect(taskStatusView("paused").bucket).toBe("waiting");
    expect(taskStatusView("disabled").bucket).toBe("waiting");
    expect(taskStatusView("done").bucket).toBe("done");
    expect(taskStatusView("failed").bucket).toBe("failed");
  });

  it("is case/space tolerant", () => {
    expect(taskStatusView(" Running ").bucket).toBe("working");
  });

  it("never hides an unknown status: raw fallback in the other bucket", () => {
    const v = taskStatusView("some_future_status");
    expect(v.bucket).toBe("other");
    expect(v.labelKey).toBeNull();
  });
});
