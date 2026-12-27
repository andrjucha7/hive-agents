// @vitest-environment jsdom
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { HiveEvent } from "../events";
import { useSessionContext } from "./ContextMeter";
import type { Subscribe } from "./PermissionsSettings";

afterEach(cleanup);

type Reading = { tokens: number | null; limit: number | null; pct: number | null; alert: boolean };
const NONE: Reading = { tokens: null, limit: null, pct: null, alert: false };

function Probe({ client, subscribe }: { client: never; subscribe: Subscribe }) {
  const reading = useSessionContext("s1", client, subscribe);
  return <p role="status" data-alert={!!reading.alert}>{reading.pct == null ? "none" : `${reading.pct}%`}</p>;
}

function meter(first: Reading | Promise<Reading> = NONE) {
  let h: Parameters<Subscribe>[0];
  const stop = vi.fn();
  // The daemon answers with the first reading once; later calls never end unless a test says so.
  const getContext = vi.fn<(id: string) => Promise<Reading>>(() => new Promise(() => {})).mockResolvedValueOnce(first as Reading);
  render(<Probe client={{ context: { getContext } } as never} subscribe={(x) => { h = x; return stop; }} />);
  return {
    getContext,
    stop,
    event: (e: HiveEvent) => act(async () => h.event(e)),
    resync: () => act(async () => h.resync()),
  };
}
const usage = (tokens: number, pct: number | null, session_id = "s1") =>
  ({ type: "context_usage", session_id, tokens, limit: pct === null ? null : 200_000, pct });
const alert = (tokens: number, session_id = "s1") => ({ type: "context_alert", session_id, tokens, pct: 80 });
const shown = () => screen.getByRole("status");
const amber = () => shown().dataset.alert === "true";

describe("useSessionContext", () => {
  it("shows the last reading of the session, then follows context_usage", async () => {
    const m = meter({ tokens: 20_000, limit: 200_000, pct: 10, alert: false });
    expect(await screen.findByText("10%")).toBeTruthy();
    expect(m.getContext).toHaveBeenCalledWith("s1");
    await m.event(usage(84_000, 42));
    expect(shown().textContent).toBe("42%");
    await m.event(usage(190_000, 95, "s2"));
    expect(shown().textContent).toBe("42%");
  });

  it("has no pct while the limit is unknown", async () => {
    const m = meter();
    expect(shown().textContent).toBe("none");
    await m.event(usage(84_000, null));
    expect(shown().textContent).toBe("none");
  });

  it("turns amber on context_alert of its own session", async () => {
    const m = meter();
    await m.event(usage(160_000, 80));
    await m.event(alert(160_000, "s2"));
    expect(amber()).toBe(false);
    await m.event(alert(160_000));
    expect(amber()).toBe(true);
    expect(shown().textContent).toBe("80%");
  });

  it("is amber from the start for a session above the threshold", async () => {
    meter({ tokens: 160_000, limit: 200_000, pct: 80, alert: true });
    await screen.findByText("80%");
    expect(amber()).toBe(true);
  });

  it("asks the daemon after each reading if the alert still holds", async () => {
    const m = meter({ tokens: 160_000, limit: 200_000, pct: 80, alert: true });
    await screen.findByText("80%");
    await m.event(usage(170_000, 85));
    expect(amber()).toBe(true);
    m.getContext.mockResolvedValueOnce({ tokens: 9_000, limit: 200_000, pct: 4, alert: false });
    await m.event(usage(9_000, 4));
    expect(shown().textContent).toBe("4%");
    expect(amber()).toBe(false);
  });

  it("does not let a slow first read replace a newer event", async () => {
    let answer = (_: Reading) => {};
    const m = meter(new Promise<Reading>((r) => { answer = r; }));
    await m.event(usage(84_000, 42));
    await act(async () => answer({ tokens: 20_000, limit: 200_000, pct: 10, alert: false }));
    expect(shown().textContent).toBe("42%");
  });

  it("keeps amber when an earlier read finishes after context_alert or omits alert", async () => {
    let afterUsage = (_: Partial<Reading>) => {};
    const m = meter({ tokens: 100_000, limit: 200_000, pct: 50, alert: false });
    await screen.findByText("50%");
    m.getContext.mockImplementationOnce(() => new Promise((r) => { afterUsage = r as (v: Partial<Reading>) => void; }));
    await m.event(usage(160_000, 80));
    await m.event(alert(160_000));
    await act(async () => afterUsage({ tokens: 160_000, limit: 200_000, pct: 80, alert: false }));
    expect(amber()).toBe(true);
    // Older daemon that leaves `alert` out of GET /context.
    m.getContext.mockResolvedValueOnce({ tokens: 170_000, limit: 200_000, pct: 85 } as Reading);
    await m.event(usage(170_000, 85));
    expect(shown().textContent).toBe("85%");
    expect(amber()).toBe(true);
  });

  it("reads again on resync and stops following on unmount", async () => {
    const m = meter();
    await m.resync();
    expect(m.getContext).toHaveBeenCalledTimes(2);
    cleanup();
    expect(m.stop).toHaveBeenCalled();
  });
});
