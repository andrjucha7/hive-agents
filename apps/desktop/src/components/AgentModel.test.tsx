// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { pickOption } from "@/test/radix";
import type { HivedClient, RoleConfig, Session } from "../api";
import { AgentMenu } from "./AgentModel";

afterEach(cleanup);

const session = { id: "w1", project: "demo", slice: "s1", role: "worker", cli: "claude", model: "opus", effort: "high" } as Session;
const entry = { cli: "claude", models: [{ id: "opus", label: "Opus" }, { id: "sonnet", label: "Sonnet" }], efforts: ["low", "high"] };

function setup(putNextStart = vi.fn(async (_: string, next: RoleConfig) => ({ next_start: next })), next?: RoleConfig) {
  const client = { listProviders: async () => ({ providers: [entry] }), agents: { putNextStart } } as unknown as HivedClient;
  const saved = vi.fn();
  render(<AgentMenu name="Worker · s1" session={session} cli="claude" client={client} next={next} saved={saved} />);
  fireEvent.click(screen.getByRole("button", { name: "Session menu" }));
  fireEvent.click(screen.getByRole("button", { name: "Model & effort" }));
  return { putNextStart, saved };
}

it("saves a model with its CLI for the next start and says when it applies", async () => {
  const { putNextStart, saved } = setup();
  expect(screen.getByLabelText("Model").textContent).toBe("No change (opus)");
  expect(screen.getByLabelText("Effort").textContent).toBe("No change (high)");
  expect(screen.getByText(/applies at next start/i)).toBeTruthy();
  await pickOption(screen.getByLabelText("Model"), "Sonnet");
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(putNextStart).toHaveBeenCalledWith("w1", { cli: "claude", model: "sonnet", effort: null }));
  expect((await screen.findByRole("status")).textContent).toBe("Saved. Applies at next start.");
  expect(saved).toHaveBeenCalledWith({ cli: "claude", model: "sonnet", effort: null });
});

it("shows the values that wait, and clears them with No change", async () => {
  const { putNextStart } = setup(undefined, { cli: "claude", model: "sonnet", effort: "low" });
  await waitFor(() => expect(screen.getByLabelText("Model").textContent).toBe("Sonnet"));
  await pickOption(screen.getByLabelText("Model"), "No change (opus)");
  await pickOption(screen.getByLabelText("Effort"), "No change (high)");
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(putNextStart).toHaveBeenCalledWith("w1", { cli: null, model: null, effort: null }));
});

it("shows why a save failed", async () => {
  const { saved } = setup(vi.fn(async () => { throw new Error("invalid cli"); }));
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  expect((await screen.findByRole("alert")).textContent).toBe("invalid cli");
  expect(saved).not.toHaveBeenCalled();
});

it("keeps Save disabled while saving and does not mark a newer edit as saved", async () => {
  let finish!: (v: { next_start: RoleConfig }) => void;
  const putNextStart = vi.fn(() => new Promise<{ next_start: RoleConfig }>((r) => { finish = r; }));
  setup(putNextStart);
  const save = screen.getByRole<HTMLButtonElement>("button", { name: "Save" });
  fireEvent.click(save);
  expect(save.disabled).toBe(true);
  await pickOption(screen.getByLabelText("Effort"), "Low");
  expect(save.disabled).toBe(true);
  fireEvent.click(save);
  expect(putNextStart).toHaveBeenCalledTimes(1);
  finish({ next_start: { cli: null, model: null, effort: null } });
  await waitFor(() => expect(save.disabled).toBe(false));
  expect(screen.getByRole("status").textContent).toBe("Applies at next start.");
});
