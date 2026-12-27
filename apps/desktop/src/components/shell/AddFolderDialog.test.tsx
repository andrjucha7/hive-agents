// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useState } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { AddFolderDialog, type AddFolderForm } from "./AddFolderDialog";

const form: AddFolderForm = {
  host: { id: "h1", label: "Box", url: "http://localhost:4317" }, name: "", path: "", createDir: false,
};
const folder = (path: string, over: object = {}) => ({ name: path.split("/").pop(), path, directory: true, repo: false, link: false, ...over });
/** The made-up machine: its answers by path. */
const answers: Record<string, object> = {
  "": { path: null, parent: null, truncated: false, entries: [folder("/home/ada", { name: "/home/ada" }), folder("/home/ada/projects", { name: "/home/ada/projects" })] },
  "/": { path: "/", parent: null, truncated: false, entries: [folder("/home")] },
  "/home": { path: "/home", parent: "/", truncated: false, entries: [folder("/home/ada")] },
  "/home/ada": { path: "/home/ada", parent: "/home", truncated: false, entries: [folder("/home/ada/projects"), folder("/home/ada/locked"), folder("/home/ada/link", { link: true })] },
  "/home/ada?hidden": { path: "/home/ada", parent: "/home", truncated: false, entries: [folder("/home/ada/.config")] },
  "/home/ada/projects": { path: "/home/ada/projects", parent: "/home/ada", truncated: true, entries: [folder("/home/ada/projects/shop", { repo: true })] },
  "/home/ada/projects/shop": { path: "/home/ada/projects/shop", parent: "/home/ada/projects", truncated: false, entries: [] },
};
const seen = vi.fn();
const close = vi.fn();
const submit = vi.fn();
function Held({ start }: { start: AddFolderForm }) {
  const [now, setNow] = useState(start);
  seen(now);
  return <AddFolderDialog form={now} change={setNow} close={close} submit={submit} />;
}
const open = (over: Partial<AddFolderForm> = {}) => render(<Held start={{ ...form, ...over }} />);
const last = () => seen.mock.lastCall![0] as AddFolderForm;
const label = () => screen.getByLabelText<HTMLInputElement>("Folder label");
const row = (name: string) => within(screen.getByRole("list", { name: "Folders" })).findByRole("button", { name });

beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal("fetch", vi.fn(async (input: string) => {
    const url = new URL(input);
    const path = url.searchParams.get("path") ?? "";
    const body = answers[url.searchParams.get("hidden") === "true" ? `${path}?hidden` : path];
    if (url.pathname !== "/api/folders" || !body) return new Response(JSON.stringify({ error: `hived may not read ${path}` }), { status: 400 });
    return new Response(JSON.stringify(body));
  }));
});
afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

it("goes from the start places to a folder two levels down, without typing", async () => {
  open();
  fireEvent.click(await row("/home/ada"));
  fireEvent.click(await row("projects"));
  const shop = await row("shop Repository");
  expect(screen.getByText(/Only the first 1 folders show/)).toBeTruthy();
  fireEvent.click(shop);
  expect(await screen.findByText("No subfolders here.")).toBeTruthy();
  expect(last()).toMatchObject({ path: "/home/ada/projects/shop", name: "shop" });
  fireEvent.click(screen.getByRole("button", { name: "Add this folder" }));
  expect(submit).toHaveBeenCalledTimes(1);
});

it("goes back up on the path line, and to the start places", async () => {
  open({ path: "/home/ada/projects" });
  await row("shop Repository");
  const path = within(screen.getByRole("navigation", { name: "Open folder" }));
  fireEvent.click(path.getByRole("button", { name: "ada" }));
  await row("projects");
  expect(last()).toMatchObject({ path: "/home/ada", name: "ada" });
  fireEvent.click(path.getByRole("button", { name: "Places" }));
  await row("/home/ada");
  expect(last()).toMatchObject({ path: "", name: "" });
  expect(screen.getByRole<HTMLButtonElement>("button", { name: "Add this folder" }).disabled).toBe(true);
});

