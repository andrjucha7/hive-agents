// @vitest-environment jsdom
import { expect, it } from "vitest";
import type { Session } from "../api";
import { roughSize, tuiBlock } from "./TuiPane";

const session = { role: "chat", status: "idle" } as Session;
const now = { connected: true, running: false, started: true };

it("knows before a click why a session has no terminal view", () => {
  expect(tuiBlock(session, "claude", now)).toBeUndefined();
  expect(tuiBlock(session, "claude", { ...now, connected: false })).toBe("The machine is not connected");
  expect(tuiBlock({ ...session, status: "archived" }, "claude", now)).toBe("The session is archived");
  for (const role of ["queen", "worker", "guard"] as const)
    expect(tuiBlock({ ...session, role }, "claude", now)).toBe("Only chats have a terminal view so far");
  expect(tuiBlock(session, "claude", { ...now, running: true })).toBe("A turn is running: wait until it ends, or stop it");
  for (const cli of ["claude", "pi", "codex", "agy"]) expect(tuiBlock(session, cli, { ...now, started: false })).toBeUndefined();
});

it("estimates a valid positive terminal size and omits unmeasured boxes", () => {
  const box = (clientWidth: number, clientHeight: number) => ({ clientWidth, clientHeight }) as HTMLElement;
  expect(roughSize(null)).toEqual({});
  expect(roughSize(box(0, 800))).toEqual({});
  expect(roughSize(box(800, 0))).toEqual({});
  expect(roughSize(box(800, 40))).toEqual({ cols: expect.any(Number), rows: expect.any(Number) });
  expect(roughSize(box(800, 40)).rows).toBeGreaterThan(0);
  expect(roughSize(box(10, 20)).cols).toBeGreaterThan(0);
  expect(roughSize(box(10, 20)).rows).toBeGreaterThan(0);
});
