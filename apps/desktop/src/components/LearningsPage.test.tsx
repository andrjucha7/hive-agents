// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { Providers } from "@/ui/Providers";
import { HttpError, type DashboardPayload, type Instructions, type Learning } from "../api";
import type { HiveEvent } from "../events";
import { LearningsPage, type LearningsClient } from "./LearningsPage";

afterEach(cleanup);

const learning = (id: string, over: Partial<Learning> = {}): Learning => ({
  id, source: "manual", session_id: null, message_id: null, wording: `said ${id}`, meaning: `means ${id}`,
  scope: "global", uses: 0, auto: false, promoted: false, created_at: 1, updated_at: 1, ...over,
});
const version = (n: number): Instructions => ({ version: n, text: `text ${n}`, learning_ids: [], created_at: n || null });

function setup(learnings: Learning[] = [], versions = [version(0)], openMessage?: (id: string, messageId: number) => void) {
  const data = { learnings, versions };
  const director = {
    listLearnings: vi.fn(async () => ({ learnings: data.learnings })),
    listInstructions: vi.fn(async () => ({ versions: data.versions })),
    createLearning: vi.fn(async () => ({ learning: learning("new") })),
    updateLearning: vi.fn(async () => ({ learning: learning("a") })),
    deleteLearning: vi.fn(async () => undefined),
    promote: vi.fn(async () => ({ base_version: 0, text: "next", diff: "+- means a\n" })),
    confirmInstructions: vi.fn(async () => ({ instructions: version(1) })),
    rollbackInstructions: vi.fn(async () => ({ instructions: version(3) })),
  };
  const client = {
    director, dashboard: vi.fn(async () => ({ sessions: [{ id: "s1" }] }) as unknown as DashboardPayload),
  } as unknown as LearningsClient;
  const openSession = vi.fn();
  let emit: (e: HiveEvent) => void = () => {};
  const subscribe = (h: { event: (e: HiveEvent) => void }) => {
    emit = h.event;
    return () => {};
  };
  render(<LearningsPage client={client} subscribe={subscribe} openSession={openSession} openMessage={openMessage} />, { wrapper: Providers });
  return { data, director, openSession, changed: () => act(async () => emit({ type: "director_changed" })) };
}

const row = async (id: string) => within((await screen.findByText(`said ${id}`)).closest("tr")!);
const dialog = async (role = "dialog") => within(await screen.findByRole(role));

it("shows source, wording, meaning, scope, uses and an Auto badge, and links only a session that exists", async () => {
  const { openSession } = setup([
    learning("a", { source: "chat", session_id: "s1", message_id: 7, scope: "project:hive", uses: 42, auto: true }),
    learning("b", { source: "chat", session_id: "gone", message_id: 2 }),
    learning("c", { source: "rule", meaning: "<b>bold</b>" }),
  ]);
  const a = await row("a");
  for (const text of ["means a", "project:hive", "42", "Auto"]) expect(a.getByText(text)).toBeTruthy();
  fireEvent.click(await a.findByRole("button", { name: "Open session" }));
  expect(openSession).toHaveBeenCalledWith("s1");
  const b = await row("b");
  expect(b.queryByRole("button", { name: "Open session" })).toBeNull();
  expect(b.getByText("Deleted session")).toBeTruthy();
  expect(b.queryByText("Auto")).toBeNull();
  expect((await row("c")).getByText("<b>bold</b>")).toBeTruthy();
});