it("keeps a label that the user wrote", async () => {
  open();
  await row("/home/ada");
  fireEvent.change(label(), { target: { value: "Mine" } });
  fireEvent.click(await row("/home/ada"));
  await row("projects");
  expect(last()).toMatchObject({ path: "/home/ada", name: "Mine" });
});

it("says why a folder does not open, and stays where it is", async () => {
  open({ path: "/home/ada" });
  fireEvent.click(await row("locked"));
  expect((await screen.findByRole("alert")).textContent).toContain("hived may not read /home/ada/locked");
  await row("projects");
  expect(last().path).toBe("/home/ada");
  expect((await row("link Link") as HTMLButtonElement).disabled).toBe(true);
});

it("shows hidden folders only on request, without clobbering a typed path", async () => {
  open({ path: "/home/ada" });
  await row("projects");
  fireEvent.change(screen.getByLabelText("Folder path"), { target: { value: "/srv/custom" } });
  fireEvent.click(screen.getByRole("checkbox", { name: "Show hidden" }));
  await row(".config");
  expect(last().path).toBe("/srv/custom");
});

it("fills / as the label when opening root and submits on Enter from the inputs", async () => {
  open({ path: "/home/ada" });
  await row("projects");
  const pathNav = within(screen.getByRole("navigation", { name: "Open folder" }));
  fireEvent.click(pathNav.getByRole("button", { name: "/" }));
  await row("home");
  expect(last()).toMatchObject({ path: "/", name: "/" });
  expect(screen.getByRole<HTMLButtonElement>("button", { name: "Add this folder" }).disabled).toBe(false);
  fireEvent.submit(label().closest("form")!);
  expect(submit).toHaveBeenCalledTimes(1);
});

it("works with the arrow keys", async () => {
  open();
  const first = await row("/home/ada");
  first.focus();
  fireEvent.keyDown(first, { key: "ArrowDown" });
  expect(document.activeElement).toBe(await row("/home/ada/projects"));
  fireEvent.keyDown(document.activeElement!, { key: "ArrowUp" });
  fireEvent.keyDown(document.activeElement!, { key: "ArrowRight" });
  // The keys stay in the list.
  await waitFor(async () => expect(document.activeElement).toBe(await row("projects")));
  fireEvent.keyDown(document.activeElement!, { key: "ArrowLeft" });
  await waitFor(async () => expect(document.activeElement).toBe(await row("ada")));
  expect(last().path).toBe("/home");
});

it("still takes a typed path, and creates it on request", async () => {
  open();
  await row("/home/ada");
  fireEvent.change(screen.getByLabelText("Folder path"), { target: { value: "/srv/new" } });
  fireEvent.change(label(), { target: { value: "New" } });
  fireEvent.click(screen.getByRole("checkbox", { name: /Create directory/ }));
  expect(last()).toMatchObject({ path: "/srv/new", name: "New", createDir: true });
});

it("is a Radix dialog with its title as name", async () => {
  open();
  const dialog = screen.getByRole("dialog", { name: "Add Folder on Box" });
  expect(dialog.classList).toContain("rt-DialogContent");
  expect(document.activeElement).toBe(label());
  await row("/home/ada");
});

it("closes on Cancel, Close and Escape", () => {
  open();
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  expect(close).toHaveBeenCalledTimes(1);
  fireEvent.click(screen.getByTitle("Close"));
  expect(close).toHaveBeenCalledTimes(2);
  fireEvent.keyDown(document.activeElement!, { key: "Escape" });
  expect(close).toHaveBeenCalledTimes(3);
});

it("closes on the backdrop but not inside the dialog", async () => {
  open();
  // Radix listens for outside presses from the next tick on, and closes a tick after the click.
  const tick = () => new Promise((r) => setTimeout(r, 10));
  const press = async (el: Element) => { fireEvent.pointerDown(el); fireEvent.click(el); await tick(); };
  await tick();
  await press(screen.getByRole("heading"));
  expect(close).not.toHaveBeenCalled();
  await press(document.querySelector(".rt-DialogOverlay")!);
  expect(close).toHaveBeenCalledTimes(1);
});
