// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { pickOption } from "@/test/radix";
import type { PermissionGrant, PermissionValue } from "../api";
import { PermissionsSettings, type PermissionsClient } from "./PermissionsSettings";

afterEach(cleanup);

type Rules = Record<string, Record<string, PermissionValue>>;
const key = (scope: string, id: string) => `${scope}:${id}`;

function fake(rules: Rules = {}, grants: PermissionGrant[] = [], projects = ["hive", "web"]) {
  const state = { rules, grants };
  const client: PermissionsClient = {
    getPermissions: vi.fn(async (scope: string, id: string) => ({ rules: { ...(state.rules[key(scope, id)] ?? {}) } })),
    putPermission: vi.fn(async () => {}),
    listGrants: vi.fn(async () => ({ grants: state.grants })),
    revokeGrant: vi.fn(async () => {}),
  };
  const events: { event: (e: { type: string }) => void; resync: () => void }[] = [];
  const subscribe = (h: (typeof events)[number]) => {
    events.push(h);
    return () => events.splice(events.indexOf(h), 1);
  };
  const emit = (e: { type: string; [k: string]: unknown }) => act(() => events.forEach((h) => h.event(e)));
  render(<PermissionsSettings client={client} host="kvm8" projects={projects} subscribe={subscribe} />);
  return { state, client, emit };
}

const row = (category: string) => screen.getByRole("row", { name: new RegExp(`^${category}`) });

