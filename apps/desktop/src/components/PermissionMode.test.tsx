// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { pickOption } from "@/test/radix";
import { Providers } from "@/ui/Providers";
import type { CliPermissions, PermissionValue } from "../api";
import { PermissionMode, UnsupportedNote, type ModeClient } from "./PermissionMode";

afterEach(cleanup);

const modes = (unsupported: string[]): CliPermissions => ({
  modes: { enforced: ["plan", "ask", "auto_edit", "full"].filter((m) => !unsupported.includes(m)), unsupported },
  categories: { enforced: [], unsupported: [] },
});

function fake(session: Record<string, PermissionValue> = {}) {
  const client: ModeClient = {
    getCliPermissions: vi.fn(async () => ({
      modes: ["plan", "ask", "auto_edit", "full"],
      default_mode: "auto_edit",
      clis: { claude: modes([]), codex: modes(["ask"]), pi: modes(["ask"]), agy: modes(["ask"]) },
    })),
    getSessionPermissions: vi.fn(async () => ({
      permissions: {
        read: { value: "allow" as PermissionValue, source_scope: "default" },
        shell: { value: "deny" as PermissionValue, source_scope: "project" },
        web: { value: session.web ?? ("ask" as PermissionValue), source_scope: session.web ? "session" : "default" },
      },
    })),
    getPermissions: vi.fn(async () => ({ rules: session })),
    putPermission: vi.fn(async () => ({})),
  };
  return client;
}

function picker(cli = "claude", value = "auto_edit", sessionId = "s1", client = fake()) {
  const onChange = vi.fn();
  render(
    <Providers>
      <PermissionMode client={client} cli={cli} value={value} onChange={onChange} sessionId={sessionId} />
    </Providers>,
  );
  return { onChange, client };
}

const select = () => screen.getByRole("combobox", { name: "Permission mode" });
const pick = (name: string | RegExp) => pickOption(select(), name);
/** Opens the menu, waits for these options, optionally checks them, and closes the menu. */
const expectLabels = async (names: string[], check?: () => void) => {
  fireEvent.keyDown(select(), { key: "ArrowDown" });
  await waitFor(() => expect(screen.getAllByRole("option").map((o) => o.textContent)).toEqual(names));
  check?.();
  fireEvent.keyDown(screen.getByRole("listbox"), { key: "Escape" });
  await waitFor(() => expect(screen.queryByRole("listbox")).toBeNull());
};

