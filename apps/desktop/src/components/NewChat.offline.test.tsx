// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { Providers } from "../ui/Providers";
import { NewChat } from "./NewChat";
import { tuiBlock } from "./TuiPane";

afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

it("says on a click why the buttons of a new conversation are off", async () => {
  vi.stubGlobal("fetch", vi.fn(async () => new Response("{}", { status: 200 })));
  const terminal = vi.fn();
  const add = vi.fn();
  const app = render(<NewChat host={{ id: "h", label: "Box", url: "http://h" }} folders={[{ id: "w", name: "work", path: "/w", created_at: 0, repos: [] }]}
    connected={false} open={false} toggle={() => {}} select={() => {}} add={add} terminal={terminal} start={() => {}} tuiBlock={tuiBlock}
    draft="" setDraft={() => {}} busy={false} palette={() => {}} />, { wrapper: Providers });
  fireEvent.click(screen.getByTitle("Open host terminal"));
  expect((await screen.findByRole("status")).textContent).toBe("The machine is not connected");
  expect(terminal).not.toHaveBeenCalled();
  fireEvent.keyDown(document, { key: "Escape" });
  fireEvent.click(screen.getByTitle("Add workspace"));
  expect((await screen.findByRole("status")).textContent).toBe("The machine is not connected");
  expect(add).not.toHaveBeenCalled();
  fireEvent.keyDown(document, { key: "Escape" });
  const view = screen.getByRole("radio", { name: "Terminal view" }).closest("[title]")!;
  fireEvent.click(view);
  expect((await screen.findByRole("status")).textContent).toBe(view.getAttribute("title"));
  fireEvent.keyDown(document, { key: "Escape" });
  app.rerender(<NewChat host={{ id: "h", label: "Box", url: "http://h" }} folders={[]}
    connected={false} open={false} toggle={() => {}} select={() => {}} add={add} terminal={terminal} start={() => {}} tuiBlock={tuiBlock}
    draft="" setDraft={() => {}} busy={false} palette={() => {}} />);
  fireEvent.click(screen.getByRole("button", { name: "Add folder" }));
  expect((await screen.findByRole("status")).textContent).toBe("The machine is not connected");
  expect(add).not.toHaveBeenCalled();
});
