/**
 * Tests for lib/notify — the Sonner wrapper carrying the P3.2 duration
 * policy. Sonner is mocked (vi.mock) and every assertion pins the EXACT
 * arguments Dias passes to toast.*: message, duration, description, action.
 * The durations are the contract (backlog P3.2), not an implementation
 * detail: success 3s · info 4s · warning 6s · error 8s · error+action 10s ·
 * promise loading Infinity → settle success 4s / error 8s.
 */
import { beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  success: vi.fn(() => "toast-id"),
  info: vi.fn(() => "toast-id"),
  warning: vi.fn(() => "toast-id"),
  error: vi.fn(() => "toast-id"),
  // Mirrors sonner v2: toast.promise returns a handle with unwrap().
  promise: vi.fn((p: Promise<unknown>) => ({ unwrap: () => p })),
  dismiss: vi.fn(),
}));

vi.mock("sonner", () => ({ toast: mocks }));

import { notify, TOAST_DURATIONS } from "./notify";

beforeEach(() => {
  vi.clearAllMocks();
});

describe("TOAST_DURATIONS policy (P3.2)", () => {
  it("NT-01: pins the exact duration numbers", () => {
    expect(TOAST_DURATIONS.success).toBe(3000);
    expect(TOAST_DURATIONS.info).toBe(4000);
    expect(TOAST_DURATIONS.warning).toBe(6000);
    expect(TOAST_DURATIONS.error).toBe(8000);
    expect(TOAST_DURATIONS.errorWithAction).toBe(10000);
    expect(TOAST_DURATIONS.promiseLoading).toBe(Infinity);
    expect(TOAST_DURATIONS.promiseSuccess).toBe(4000);
    expect(TOAST_DURATIONS.promiseError).toBe(8000);
  });
});

describe("notify basic types", () => {
  it("NT-02: success → toast.success with 3000ms", () => {
    notify.success("Saved");
    expect(mocks.success).toHaveBeenCalledTimes(1);
    expect(mocks.success).toHaveBeenCalledWith("Saved", {
      duration: 3000,
      description: undefined,
    });
  });

  it("NT-03: info → toast.info with 4000ms and description passthrough", () => {
    notify.info("Heads up", { description: "Details here" });
    expect(mocks.info).toHaveBeenCalledWith("Heads up", {
      duration: 4000,
      description: "Details here",
    });
  });

  it("NT-04: warning → toast.warning with 6000ms", () => {
    notify.warning("Careful");
    expect(mocks.warning).toHaveBeenCalledWith("Careful", {
      duration: 6000,
      description: undefined,
    });
  });

  it("NT-05: error → toast.error with 8000ms", () => {
    notify.error("Dias failed");
    expect(mocks.error).toHaveBeenCalledWith("Dias failed", {
      duration: 8000,
      description: undefined,
    });
  });
});

describe("notify.errorWithAction", () => {
  it("NT-06: error with action → 10000ms and the exact action object", () => {
    const onClick = vi.fn();
    notify.errorWithAction("Send failed", { label: "Retry", onClick });
    expect(mocks.error).toHaveBeenCalledTimes(1);
    const [message, opts] = mocks.error.mock.calls[0] as unknown as [
      string,
      { duration: number; action: { label: string; onClick: () => void } },
    ];
    expect(message).toBe("Send failed");
    expect(opts.duration).toBe(10000);
    expect(opts.action.label).toBe("Retry");
    expect(opts.action.onClick).toBe(onClick);
  });
});

describe("notify.promise", () => {
  it("NT-07: loading is Infinity; settle maps success 4000 / error 8000", async () => {
    const p = Promise.resolve(42);
    const errFn = (err: unknown) =>
      err instanceof Error ? err.message : "failed";
    const returned = notify.promise(p, {
      loading: "Connecting…",
      success: (n) => `Connected in ${n}ms`,
      error: errFn,
    });
    // The original promise is returned so callers can await the value.
    await expect(returned).resolves.toBe(42);

    expect(mocks.promise).toHaveBeenCalledTimes(1);
    const [passedPromise, opts] = mocks.promise.mock.calls[0] as unknown as [
      Promise<number>,
      {
        loading: string;
        duration: number;
        success: (data: number) => { message: string; duration: number };
        error: (err: unknown) => { message: string; duration: number };
      },
    ];
    expect(passedPromise).toBe(p);
    expect(opts.loading).toBe("Connecting…");
    expect(opts.duration).toBe(Infinity);
    expect(opts.success(42)).toEqual({
      message: "Connected in 42ms",
      duration: 4000,
    });
    expect(opts.error(new Error("nope"))).toEqual({
      message: "nope",
      duration: 8000,
    });
  });

  it("NT-08: string success/error messages pass through with settle durations", () => {
    const p = Promise.resolve("x");
    notify.promise(p, { loading: "Working…", success: "Done", error: "Failed" });
    const opts = (mocks.promise.mock.calls[0] as unknown[])[1] as {
      success: (data: string) => { message: string; duration: number };
      error: (err: unknown) => { message: string; duration: number };
    };
    expect(opts.success("x")).toEqual({ message: "Done", duration: 4000 });
    expect(opts.error(new Error("z"))).toEqual({
      message: "Failed",
      duration: 8000,
    });
  });
});

describe("notify.dismiss", () => {
  it("NT-09: dismiss(id) targets one toast; dismiss() clears all", () => {
    notify.dismiss("toast-id");
    expect(mocks.dismiss).toHaveBeenCalledWith("toast-id");
    notify.dismiss();
    expect(mocks.dismiss).toHaveBeenCalledWith(undefined);
    expect(mocks.dismiss).toHaveBeenCalledTimes(2);
  });
});