describe("PermissionMode", () => {
  it("offers Plan, Ask, Auto-edit and Full access and reports a choice", async () => {
    const { onChange } = picker();
    expect(select().textContent).toBe("Auto-edit");
    await expectLabels(["Plan", "Ask", "Auto-edit", "Full access"]);
    await pick("Plan");
    expect(onChange).toHaveBeenCalledWith("plan");
  });

  it("labels a mode codex cannot enforce, but keeps it selectable", async () => {
    const { onChange } = picker("codex");
    await expectLabels(
      ["Plan", "Ask — not enforced by codex, runs read-only", "Auto-edit", "Full access"],
      () => expect(screen.getByRole("option", { name: /^Ask/ }).getAttribute("aria-disabled")).toBeNull(),
    );
    await pick(/^Ask/);
    expect(onChange).toHaveBeenCalledWith("ask");
  });

  it("labels the modes per CLI", async () => {
    picker("pi");
    await expectLabels(["Plan", "Ask — not enforced by pi", "Auto-edit", "Full access"]);
    cleanup();
    picker("agy");
    await expectLabels([
      "Plan",
      "Ask — not enforced by agy, runs read-only",
      "Auto-edit — edits files, no shell commands",
      "Full access",
    ]);
    cleanup();
    picker("claude");
    await expectLabels(["Plan", "Ask", "Auto-edit", "Full access"]);
  });

  it("shows only the mode name and a warning icon on the closed picker of a CLI that cannot enforce it", async () => {
    picker("agy", "ask");
    const full = "Ask — not enforced by agy, runs read-only";
    const icon = await within(select()).findByRole("img", { name: full });
    expect(icon).toBeTruthy();
    expect(select().textContent).toBe("Ask");
    expect(select().title).toBe(full);
    cleanup();
    picker("agy");
    await waitFor(() => expect(select().title).toBe("Auto-edit — edits files, no shell commands"));
    expect(select().textContent).toBe("Auto-edit");
    expect(within(select()).queryByRole("img")).toBeNull();
    cleanup();
    const { client } = picker("claude");
    await waitFor(() => expect(client.getCliPermissions).toHaveBeenCalled());
    expect(within(select()).queryByRole("img")).toBeNull();
    expect(select().title).toBe("");
  });

  it("asks once per session before Full access", async () => {
    const { onChange } = picker("claude", "auto_edit", "s-full");
    await pick("Full access");
    expect(onChange).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(onChange).not.toHaveBeenCalled();
    await pick("Full access");
    fireEvent.click(screen.getByRole("button", { name: "Allow full access" }));
    expect(onChange).toHaveBeenCalledWith("full");
    cleanup();
    const again = picker("claude", "auto_edit", "s-full");
    await pick("Full access");
    expect(again.onChange).toHaveBeenCalledWith("full");
    cleanup();
    const other = picker("claude", "auto_edit", "s-other");
    await pick("Full access");
    expect(other.onChange).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "Allow full access" })).toBeTruthy();
  });

  it("asks again in every new chat, before the session exists", async () => {
    const first = picker("claude", "auto_edit", "");
    await pick("Full access");
    fireEvent.click(screen.getByRole("button", { name: "Allow full access" }));
    expect(first.onChange).toHaveBeenCalledWith("full");
    cleanup();
    const next = picker("claude", "auto_edit", "");
    await pick("Full access");
    expect(next.onChange).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "Allow full access" })).toBeTruthy();
  });

  it("sets a session override and shows the inherited value otherwise", async () => {
    const { client } = picker("claude", "auto_edit", "s1", fake({ web: "allow" }));
    fireEvent.click(screen.getByRole("button", { name: "Session overrides" }));
    const pop = await screen.findByRole("dialog", { name: "Session overrides" });
    const shell = within(pop).getByRole("combobox", { name: "shell" });
    const web = within(pop).getByRole("combobox", { name: "web" });
    await waitFor(() => expect(shell.textContent).toBe("Inherit (deny from project)"));
    expect(web.textContent).toBe("Allow");
    await pickOption(shell, "Allow");
    expect(client.putPermission).toHaveBeenCalledWith("session", "s1", "shell", "allow");
    await pickOption(web, "Inherit");
    expect(client.putPermission).toHaveBeenCalledWith("session", "s1", "web", null);
  });

  it("has no session overrides before a session exists", () => {
    picker("claude", "auto_edit", "");
    expect(screen.queryByRole("button", { name: "Session overrides" })).toBeNull();
  });

  it("reverts an override and shows an error when saving fails", async () => {
    const client = fake();
    vi.mocked(client.putPermission).mockRejectedValueOnce(new Error("offline"));
    picker("claude", "auto_edit", "s1", client);
    fireEvent.click(screen.getByRole("button", { name: "Session overrides" }));
    const pop = await screen.findByRole("dialog", { name: "Session overrides" });
    const shell = within(pop).getByRole("combobox", { name: "shell" });
    await waitFor(() => expect(shell.textContent).toBe("Inherit (deny from project)"));
    await pickOption(shell, "Allow");
    await waitFor(() => expect(pop.textContent).toContain("offline"));
    expect(shell.textContent).toBe("Inherit (deny from project)");
    await pickOption(shell, "Ask");
    await waitFor(() => expect(shell.textContent).toBe("Ask"));
    expect(pop.textContent).not.toContain("offline");
  });

  it("closes overrides and full-access confirmation when the session changes", async () => {
    const client = fake({ web: "allow" });
    const onChange = vi.fn();
    const view = render(
      <Providers>
        <PermissionMode client={client} cli="claude" value="auto_edit" onChange={onChange} sessionId="s-a" />
      </Providers>,
    );
    fireEvent.click(screen.getByRole("button", { name: "Session overrides" }));
    await screen.findByRole("dialog", { name: "Session overrides" });
    view.rerender(
      <Providers>
        <PermissionMode client={client} cli="claude" value="auto_edit" onChange={onChange} sessionId="s-b" />
      </Providers>,
    );
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Session overrides" })).toBeNull());

    await pick("Full access");
    expect(screen.getByRole("alertdialog")).toBeTruthy();
    view.rerender(
      <Providers>
        <PermissionMode client={client} cli="claude" value="auto_edit" onChange={onChange} sessionId="s-c" />
      </Providers>,
    );
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  });
});

describe("UnsupportedNote", () => {
  it("shows a muted note when the meta lists unsupported items", () => {
    render(<UnsupportedNote meta={{ cli: "codex", unsupported: ["ask", "web"] }} />);
    expect(screen.getByText("Ask, web: not enforced by codex")).toBeTruthy();
  });

  it("shows nothing when all is enforced", () => {
    const { container } = render(<UnsupportedNote meta={{ cli: "claude", unsupported: [] }} />);
    expect(container.textContent).toBe("");
    render(<UnsupportedNote meta={null} />);
    expect(container.textContent).toBe("");
  });
});
