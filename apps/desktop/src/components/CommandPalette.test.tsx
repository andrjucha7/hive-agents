// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { afterEach, expect, it, vi } from "vitest";
import type { HostConfig, HostSessionRef, Snippet } from "../api";
import { CommandPalette } from "./CommandPalette";

afterEach(cleanup);

const snip = (name: string): Snippet => ({
  id: name, name, kind: "prompt", folder: "", favorite: false, slash: null, shortcut: null,
  tags: [], content: `do ${name}`, steps: [], variables: [], created_at: 0, updated_at: 0,
});
const host = (id: string, label: string): HostConfig => ({ id, label, url: `http://${id}.local` });
const sess = (project: string, slice?: string): HostSessionRef => ({
  hostId: "h1", hostLabel: "vps", hostUrl: "http://h1.local",
  session: {
    id: `${project}-${slice ?? ""}`, project, slice: slice ?? null, role: "worker", status: "idle",
    worktree: `/work/${project}`, created_at: 0,
  } as HostSessionRef["session"],
});
const open = (session = true, extra: { hosts?: HostConfig[]; sessions?: HostSessionRef[] } = {}) => {
  const h = {
    onRunSnippet: vi.fn(), onInsertSnippet: vi.fn(), onSelectSession: vi.fn(),
    onOpenHostTerminal: vi.fn(), onOpenSettings: vi.fn(), onClose: vi.fn(),
  };
  render(
    <CommandPalette hosts={extra.hosts ?? []} sessions={extra.sessions ?? []}
      snippets={[snip("Deploy"), snip("Review")]}
      {...h} onRunSnippet={session ? h.onRunSnippet : undefined} />,
  );
  return h;
};
const entry = (name: string) => screen.getByRole("button", { name: new RegExp(`^${name}`) });
const named = (name: string) => expect.objectContaining({ name });

it("runs a snippet on click", () => {
  const h = open();
  fireEvent.click(entry("Review"));
  expect(h.onRunSnippet).toHaveBeenCalledWith(named("Review"));
  expect(h.onInsertSnippet).not.toHaveBeenCalled();
  expect(h.onClose).toHaveBeenCalled();
});

it("inserts a snippet on Alt+Enter", () => {
  const h = open();
  fireEvent.keyDown(entry("Review"), { key: "Enter", altKey: true });
  expect(h.onInsertSnippet).toHaveBeenCalledWith(named("Review"));
  expect(h.onRunSnippet).not.toHaveBeenCalled();
  expect(h.onClose).toHaveBeenCalled();
});

it("takes the first match from the search box: Enter runs, Alt+Enter inserts", () => {
  const h = open();
  const search = screen.getByRole("textbox");
  fireEvent.keyDown(search, { key: "Enter" });
  expect(h.onRunSnippet).not.toHaveBeenCalled();
  fireEvent.change(search, { target: { value: "rev" } });
  fireEvent.keyDown(search, { key: "Enter" });
  expect(h.onRunSnippet).toHaveBeenCalledWith(named("Review"));
  fireEvent.keyDown(search, { key: "Enter", altKey: true });
  expect(h.onInsertSnippet).toHaveBeenCalledWith(named("Review"));
});

it("inserts when no session is open", () => {
  const h = open(false);
  fireEvent.click(entry("Deploy"));
  expect(h.onInsertSnippet).toHaveBeenCalledWith(named("Deploy"));
});

/** A message box with the palette over it, opened while the box has the focus, as with ⌘K. */
function Page() {
  const [shown, setShown] = useState(false);
  const pick = () => screen.getByLabelText("Message").focus();
  return (
    <>
      <textarea aria-label="Message" onKeyDown={() => setShown(true)} />
      <input aria-label="Other" />
      {shown && <CommandPalette hosts={[]} sessions={[]} snippets={[snip("Deploy")]} onClose={() => setShown(false)}
        onSelectSession={() => {}} onOpenHostTerminal={() => {}} onRunSnippet={pick} onInsertSnippet={pick}
        onOpenSettings={() => screen.getByLabelText("Other").focus()} />}
    </>
  );
}
const openOverBox = () => {
  render(<Page />);
  const box = screen.getByLabelText("Message");
  box.focus();
  fireEvent.keyDown(box, { key: "k", ctrlKey: true });
};
/** Radix handles the focus in a timer after the dialog closes. */
const settle = () => act(() => new Promise((r) => setTimeout(r, 10)));

it("is a dialog with the focus in the search box", () => {
  openOverBox();
  expect(screen.getByRole("dialog", { name: "Command palette" })).toBeTruthy();
  expect(document.activeElement).toBe(screen.getByRole("textbox"));
});

it("closes on Escape without closing Settings behind it", () => {
  openOverBox();
  const escape = vi.fn();
  window.addEventListener("keydown", escape);
  fireEvent.keyDown(screen.getByRole("textbox"), { key: "Escape" });
  window.removeEventListener("keydown", escape);
  expect(screen.queryByRole("dialog")).toBeNull();
  // App.tsx closes Settings on an Escape that reaches the window.
  expect(escape).not.toHaveBeenCalled();
});

it("selects sessions on click and prefers them over snippets on Enter", () => {
  const alpha = sess("deploy-api", "auth");
  const h = open(true, { sessions: [alpha] });
  fireEvent.click(entry("deploy-api"));
  expect(h.onSelectSession).toHaveBeenCalledWith(alpha);
  expect(h.onClose).toHaveBeenCalled();

  h.onSelectSession.mockClear();
  const search = screen.getByRole("textbox");
  fireEvent.change(search, { target: { value: "deploy" } });
  fireEvent.keyDown(search, { key: "Enter" });
  expect(h.onSelectSession).toHaveBeenCalledWith(alpha);
  expect(h.onRunSnippet).not.toHaveBeenCalled();

  fireEvent.keyDown(search, { key: "Enter", altKey: true });
  expect(h.onInsertSnippet).toHaveBeenCalledWith(named("Deploy"));
});

it("filters and opens a host terminal", () => {
  const prod = host("prod", "Prod VPS");
  const h = open(true, { hosts: [prod, host("dev", "Dev Box")] });
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "prod" } });
  expect(screen.queryByRole("button", { name: /Dev Box/ })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: /Prod VPS/ }));
  expect(h.onOpenHostTerminal).toHaveBeenCalledWith(prod);
  expect(h.onClose).toHaveBeenCalled();
});

it("leaves the focus where the chosen item puts it", async () => {
  openOverBox();
  fireEvent.click(entry("Settings"));
  await settle();
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(document.activeElement).toBe(screen.getByLabelText("Other"));
});