describe("PermissionsSettings", () => {
  it("draws its controls with the Orbit kit and no old class names", async () => {
    fake({ "global:": { shell: "deny" } }, [
      { id: "g", scope: "global", scope_id: "", tool: "Bash", pattern: "ls", created_at: 1766300000, revoked_at: null },
    ]);
    const slot = (el: HTMLElement) => el.getAttribute("data-slot");
    expect(slot(await screen.findByRole("button", { name: "Clear shell" }))).toBe("button");
    expect(slot(screen.getByRole("button", { name: "Revoke" }))).toBe("button");
    expect(slot(screen.getByLabelText("shell Deny"))).toBe("input");
    for (const label of ["Global", "This machine", "Project"]) {
      expect(slot(screen.getByRole("button", { name: label }))).toBe("button");
    }
    expect(screen.getByRole("button", { name: "Global" }).getAttribute("aria-pressed")).toBe("true");
    fireEvent.click(screen.getByRole("button", { name: "Project" }));
    expect(slot(screen.getByRole("combobox", { name: "Project" }))).toBe("select-trigger");
    expect(document.querySelector(".setting-row, select")).toBeNull();
  });

  it("hides the project picker when the machine has no projects", async () => {
    fake({}, [], []);
    fireEvent.click(screen.getByRole("button", { name: "Project" }));
    expect(await screen.findByText("This machine has no projects.")).toBeTruthy();
    expect(screen.queryByRole("combobox", { name: "Project" })).toBeNull();
  });

  it("closes only the project list on Escape", async () => {
    fake();
    fireEvent.click(screen.getByRole("button", { name: "Project" }));
    fireEvent.keyDown(screen.getByRole("combobox", { name: "Project" }), { key: "ArrowDown" });
    const seen = vi.fn();
    window.addEventListener("keydown", seen);
    fireEvent.keyDown(await screen.findByRole("option", { name: "web" }), { key: "Escape" });
    window.removeEventListener("keydown", seen);
    expect(screen.queryByRole("option")).toBeNull();
    expect(seen).not.toHaveBeenCalled();
  });

  it("shows the five categories with Allow, Ask and Deny at the global level", async () => {
    fake({ "global:": { shell: "deny" } });
    await waitFor(() => expect((screen.getByLabelText("shell Deny") as HTMLInputElement).checked).toBe(true));
    for (const c of ["read", "edit", "shell", "web", "mcp"])
      for (const v of ["Allow", "Ask", "Deny"]) expect(screen.getByLabelText(`${c} ${v}`)).toBeTruthy();
    expect(within(row("read")).getByText("Inherited: allow from default")).toBeTruthy();
    expect(within(row("shell")).getByRole("button", { name: "Clear shell" })).toBeTruthy();
    expect(within(row("read")).queryByRole("button", { name: "Clear read" })).toBeNull();
  });

  it("shows what the machine and project levels inherit", async () => {
    const f = fake({ "global:": { shell: "deny" }, "machine:kvm8": { web: "allow" }, "project:web": { shell: "allow" } });
    fireEvent.click(screen.getByRole("button", { name: "This machine" }));
    await waitFor(() => expect(within(row("shell")).getByText("Inherited: deny from global")).toBeTruthy());
    expect((screen.getByLabelText("web Allow") as HTMLInputElement).checked).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Project" }));
    await pickOption(screen.getByRole("combobox", { name: "Project" }), "web");
    await waitFor(() => expect((screen.getByLabelText("shell Allow") as HTMLInputElement).checked).toBe(true));
    expect(within(row("web")).getByText("Inherited: allow from machine")).toBeTruthy();
    expect(within(row("mcp")).getByText("Inherited: ask from default")).toBeTruthy();
    expect(f.client.getPermissions).toHaveBeenCalledWith("project", "web");
  });

  it("ignores a slow answer for a project that is no longer selected", async () => {
    const f = fake({ "project:hive": { shell: "deny" } });
    await waitFor(() => expect(f.client.listGrants).toHaveBeenCalled());
    let late: (v: { rules: Record<string, PermissionValue> }) => void = () => {};
    const get = vi.mocked(f.client.getPermissions);
    const base = get.getMockImplementation()!;
    get.mockImplementation((scope, id) => (id === "web" ? new Promise((r) => (late = r)) : base(scope, id)));
    fireEvent.click(screen.getByRole("button", { name: "Project" }));
    await pickOption(screen.getByRole("combobox", { name: "Project" }), "web");
    await pickOption(screen.getByRole("combobox", { name: "Project" }), "hive");
    await waitFor(() => expect((screen.getByLabelText("shell Deny") as HTMLInputElement).checked).toBe(true));
    await act(async () => late({ rules: { shell: "allow" } }));
    expect((screen.getByLabelText("shell Deny") as HTMLInputElement).checked).toBe(true);
  });

  it("puts a changed cell and a cleared one", async () => {
    const f = fake({ "machine:kvm8": { edit: "ask" } });
    fireEvent.click(screen.getByRole("button", { name: "This machine" }));
    await waitFor(() => screen.getByRole("button", { name: "Clear edit" }));
    fireEvent.click(screen.getByLabelText("shell Deny"));
    expect(f.client.putPermission).toHaveBeenCalledWith("machine", "kvm8", "shell", "deny");
    fireEvent.click(screen.getByRole("button", { name: "Clear edit" }));
    expect(f.client.putPermission).toHaveBeenCalledWith("machine", "kvm8", "edit", null);
  });

  it("updates the grid from permissions_changed without a reload", async () => {
    const f = fake();
    await waitFor(() => within(row("shell")).getByText("Inherited: ask from default"));
    f.state.rules["global:"] = { shell: "deny" };
    f.emit({ type: "permissions_changed", scope: "global", scope_id: "" });
    await waitFor(() => expect((screen.getByLabelText("shell Deny") as HTMLInputElement).checked).toBe(true));
  });

  it("lists active grants and revokes one", async () => {
    const g = (id: string, revoked: number | null): PermissionGrant => ({
      id, scope: "project", scope_id: "hive", tool: "Bash", pattern: `npm ${id}*`, created_at: 1766300000, revoked_at: revoked,
    });
    const f = fake({}, [g("test", null), g("old", 1766300100)]);
    const list = await screen.findByRole("list", { name: "Always allowed" });
    expect(within(list).getAllByRole("listitem")).toHaveLength(1);
    expect(within(list).getByText("Bash")).toBeTruthy();
    expect(within(list).getByText("npm test*")).toBeTruthy();
    expect(within(list).getByText("project hive")).toBeTruthy();
    fireEvent.click(within(list).getByRole("button", { name: "Revoke" }));
    expect(f.client.revokeGrant).toHaveBeenCalledWith("test");
    f.state.grants = [g("test", 1766300200)];
    f.emit({ type: "permissions_changed", scope: "project", scope_id: "hive" });
    await waitFor(() => expect(screen.getByText("No active grants.")).toBeTruthy());
  });
});
