// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { pickOption } from "@/test/radix";
import { HttpError, type ContextSettings as Settings, type ProviderEntry } from "../api";
import { ContextSettings, type ContextClient } from "./ContextSettings";

afterEach(cleanup);

const DEFAULT_TEMPLATE = "Write a handoff document.\n";
const stored = (over: Partial<Settings> = {}): Settings => ({
  mode: "percent", notify_pct: 70, compact_pct: 85, notify_tokens: null, compact_tokens: null,
  native_compaction: { claude: true, codex: false, pi: false, agy: false },
  on_cli_switch: true, on_context_limit: true, on_usage_exhausted: true,
  template: DEFAULT_TEMPLATE, instructions: "", limits: { opus: 500_000 }, ...over,
});
const cli = (name: string, installed = true) => ({ cli: name, installed }) as ProviderEntry;

/** Keeps the settings as the daemon does: a field left out gets its default. */
function fake(start = stored(), over: Partial<Pick<ContextClient, "listProviders">> = {}) {
  let now = start;
  const client = {
    context: {
      getContextSettings: vi.fn(async () => now),
      putContextSettings: vi.fn(async (s: Partial<Settings>) => (now = { ...stored(), ...JSON.parse(JSON.stringify(s)) })),
    },
    listProviders: vi.fn(async () => ({ providers: [cli("claude"), cli("codex"), cli("pi", false)] })),
    ...over,
  };
  return client;
}
const value = (name: string) => (screen.getByLabelText(name) as HTMLInputElement).value;
const type = (name: string, text: string) => fireEvent.change(screen.getByLabelText(name), { target: { value: text } });
const save = () => fireEvent.click(screen.getByRole("button", { name: "Save" }));

it("changes thresholds, compaction, triggers and instructions, and saves them all with one PUT", async () => {
  const client = fake();
  const view = render(<ContextSettings client={client} offline={false} />);
  await screen.findByLabelText("Notify at %");
  expect([value("Notify at %"), value("Compact at %")]).toEqual(["70", "85"]);
  type("Notify at %", "60");
  type("Compact at %", "80");
  fireEvent.click(await screen.findByRole("switch", { name: "Claude Code" }));
  const triggers = within(screen.getByRole("region", { name: "Start a handoff" })).getAllByRole("switch");
  expect(triggers).toHaveLength(3);
  triggers.forEach((t) => fireEvent.click(t));
  type("Template", "Short, please.");
  type("Instructions", "Name the open bugs.");
  save();
  expect((await screen.findByRole("status")).textContent).toBe("Saved.");
  expect(client.context.putContextSettings).toHaveBeenCalledExactlyOnceWith(stored({
    notify_pct: 60, compact_pct: 80, native_compaction: { claude: false, codex: false, pi: false, agy: false },
    on_cli_switch: false, on_context_limit: false, on_usage_exhausted: false,
    template: "Short, please.", instructions: "Name the open bugs.",
  }));
  view.unmount();
  render(<ContextSettings client={client} offline={false} />);
  await screen.findByLabelText("Notify at %");
  expect([value("Notify at %"), value("Compact at %"), value("Template")]).toEqual(["60", "80", "Short, please."]);
});

it("switches to tokens, and sends only the pair that shows", async () => {
  const client = fake();
  render(<ContextSettings client={client} offline={false} />);
  await screen.findByLabelText("Notify at %");
  type("Notify at %", "99");
  await pickOption(screen.getByRole("combobox", { name: "Measure in" }), "Tokens");
  expect(screen.queryByLabelText("Notify at %")).toBeNull();
  expect(value("Notify at tokens")).toBe("");
  type("Notify at tokens", "100000");
  type("Compact at tokens", "150000");
  save();
  await screen.findByRole("status");
  expect(client.context.putContextSettings).toHaveBeenCalledExactlyOnceWith(
    stored({ mode: "tokens", notify_tokens: 100_000, compact_tokens: 150_000 }));
});

it("shows a compaction switch only for the CLIs the machine has", async () => {
  render(<ContextSettings client={fake()} offline={false} />);
  const group = within(await screen.findByRole("region", { name: "Native compaction" }));
  await group.findByRole("switch", { name: "Claude Code" });
  expect(group.getAllByRole("switch").map((s) => s.getAttribute("aria-checked"))).toEqual(["true", "false"]);
});

it("keeps the settings usable when the CLIs cannot be read", async () => {
  render(<ContextSettings client={fake(stored(), { listProviders: vi.fn(async () => { throw new Error("no CLIs"); }) })} offline={false} />);
  expect((await screen.findByRole("alert")).textContent).toBe("no CLIs");
  expect(await screen.findByLabelText("Notify at %")).toBeTruthy();
});

it("shows the server's 400 message and keeps what was typed", async () => {
  const client = fake();
  client.context.putContextSettings.mockRejectedValueOnce(new HttpError("notify_pct must be lower than compact_pct", 400));
  render(<ContextSettings client={client} offline={false} />);
  await screen.findByLabelText("Notify at %");
  type("Compact at %", "50");
  save();
  expect((await screen.findByRole("alert")).textContent).toBe("notify_pct must be lower than compact_pct");
  expect(value("Compact at %")).toBe("50");
  expect(screen.queryByRole("status")).toBeNull();
  type("Compact at %", "90");
  save();
  await screen.findByRole("status");
  expect(screen.queryByRole("alert")).toBeNull();
});

it("resets the template to the server's default and keeps other unsaved changes", async () => {
  const client = fake(stored({ template: "Mine" }));
  render(<ContextSettings client={client} offline={false} />);
  await screen.findByLabelText("Template");
  type("Notify at %", "60");
  type("Template", "Edited");
  fireEvent.click(screen.getByRole("button", { name: "Reset to default" }));
  await waitFor(() => expect(value("Template")).toBe(DEFAULT_TEMPLATE));
  expect(value("Notify at %")).toBe("60");
  const sent = JSON.parse(JSON.stringify(client.context.putContextSettings.mock.calls[0][0]));
  expect(sent).not.toHaveProperty("template");
  expect(sent.notify_pct).toBe(70);
});

it("loads once the machine answers, keeps unsaved text and disables controls while offline", async () => {
  const client = fake();
  const { rerender } = render(<ContextSettings client={client} offline />);
  expect(client.context.getContextSettings).not.toHaveBeenCalled();
  rerender(<ContextSettings client={client} offline={false} />);
  await screen.findByLabelText("Instructions");
  type("Instructions", "typed");
  rerender(<ContextSettings client={client} offline />);
  expect(value("Instructions")).toBe("typed");
  expect(screen.getByRole("button", { name: "Save" }).matches(":disabled")).toBe(true);
  expect(screen.getByRole("button", { name: "Reset to default" }).matches(":disabled")).toBe(true);
  expect(screen.getByLabelText("Instructions").matches(":disabled")).toBe(true);
  expect((screen.getByRole("combobox", { name: "Measure in" }) as HTMLButtonElement).disabled).toBe(true);
  expect(screen.getByRole("switch", { name: "When you switch to another CLI" }).matches(":disabled")).toBe(true);
  rerender(<ContextSettings client={client} offline={false} />);
  expect(value("Instructions")).toBe("typed");
  expect(screen.getByRole("button", { name: "Save" }).matches(":disabled")).toBe(false);
  expect(client.context.getContextSettings).toHaveBeenCalledTimes(1);
});