it("adds a learning", async () => {
  const { director } = setup();
  await screen.findByText("No learnings yet.");
  fireEvent.click(screen.getByRole("button", { name: "Add learning" }));
  const d = await dialog();
  expect(d.getByText("The Director answers a worker or guard only from a learning for its role.")).toBeTruthy();
  fireEvent.change(d.getByLabelText("Wording"), { target: { value: "tabs please" } });
  fireEvent.change(d.getByLabelText("Meaning"), { target: { value: "Use tabs" } });
  fireEvent.change(d.getByLabelText("Scope"), { target: { value: "role:worker" } });
  fireEvent.click(d.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(director.createLearning).toHaveBeenCalledWith(
    { wording: "tabs please", meaning: "Use tabs", scope: "role:worker" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(director.listLearnings).toHaveBeenCalledTimes(2);
});

it("edits meaning and scope, keeps the wording, and shows a refused edit", async () => {
  const { director } = setup([learning("a")]);
  fireEvent.click((await row("a")).getByRole("button", { name: "Edit" }));
  const d = await dialog();
  expect(d.queryByLabelText("Wording")).toBeNull();
  fireEvent.change(d.getByLabelText("Meaning"), { target: { value: "Use spaces" } });
  fireEvent.change(d.getByLabelText("Scope"), { target: { value: "project:" } });
  expect((d.getByRole("button", { name: "Save" }) as HTMLButtonElement).disabled).toBe(true);
  fireEvent.change(d.getByLabelText("Project"), { target: { value: "hive" } });
  director.updateLearning.mockRejectedValueOnce(new HttpError("global settings are edited on the coordinator, https://c", 409));
  fireEvent.click(d.getByRole("button", { name: "Save" }));
  expect((await d.findByRole("alert")).textContent).toContain("edited on the coordinator, https://c");
  fireEvent.click(d.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(director.updateLearning).toHaveBeenLastCalledWith("a", { meaning: "Use spaces", scope: "project:hive" });
});

it("deletes only after the confirm step", async () => {
  const { director } = setup([learning("a")]);
  fireEvent.click((await row("a")).getByRole("button", { name: "Delete" }));
  fireEvent.click((await dialog("alertdialog")).getByRole("button", { name: "Cancel" }));
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  expect(director.deleteLearning).not.toHaveBeenCalled();
  fireEvent.click((await row("a")).getByRole("button", { name: "Delete" }));
  fireEvent.click((await dialog("alertdialog")).getByRole("button", { name: "Delete" }));
  await waitFor(() => expect(director.deleteLearning).toHaveBeenCalledWith("a"));
});

it("promotes the selected learnings; a promoted or deleted one cannot be promoted", async () => {
  const { director, data, changed } = setup([learning("a"), learning("b"), learning("c", { promoted: true }), learning("d")]);
  const promote = () => screen.getByRole("button", { name: /^Promote/ }) as HTMLButtonElement;
  const check = async (id: string) => (await row(id)).getByRole("checkbox") as HTMLButtonElement;
  expect((await check("c")).disabled).toBe(true);
  expect(promote().disabled).toBe(true);
  for (const id of ["a", "b", "d"]) fireEvent.click(await check(id));
  data.learnings = data.learnings.filter((l) => l.id !== "d");
  await changed();
  await waitFor(() => expect(promote().textContent).toBe("Promote (2)"));
  fireEvent.click(promote());
  const d = await dialog();
  await d.findByText("+- means a");
  expect(director.promote).toHaveBeenCalledWith(["a", "b"]);
  data.learnings = data.learnings.map((l) => ({ ...l, promoted: true }));
  data.versions = [version(1), version(0)];
  fireEvent.click(d.getByRole("button", { name: "Confirm" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  await screen.findByText("Version 1");
  expect(promote().disabled).toBe(true);
});

it("lists the instructions history and rolls back after a confirm", async () => {
  const { director, data } = setup([learning("a", { promoted: true })], [version(2), version(1), version(0)]);
  const history = within(await screen.findByRole("list", { name: "Instructions history" }));
  const item = (n: number) => within(history.getByText(`Version ${n}`).closest("li")!);
  await history.findByText("Version 2");
  expect(item(2).getByText("Current")).toBeTruthy();
  expect(item(2).queryByRole("button", { name: "Roll back" })).toBeNull();
  expect(item(0).getByText("Built-in default")).toBeTruthy();
  expect(item(1).getByText("text 1")).toBeTruthy();
  fireEvent.click(item(1).getByRole("button", { name: "Roll back" }));
  fireEvent.click((await dialog("alertdialog")).getByRole("button", { name: "Cancel" }));
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  expect(director.rollbackInstructions).not.toHaveBeenCalled();

  data.learnings = [learning("a", { promoted: false })];
  data.versions = [version(3), version(2), version(1), version(0)];
  fireEvent.click(item(1).getByRole("button", { name: "Roll back" }));
  fireEvent.click((await dialog("alertdialog")).getByRole("button", { name: "Roll back" }));
  await waitFor(() => expect(director.rollbackInstructions).toHaveBeenCalledWith(1));
  await history.findByText("Version 3");
  expect(item(3).getByText("Current")).toBeTruthy();
  expect((await row("a")).queryByText("Promoted")).toBeNull();

  director.rollbackInstructions.mockRejectedValueOnce(new Error("no such version"));
  fireEvent.click(item(0).getByRole("button", { name: "Roll back" }));
  fireEvent.click((await dialog("alertdialog")).getByRole("button", { name: "Roll back" }));
  await waitFor(() => expect(director.rollbackInstructions).toHaveBeenCalledWith(0));
  expect((await screen.findByRole("alert")).textContent).toContain("no such version");
});

it("clears a load error when the next load works", async () => {
  const { director, changed } = setup([learning("a")]);
  await row("a");
  director.listLearnings.mockRejectedValueOnce(new Error("offline"));
  await changed();
  expect((await screen.findByRole("alert")).textContent).toContain("offline");
  await changed();
  await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
});

it("trims whitespace around the project name in scope", async () => {
  const { director } = setup([learning("a")]);
  fireEvent.click((await row("a")).getByRole("button", { name: "Edit" }));
  const d = await dialog();
  fireEvent.change(d.getByLabelText("Scope"), { target: { value: "project:" } });
  fireEvent.change(d.getByLabelText("Project"), { target: { value: "  hive  " } });
  fireEvent.click(d.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(director.updateLearning).toHaveBeenCalledWith("a", { meaning: "means a", scope: "project:hive" }));
});

it("clears an action error when another action runs or a load fails", async () => {
  const { director, changed } = setup([learning("a")]);
  director.deleteLearning.mockRejectedValueOnce(new Error("cannot delete"));
  fireEvent.click((await row("a")).getByRole("button", { name: "Delete" }));
  fireEvent.click((await dialog("alertdialog")).getByRole("button", { name: "Delete" }));
  expect((await screen.findByRole("alert")).textContent).toContain("cannot delete");

  director.listLearnings.mockRejectedValueOnce(new Error("offline"));
  await changed();
  expect((await screen.findByRole("alert")).textContent).toContain("offline");
  await changed();
  await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());

  director.deleteLearning.mockRejectedValueOnce(new Error("refused"));
  fireEvent.click((await row("a")).getByRole("button", { name: "Delete" }));
  fireEvent.click((await dialog("alertdialog")).getByRole("button", { name: "Delete" }));
  expect((await screen.findByRole("alert")).textContent).toContain("refused");

  fireEvent.click(screen.getByRole("button", { name: "Add learning" }));
  const d = await dialog();
  fireEvent.change(d.getByLabelText("Wording"), { target: { value: "w" } });
  fireEvent.change(d.getByLabelText("Meaning"), { target: { value: "m" } });
  fireEvent.click(d.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(screen.queryByRole("alert")).toBeNull();
});

it("blocks another delete or rollback while one is in flight", async () => {
  const { director } = setup([learning("a")], [version(1), version(0)]);
  let finish!: (v: { instructions: Instructions }) => void;
  director.rollbackInstructions.mockImplementationOnce(() => new Promise((r) => { finish = r; }));
  const history = within(await screen.findByRole("list", { name: "Instructions history" }));
  fireEvent.click(within(history.getByText("Version 0").closest("li")!).getByRole("button", { name: "Roll back" }));
  const confirm = (await dialog("alertdialog")).getByRole("button", { name: "Roll back" }) as HTMLButtonElement;
  fireEvent.click(confirm);
  expect(confirm.disabled).toBe(true);
  fireEvent.click(confirm);
  expect(director.rollbackInstructions).toHaveBeenCalledTimes(1);
  await act(async () => { finish({ instructions: version(2) }); });
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
});

it("renders an unknown or prototype-key source as plain text", async () => {
  setup([
    learning("a", { source: "__proto__" }),
    learning("b", { source: "toString" }),
  ]);
  expect((await row("a")).getByText("__proto__")).toBeTruthy();
  expect((await row("b")).getByText("toString")).toBeTruthy();
});

it("opens a learning at its message when it knows one", async () => {
  const openMessage = vi.fn();
  const { openSession } = setup([
    learning("a", { source: "chat", session_id: "s1", message_id: 7 }),
    learning("b", { source: "chat", session_id: "s1", message_id: null }),
    learning("c", { source: "chat", session_id: "s1", message_id: undefined as unknown as null }),
    learning("d", { source: "chat", session_id: "s1", message_id: '"bad"]' as unknown as number }),
  ], undefined, openMessage);
  fireEvent.click(await (await row("a")).findByRole("button", { name: "Open session" }));
  expect(openMessage).toHaveBeenCalledExactlyOnceWith("s1", 7);
  expect(openSession).not.toHaveBeenCalled();
  for (const id of ["b", "c", "d"]) {
    fireEvent.click((await row(id)).getByRole("button", { name: "Open session" }));
  }
  expect(openSession).toHaveBeenCalledTimes(3);
  expect(openMessage).toHaveBeenCalledOnce();
});
