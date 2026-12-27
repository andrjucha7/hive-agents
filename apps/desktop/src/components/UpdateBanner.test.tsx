// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { UpdateState } from "../api";
import type { HiveEvent } from "../events";
import { UpdateBanner } from "./UpdateBanner";

let update: UpdateState;
let emit: (id: string, e: HiveEvent) => void;
const applyUpdate = vi.fn();
const getUpdate = vi.fn(async () => update);
const client = { machines: { getUpdate, applyUpdate } };
const openSettings = vi.fn();
const subscribe = (to: typeof emit) => { emit = to; return () => {}; };
const banner = (over = {}) => (
  <UpdateBanner machines={[{ id: "m", label: "box", client, offline: false, ...over }]} subscribe={subscribe} openSettings={openSettings} />
);
const settle = () => act(async () => {});
const shown = () => screen.queryByText(/Update available on box/);

beforeEach(() => {
  localStorage.clear();
  vi.clearAllMocks();
  update = { current: "0.6.0", latest: "0.7.0", notes_url: null, checked_at: 1, update_available: true, error: null, state: "idle" };
});
afterEach(cleanup);

it("names the machine once per version, and never installs", async () => {
  const first = render(banner());
  await settle();
  expect(shown()?.textContent).toContain("0.7.0");
  first.unmount();
  const second = render(banner());
  await settle();
  expect(shown()).toBeNull();
  second.unmount();
  update.latest = "0.8.0";
  render(banner());
  await settle();
  expect(shown()?.textContent).toContain("0.8.0");
  expect(applyUpdate).not.toHaveBeenCalled();
});

it("shows the same version again for another machine", async () => {
  render(banner()).unmount();
  render(banner());
  await settle();
  cleanup();
  render(banner({ id: "n", label: "box two" }));
  await settle();
  expect(screen.getByText(/Update available on box two/)).toBeTruthy();
});

it("goes away on Dismiss, and opens Settings", async () => {
  render(banner());
  await settle();
  fireEvent.click(screen.getByRole("button", { name: "Open Settings" }));
  expect(openSettings).toHaveBeenCalledOnce();
  fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
  expect(shown()).toBeNull();
});

it("stays quiet without an update or without an answer, and asks no offline machine", async () => {
  update.update_available = false;
  render(banner());
  await settle();
  getUpdate.mockRejectedValueOnce(new Error("old daemon"));
  render(banner());
  await settle();
  getUpdate.mockClear();
  render(banner({ offline: true }));
  await settle();
  expect(getUpdate).not.toHaveBeenCalled();
  expect(shown()).toBeNull();
});

it("appears when the machine finds a version later, and goes once it is installed", async () => {
  update.update_available = false;
  render(banner());
  await settle();
  update.update_available = true;
  await act(async () => emit("m", { type: "update_available" }));
  expect(shown()).toBeTruthy();
  update.update_available = false;
  await act(async () => emit("m", { type: "update_result" }));
  expect(shown()).toBeNull();
});

it("ignores an older slow read that resolves after a newer update_result cleared it", async () => {
  let resolveFirst!: (u: UpdateState) => void;
  getUpdate.mockImplementationOnce(() => new Promise((r) => { resolveFirst = r; }));
  render(banner());
  update.update_available = false;
  await act(async () => emit("m", { type: "update_result" }));
  await act(async () => {
    resolveFirst({ ...update, update_available: true, latest: "0.7.0" });
  });
  expect(shown()).toBeNull();
});

it("handles non-object localStorage, throwing setItem, and non-string latest safely", async () => {
  localStorage.setItem("hive.updatesSeen", "[]");
  const spy = vi.spyOn(Storage.prototype, "setItem").mockImplementationOnce(() => {
    throw new DOMException("full", "QuotaExceededError");
  });
  render(banner());
  await settle();
  expect(shown()?.textContent).toContain("0.7.0");
  spy.mockRestore();
  cleanup();
  localStorage.setItem("hive.updatesSeen", JSON.stringify(["x"]));
  render(banner({ id: "0" }));
  await settle();
  expect(shown()?.textContent).toContain("0.7.0");
  expect(Array.isArray(JSON.parse(localStorage.getItem("hive.updatesSeen")!))).toBe(false);
  cleanup();
  update = { ...update, latest: { bad: 1 } as unknown as string };
  render(banner({ id: "other" }));
  await settle();
  expect(screen.queryByText(/Update available/)).toBeNull();
});
