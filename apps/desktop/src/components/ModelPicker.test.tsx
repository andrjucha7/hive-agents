// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useState, type ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ProviderEntry } from "../api";
import type { HiveEvent } from "../events";
import { ModelPicker } from "./ModelPicker";
import { Composer, type ChatOptions } from "./NewChat";
import type { ModeClient } from "./PermissionMode";
import { pickOption } from "@/test/radix";
import { Providers } from "@/ui/Providers";

beforeEach(() => {
  Element.prototype.scrollIntoView = vi.fn();
});
afterEach(cleanup);

const entry = (cli: string, over: Partial<ProviderEntry> = {}): ProviderEntry => ({
  cli, installed: true, path: `/bin/${cli}`, version: "1", login: { state: "logged_in" },
  models: [{ id: `${cli}-big`, label: `${cli} Big` }, { id: `${cli}-small`, label: `${cli} Small` }],
  models_source: "cli", efforts: ["low", "medium", "high"], checked_at: 1, ...over,
});
const all = [
  entry("claude", { efforts: ["low", "medium", "high", "xhigh", "max"] }),
  entry("codex", { login: { state: "logged_out" } }),
  entry("pi", { efforts: ["off", "minimal", "low", "medium", "high"] }),
  entry("agy", { installed: false, models: [] }),
];

let options: ChatOptions;
let handlers: { event: (e: HiveEvent) => void; resync: () => void };
let providers: ProviderEntry[];
let send: ReturnType<typeof vi.fn>;

function Harness({ start }: { start: ChatOptions }) {
  const [value, setValue] = useState(start);
  options = value;
  const client = {
    getCliPermissions: async () => ({ clis: {} }),
    listProviders: async () => ({ providers, usage_reader: entry("quota-axi", { models: [], efforts: [] }) }),
  } as unknown as ModeClient & { listProviders: () => Promise<{ providers: ProviderEntry[]; usage_reader?: ProviderEntry }> };
  return (
    <Composer draft="hi" setDraft={() => {}} options={value} change={(p) => setValue((v) => ({ ...v, ...p }))}
      disabled={false} send={send as (o: ChatOptions) => void} palette={() => {}} client={client}
      subscribe={(h) => { handlers = h; return () => {}; }} />
  );
}
const open = async (start: Partial<ChatOptions> = {}, list = all) => {
  providers = list;
  send = vi.fn();
  await act(async () => { render(<Providers><Harness start={{ cli: "claude", model: "", effort: "medium", ...start }} /></Providers>); });
};
const trigger = (label: string) => screen.getByRole("combobox", { name: label });
/** Opens the menu, reads its options and closes it again. */
const names = async (label: string) => {
  fireEvent.keyDown(trigger(label), { key: "ArrowDown" });
  const list = (await screen.findAllByRole("option")).map((o) => o.textContent);
  fireEvent.keyDown(screen.getByRole("listbox"), { key: "Escape" });
  await waitFor(() => expect(screen.queryByRole("listbox")).toBeNull());
  return list;
};
const pick = (label: string, name: string) => pickOption(trigger(label), name);
const show = (ui: ReactNode) => render(<Providers>{ui}</Providers>);
const openClis = () => fireEvent.keyDown(screen.getByRole("combobox", { name: "Provider" }), { key: "ArrowDown" });

