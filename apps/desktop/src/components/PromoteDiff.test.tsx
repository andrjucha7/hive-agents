// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { Providers } from "@/ui/Providers";
import { HttpError, type Promotion } from "../api";
import { PromoteDiff } from "./PromoteDiff";

afterEach(cleanup);

const preview = (base_version: number, line = "- Use tabs"): Promotion => ({
  base_version, text: `v${base_version} text`,
  diff: `--- version ${base_version}\n+++ proposed\n@@ -1,1 +1,2 @@\n # Rules\n+${line}\n`,
});
const button = (name: string) => screen.getByRole("button", { name });

function setup() {
  const api = {
    promote: vi.fn(async () => preview(2)),
    confirmInstructions: vi.fn(async () => ({ instructions: { version: 3, text: "", learning_ids: [], created_at: 1 } })),
  };
  const close = vi.fn();
  const saved = vi.fn();
  render(<PromoteDiff api={api} ids={["a", "b"]} close={close} saved={saved} />, { wrapper: Providers });
  return { api, close, saved };
}

it("shows the diff first and saves the previewed version only on Confirm", async () => {
  const { api, saved } = setup();
  expect((await screen.findByText("+- Use tabs")).getAttribute("data-change")).toBe("added");
  expect(api.promote).toHaveBeenCalledWith(["a", "b"]);
  expect(api.confirmInstructions).not.toHaveBeenCalled();
  fireEvent.click(button("Confirm"));
  await waitFor(() => expect(saved).toHaveBeenCalledTimes(1));
  expect(api.confirmInstructions).toHaveBeenCalledWith({ base_version: 2, text: "v2 text", learning_ids: ["a", "b"] });
});

it("shows a reload message on a stale base; Reload brings the new diff", async () => {
  const { api, saved } = setup();
  await screen.findByText("+- Use tabs");
  api.confirmInstructions.mockRejectedValueOnce(new HttpError("the instructions changed: the current version is 5", 409));
  fireEvent.click(button("Confirm"));
  expect((await screen.findByRole("alert")).textContent).toContain("Reload");
  expect((button("Confirm") as HTMLButtonElement).disabled).toBe(true);
  expect(saved).not.toHaveBeenCalled();
  api.promote.mockResolvedValueOnce(preview(5));
  fireEvent.click(button("Reload"));
  await screen.findByText("--- version 5");
  expect(screen.queryByRole("alert")).toBeNull();
  fireEvent.click(button("Confirm"));
  await waitFor(() => expect(api.confirmInstructions).toHaveBeenLastCalledWith(expect.objectContaining({ base_version: 5 })));
});

it("shows the server's text when a member machine refuses the edit", async () => {
  const { api } = setup();
  await screen.findByText("+- Use tabs");
  api.confirmInstructions.mockRejectedValueOnce(new HttpError("global settings are edited on the coordinator, https://c", 409));
  fireEvent.click(button("Confirm"));
  expect((await screen.findByRole("alert")).textContent).toBe("global settings are edited on the coordinator, https://c");
  expect(screen.queryByRole("button", { name: "Reload" })).toBeNull();
});

it("renders model-written text as plain text", async () => {
  const { api } = setup();
  cleanup();
  api.promote.mockResolvedValueOnce(preview(2, "<img src=x>"));
  render(<PromoteDiff api={api} ids={["a"]} close={vi.fn()} saved={vi.fn()} />, { wrapper: Providers });
  await screen.findByText("+<img src=x>");
  expect(document.querySelector("img")).toBeNull();
});
