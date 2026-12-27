// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { MachinesSettings } from "./MachinesSettings";
import type { Machine } from "./SettingsPage";

beforeEach(() => void vi.stubGlobal("fetch", vi.fn(async () => new Response("{}", { status: 200 }))));
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});
const machine = (id: string, over: Partial<Machine> = {}): Machine =>
  ({ host: { id, url: `http://${id}`, label: id }, connected: false, error: null, dashboard: null, snippets: [], ...over });

it("lists the machines, opens the page of one, keeps it while offline and goes back", () => {
  const refresh = vi.fn(async () => {});
  const list = (kvm4: Partial<Machine>) => <MachinesSettings machines={[machine("kvm8"), machine("kvm4", kvm4)]} refresh={refresh} />;
  const { rerender } = render(list({ connected: true }));
  expect(screen.getByRole("button", { name: "Open kvm8" })).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Open kvm4" }));
  expect(screen.getByRole("heading", { name: "kvm4" })).toBeTruthy();
  expect(screen.queryByText("http://kvm8")).toBeNull();
  rerender(list({ error: "Failed to fetch" }));
  expect(screen.getByRole("heading", { name: "kvm4" })).toBeTruthy();
  expect(screen.getByText("Offline")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Refresh connection" }));
  expect(refresh).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ id: "kvm4" }));
  fireEvent.click(screen.getByRole("button", { name: "All machines" }));
  expect(screen.getByText("http://kvm8")).toBeTruthy();
});