describe("ModelPicker", () => {
  it("lists the models and efforts of the selected CLI", async () => {
    await open();
    expect(await names("Provider")).not.toContain("quota-axi");
    expect(await names("Model")).toEqual(["Default", "claude Big", "claude Small", "Other…"]);
    expect(await names("Effort")).toEqual(["Low", "Medium", "High", "Xhigh", "Max"]);
    await pick("Model", "claude Small");
    await pick("Effort", "Max");
    expect(options).toMatchObject({ model: "claude-small", effort: "max" });
    expect(trigger("Model").textContent).toBe("claude Small");
    await pick("Model", "Default");
    expect(options.model).toBe("");
  });

  it("keeps model and effort in step where the model id names the effort", async () => {
    const levels = ["low", "medium", "high", "max"];
    const models = [["x-low", "X (Low)"], ["x-high", "X (High)"], ["y-high", "Y High"], ["orch-neon", "Orch (Neon)"]]
      .map(([id, label]) => ({ id, label }));
    await open({ cli: "agy" }, [entry("agy", { models, efforts: levels })]);
    await pick("Model", "X (Low)");
    expect(options).toMatchObject({ model: "x-low", effort: "low" });
    await pick("Effort", "High");
    expect(options).toMatchObject({ model: "x-high", effort: "high" });
    // The list has no such id, or the id names no effort: only the picked one changes.
    await pick("Effort", "Max");
    expect(options).toMatchObject({ model: "x-high", effort: "max" });
    await pick("Model", "Y High");
    expect(options).toMatchObject({ model: "y-high", effort: "max" });
    await pick("Effort", "Low");
    expect(options).toMatchObject({ model: "y-high", effort: "low" });
    await pick("Model", "Orch (Neon)");
    expect(options).toMatchObject({ model: "orch-neon", effort: "low" });
  });

  it("shows no effort, and sends none, for a model without an effort setting", async () => {
    const models = [{ id: "x-low", label: "X (Low)", takes_effort: true }, { id: "orch", label: "Orchestrator (Neon)", takes_effort: false }];
    await open({ cli: "agy", model: "orch", effort: "high" }, [entry("agy", { models })]);
    const effort = () => screen.queryByRole("combobox", { name: "Effort" });
    const sent = () => {
      fireEvent.click(screen.getByTitle("Send message"));
      return send.mock.lastCall![0];
    };
    expect(effort()).toBeNull();
    expect(sent()).toMatchObject({ model: "orch" });
    expect(sent().effort).toBeUndefined();
    await pick("Model", "X (Low)");
    expect(effort()?.textContent).toBe("Low");
    expect(sent()).toMatchObject({ model: "x-low", effort: "low" });
    await pick("Model", "Default");
    expect(effort()).toBeTruthy();
    cleanup();
    // A model that the list does not have can take an effort.
    await open({ cli: "agy", model: "mine", effort: "high" }, [entry("agy", { models })]);
    expect(effort()?.textContent).toBe("High");
    expect(sent()).toMatchObject({ model: "mine", effort: "high" });
  });

  it("changes only what was picked for the other CLIs", async () => {
    for (const cli of ["claude", "codex", "pi"]) {
      const models = [{ id: `${cli}-high`, label: `${cli} High` }, { id: `${cli}-low`, label: `${cli} Low` }];
      await open({ cli }, [entry(cli, { models })]);
      await pick("Model", `${cli} High`);
      expect(options).toMatchObject({ model: `${cli}-high`, effort: "medium" });
      await pick("Effort", "Low");
      expect(options).toMatchObject({ model: `${cli}-high`, effort: "low" });
      cleanup();
    }
  });

  it("takes any model with Other…", async () => {
    await open({ model: "claude-big" });
    await pick("Model", "Other…");
    expect(options.model).toBe("claude-big");
    const box = screen.getByLabelText("Model name");
    expect(box.closest(".rt-TextFieldRoot")?.className).toContain("w-28");
    fireEvent.change(box, { target: { value: "my-model" } });
    fireEvent.keyDown(box, { key: "Enter" });
    expect(options.model).toBe("my-model");
    expect(send).not.toHaveBeenCalled();
    expect(trigger("Model").textContent).toBe("my-model");
  });

  it("resets the model, and an effort the new CLI lacks, when the CLI changes", async () => {
    await open({ model: "claude-big", effort: "max" });
    openClis();
    fireEvent.keyDown(await screen.findByRole("option", { name: /Pi/ }), { key: "Enter" });
    expect(options).toMatchObject({ cli: "pi", model: "", effort: "medium" });
    expect(await names("Model")).toEqual(["Default", "pi Big", "pi Small", "Other…"]);
    expect(await names("Effort")).toEqual(["Off", "Minimal", "Low", "Medium", "High"]);
  });

  it("keeps an effort both CLIs have", async () => {
    await open({ effort: "high" });
    openClis();
    fireEvent.keyDown(await screen.findByRole("option", { name: /Pi/ }), { key: "Enter" });
    expect(options).toMatchObject({ cli: "pi", effort: "high" });
  });

  it("works without a provider list and follows the daemon's updates", async () => {
    await open({ model: "saved" }, []);
    expect(await names("Model")).toEqual(["Default", "saved", "Other…"]);
    expect(await names("Effort")).toEqual(["Low", "Medium", "High"]);
    act(() => handlers.event({ type: "providers_changed", providers: all }));
    expect(await names("Model")).toEqual(["Default", "saved", "claude Big", "claude Small", "Other…"]);
    providers = [entry("claude", { models: [{ id: "new", label: "New" }] })];
    act(() => handlers.resync());
    await waitFor(async () => expect(await names("Model")).toContain("New"));
  });

  it("keeps a saved claude alias and shows a readable name for it", async () => {
    for (const [alias, label] of [
      ["fable", "Fable (latest)"],
      ["opus", "Opus (latest)"],
      ["sonnet", "Sonnet (latest)"],
      ["haiku", "Haiku (latest)"],
    ]) {
      await open({ model: alias });
      expect(trigger("Model").textContent).toBe(label);
      expect(await names("Model")).toEqual(["Default", label, "claude Big", "claude Small", "Other…"]);
      expect(options.model).toBe(alias);
      cleanup();
    }
    await open({ cli: "codex", model: "opus" });
    expect(trigger("Model").textContent).toBe("opus");
  });

  it("renders Object.prototype names literally instead of looking them up in the alias map", async () => {
    for (const model of ["__proto__", "toString", "constructor"]) {
      await open({ model });
      expect(trigger("Model").textContent).toBe(model);
      expect(await names("Model")).toEqual(["Default", model, "claude Big", "claude Small", "Other…"]);
      cleanup();
    }
  });

  it("lets a long model name shrink, so the composer row does not wrap for it", async () => {
    await open({ model: "claude-big" });
    const { flexGrow, flexShrink, flexBasis, minWidth, maxWidth } = trigger("Model").style;
    expect({ flexGrow, flexShrink, flexBasis, minWidth, maxWidth })
      .toEqual({ flexGrow: "1", flexShrink: "1", flexBasis: "80px", minWidth: "0px", maxWidth: "max-content" });
  });

  it("shows no Effort select without an effort", async () => {
    const change = vi.fn();
    show(<ModelPicker entry={all[0]} model="" onChange={change} />);
    expect(screen.queryByLabelText("Effort")).toBeNull();
    await pick("Model", "claude Big");
    expect(change).toHaveBeenCalledWith({ model: "claude-big" });
  });

  it("commits Other… once on Enter or blur, not on every keystroke, and cancels on Escape", async () => {
    const change = vi.fn();
    show(<ModelPicker entry={all[0]} model="claude-big" onChange={change} />);
    await pick("Model", "Other…");
    const box = screen.getByLabelText("Model name");
    fireEvent.change(box, { target: { value: "m" } });
    fireEvent.change(box, { target: { value: "my-model" } });
    expect(change).not.toHaveBeenCalled();
    fireEvent.keyDown(box, { key: "Enter" });
    expect(change).toHaveBeenCalledTimes(1);
    expect(change).toHaveBeenCalledWith({ model: "my-model" });

    change.mockClear();
    await pick("Model", "Other…");
    const box2 = screen.getByLabelText("Model name");
    fireEvent.change(box2, { target: { value: "blur-model" } });
    expect(change).not.toHaveBeenCalled();
    fireEvent.blur(box2);
    expect(change).toHaveBeenCalledTimes(1);
    expect(change).toHaveBeenCalledWith({ model: "blur-model" });

    change.mockClear();
    await pick("Model", "Other…");
    const box3 = screen.getByLabelText("Model name");
    fireEvent.change(box3, { target: { value: "ignored" } });
    fireEvent.keyDown(box3, { key: "Escape" });
    expect(change).not.toHaveBeenCalled();
  });
});

describe("ProviderPicker", () => {
  it("disables a CLI that is not installed and warns about one that is logged out", async () => {
    await open();
    openClis();
    const agy = await screen.findByRole("option", { name: /Antigravity/ });
    expect(agy.getAttribute("aria-disabled")).toBe("true");
    expect(agy.textContent).toContain("Not installed");
    const codex = screen.getByRole("option", { name: /Codex/ });
    expect(codex.getAttribute("aria-disabled")).toBeNull();
    expect(within(codex).getByRole("img", { name: "Logged out" }).title).toBe("Logged out. Log in on the machine to use it.");
    expect(within(screen.getByRole("option", { name: /Claude Code/ })).queryByRole("img", { name: "Logged out" })).toBeNull();
  });
});
