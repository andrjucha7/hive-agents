// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { pickOption } from "@/test/radix";
import type { DashboardPayload, ProviderEntry, RoleConfig } from "../api";
import { GlobalRoles, ProjectRoles } from "./RolesSettings";

afterEach(cleanup);

const gates = { allow_write: true, allow_send: false, allow_spend: false };
type Policy = DashboardPayload["roles"][number];
const globals: Policy[] = [
  { role: "queen", cli: "claude", model: null, effort: "high", gates },
  { role: "worker", cli: "claude", model: "opus", effort: null, gates },
  { role: "guard", cli: "pi", model: "own/model", effort: "high", gates },
  { role: "crosscheck", cli: "agy", model: null, effort: null, gates },
];
const entry = (cli: string, models: [string, string][], efforts: string[]) =>
  ({ cli, installed: true, models: models.map(([id, label]) => ({ id, label })), efforts }) as ProviderEntry;
const providers = [
  entry("claude", [["opus", "Opus"], ["sonnet", "Sonnet"]], ["low", "high", "max"]),
  entry("codex", [["gpt", "GPT"]], ["minimal", "high"]),
];
const listProviders = vi.fn(async () => ({ providers }));

/** Resolves a project's values over the global ones, as the daemon does (M6-R109, M6-R122). */
function daemon() {
  const saved: Record<string, RoleConfig> = {};
  const view = (project: string, role: string) => {
    const own = saved[`${project}/${role}`] ?? { cli: null, model: null, effort: null };
    const g = globals.find((r) => r.role === role)!;
    const cli = own.cli ?? g.cli;
    const field = (value: string | null, set: boolean) => ({ value, source: set ? "project" as const : "global" as const });
    return { role, overrides: own, effective: {
      cli: field(cli, !!own.cli),
      model: field(own.model ?? (cli === g.cli ? g.model : null), !!own.model || cli !== g.cli),
      effort: field(own.effort ?? g.effort, !!own.effort),
    } };
  };
  return {
    listProviders,
    hive: {
      getRound: vi.fn(),
      getProjectRoles: vi.fn(async (p: string) => ({ roles: ["queen", "worker", "guard"].map((r) => view(p, r)) })),
      putProjectRole: vi.fn(async (p: string, r: string, c: RoleConfig) => {
        saved[`${p}/${r}`] = c;
        return { role: view(p, r) };
      }),
    },
  };
}
const role = (name: string) => within(screen.getByRole("region", { name }));
const field = (r: string, name: string) => role(r).getByRole("combobox", { name });
const source = (r: string, name: string) => role(r).getByLabelText(`${name} source`).textContent;

it("shows what a project inherits, and marks a model of its own as project", async () => {
  const client = daemon();
  render(<ProjectRoles client={client} projects={["alpha", "beta"]} roles={globals} offline={false} />);
  await screen.findByRole("region", { name: "worker" });
  expect(client.hive.getProjectRoles).toHaveBeenCalledWith("alpha");
  expect(screen.queryByRole("region", { name: "crosscheck" })).toBeNull();
  expect(field("worker", "Model").textContent).toBe("Inherit (Opus)");
  expect(source("worker", "Model")).toBe("global");
  await pickOption(field("worker", "Model"), "Sonnet");
  await waitFor(() => expect(source("worker", "Model")).toBe("project"));
  expect(client.hive.putProjectRole).toHaveBeenCalledExactlyOnceWith("alpha", "worker", { cli: null, model: "sonnet", effort: null });
  expect(field("worker", "Model").textContent).toBe("Sonnet");
  expect(source("worker", "Provider")).toBe("global");
  await pickOption(field("worker", "Model"), "Inherit (Opus)");
  await waitFor(() => expect(source("worker", "Model")).toBe("global"));
});

it("drops the model when a project takes another CLI, and offers that CLI's models", async () => {
  const client = daemon();
  render(<ProjectRoles client={client} projects={["alpha"]} roles={globals} offline={false} />);
  await screen.findByRole("region", { name: "worker" });
  await pickOption(field("worker", "Model"), "Sonnet");
  await waitFor(() => expect(source("worker", "Model")).toBe("project"));
  await pickOption(field("worker", "Provider"), /Codex/);
  await waitFor(() => expect(source("worker", "Provider")).toBe("project"));
  expect(client.hive.putProjectRole).toHaveBeenLastCalledWith("alpha", "worker", { cli: "codex", model: null, effort: null });
  expect(field("worker", "Model").textContent).toBe("Default");
  await pickOption(field("worker", "Model"), "GPT");
  expect(client.hive.putProjectRole).toHaveBeenLastCalledWith("alpha", "worker", { cli: "codex", model: "gpt", effort: null });
});

it("says when a project's model does not run with the CLI in effect, and clears it on unrelated edits", async () => {
  const client = daemon();
  client.hive.getProjectRoles.mockResolvedValue({ roles: [{ role: "worker", overrides: { cli: null, model: "gpt", effort: null }, effective: {
    cli: { value: "claude", source: "global" }, model: { value: null, source: "project" }, effort: { value: null, source: "global" } } }] });
  render(<ProjectRoles client={client} projects={["alpha"]} roles={globals} offline={false} />);
  expect(await screen.findByText("gpt was set for another CLI. Claude Code runs its default model.")).toBeTruthy();
  await pickOption(field("worker", "Effort"), "High");
  await waitFor(() => expect(client.hive.putProjectRole).toHaveBeenCalledExactlyOnceWith("alpha", "worker", { cli: null, model: null, effort: "high" }));
});

it("reads the roles of the project that is picked, and shows a failed save", async () => {
  const client = daemon();
  render(<ProjectRoles client={client} projects={["alpha", "beta"]} roles={globals} offline={false} />);
  await screen.findByRole("region", { name: "worker" });
  await pickOption(screen.getByRole("combobox", { name: "Project" }), "beta");
  await waitFor(() => expect(client.hive.getProjectRoles).toHaveBeenLastCalledWith("beta"));
  await screen.findByRole("region", { name: "guard" });
  client.hive.putProjectRole.mockRejectedValueOnce(new Error("disk full"));
  await pickOption(field("guard", "Effort"), "High");
  expect((await screen.findByRole("alert")).textContent).toBe("disk full");
  expect(source("guard", "Effort")).toBe("global");
});

it("locks the project roles, project picker and custom model input while the machine is offline", async () => {
  const client = daemon();
  const view = render(<ProjectRoles client={client} projects={["alpha", "beta"]} roles={globals} offline={false} />);
  await screen.findByRole("region", { name: "worker" });
  await pickOption(field("worker", "Model"), "Other…");
  const name = screen.getByLabelText("Model name") as HTMLInputElement;
  fireEvent.change(name, { target: { value: "custom-model" } });
  view.rerender(<ProjectRoles client={client} projects={["alpha", "beta"]} roles={globals} offline />);
  expect((screen.getByRole("combobox", { name: "Project" }) as HTMLButtonElement).disabled).toBe(true);
  expect((field("worker", "Effort") as HTMLButtonElement).disabled).toBe(true);
  expect(name.disabled).toBe(true);
  fireEvent.blur(name);
  expect(client.hive.putProjectRole).not.toHaveBeenCalled();
});

it("drops stale roles when the selected project disappears and ignores a late save from another project", async () => {
  const client = daemon();
  let finishAlphaPut!: (v: { role: Awaited<ReturnType<typeof client.hive.putProjectRole>>["role"] }) => void;
  client.hive.putProjectRole.mockReturnValueOnce(new Promise((r) => { finishAlphaPut = r; }));
  const view = render(<ProjectRoles client={client} projects={["alpha", "beta"]} roles={globals} offline={false} />);
  await screen.findByRole("region", { name: "worker" });
  await pickOption(field("worker", "Model"), "Sonnet");
  let finishBetaLoad!: (v: Awaited<ReturnType<typeof client.hive.getProjectRoles>>) => void;
  client.hive.getProjectRoles.mockReturnValueOnce(new Promise((r) => { finishBetaLoad = r; }));
  view.rerender(<ProjectRoles client={client} projects={["beta"]} roles={globals} offline={false} />);
  expect(screen.queryByRole("region", { name: "worker" })).toBeNull();
  const betaRoles = await daemon().hive.getProjectRoles("beta");
  finishBetaLoad(betaRoles);
  await screen.findByRole("region", { name: "worker" });
  expect(field("worker", "Model").textContent).toBe("Inherit (Opus)");
  finishAlphaPut({ role: { role: "worker", overrides: { cli: null, model: "sonnet", effort: null }, effective: {
    cli: { value: "claude", source: "global" }, model: { value: "sonnet", source: "project" }, effort: { value: null, source: "global" } } } });
  await waitFor(() => expect(field("worker", "Model").textContent).toBe("Inherit (Opus)"));
  expect(source("worker", "Model")).toBe("global");
});

it("says so when there is no project", () => {
  render(<ProjectRoles client={daemon()} projects={[]} roles={globals} offline={false} />);
  expect(screen.getByText("No projects on this machine yet.")).toBeTruthy();
});

it("edits the global roles with the models of the CLI, or any other model by name", async () => {
  const save = vi.fn();
  render(<GlobalRoles client={{ listProviders }} roles={globals} locked={false} save={save} />);
  expect(field("guard", "Model").textContent).toBe("own/model");
  await pickOption(field("worker", "Provider"), /Codex/);
  expect(field("worker", "Model").textContent).toBe("Default");
  await pickOption(field("worker", "Model"), "Other…");
  const name = screen.getByLabelText("Model name");
  fireEvent.change(name, { target: { value: " gpt-next " } });
  fireEvent.keyDown(name, { key: "Enter" });
  expect(field("worker", "Model").textContent).toBe("gpt-next");
  await pickOption(field("worker", "Effort"), "Minimal");
  fireEvent.click(role("worker").getByRole("button", { name: "Save worker" }));
  expect(save).toHaveBeenCalledExactlyOnceWith({ role: "worker", cli: "codex", model: "gpt-next", effort: "minimal", gates });
});

it("leaves the model as it was on Escape, without closing Settings", async () => {
  const closed = vi.fn();
  render(<div onKeyDown={closed}><GlobalRoles client={{ listProviders }} roles={globals} locked={false} save={vi.fn()} /></div>);
  await pickOption(field("worker", "Model"), "Other…");
  closed.mockClear();
  fireEvent.keyDown(screen.getByLabelText("Model name"), { key: "Escape" });
  expect(field("worker", "Model").textContent).toBe("Opus");
  expect(closed).not.toHaveBeenCalled();
});

it("keeps Antigravity for cross-checks", async () => {
  render(<GlobalRoles client={{ listProviders }} roles={globals} locked={false} save={vi.fn()} />);
  await pickOption(field("worker", "Provider"), /Antigravity/);
  expect(role("worker").getByText("Antigravity is reserved for read-only cross-checks.")).toBeTruthy();
  expect(role("worker").getByRole("button", { name: "Save worker" }).matches(":disabled")).toBe(true);
  expect(role("crosscheck").getByRole("button", { name: "Save crosscheck" }).matches(":disabled")).toBe(false);
});

it("disables Save when locked and reloads providers when the machine comes back online", async () => {
  const load = vi.fn().mockRejectedValueOnce(new Error("offline")).mockResolvedValue({ providers });
  const view = render(<GlobalRoles client={{ listProviders: load }} roles={globals} locked offline save={vi.fn()} />);
  expect(role("worker").getByRole("button", { name: "Save worker" }).matches(":disabled")).toBe(true);
  view.rerender(<GlobalRoles client={{ listProviders: load }} roles={globals} locked={false} offline={false} save={vi.fn()} />);
  await waitFor(() => expect(load).toHaveBeenCalledTimes(2));
  await pickOption(field("worker", "Model"), "Sonnet");
  expect(field("worker", "Model").textContent).toBe("Sonnet");
});

it("shows and saves no effort for a model without one, and shows it again for another model", async () => {
  const agy = { cli: "agy", installed: true, efforts: ["low", "high"], models: [
    { id: "x", label: "X", takes_effort: true }, { id: "orch", label: "Orchestrator (Neon)", takes_effort: false }] } as unknown as ProviderEntry;
  const save = vi.fn();
  render(<GlobalRoles client={{ listProviders: async () => ({ providers: [agy] }) }} locked={false} save={save}
    roles={[{ role: "crosscheck", cli: "agy", model: "orch", effort: "high", gates }]} />);
  await waitFor(() => expect(role("crosscheck").queryByRole("combobox", { name: "Effort" })).toBeNull());
  expect(role("crosscheck").queryByText("Effort")).toBeNull();
  fireEvent.click(role("crosscheck").getByRole("button", { name: /Save/ }));
  expect(save).toHaveBeenLastCalledWith(expect.objectContaining({ model: "orch", effort: null }));
  await pickOption(field("crosscheck", "Model"), "X");
  expect(field("crosscheck", "Effort").textContent).toBe("High");
  fireEvent.click(role("crosscheck").getByRole("button", { name: /Save/ }));
  expect(save).toHaveBeenLastCalledWith(expect.objectContaining({ model: "x", effort: "high" }));
});

it("clears stored project effort when picking a model without an effort setting", async () => {
  const client = daemon();
  const claude = {
    cli: "claude", installed: true, efforts: ["low", "high"],
    models: [{ id: "opus", label: "Opus", takes_effort: true }, { id: "plain", label: "Plain", takes_effort: false }],
  } as unknown as ProviderEntry;
  client.listProviders = vi.fn(async () => ({ providers: [claude] }));
  render(<ProjectRoles client={client} projects={["alpha"]} roles={globals} offline={false} />);
  await screen.findByRole("region", { name: "worker" });
  await pickOption(field("worker", "Effort"), "Low");
  await waitFor(() => expect(client.hive.putProjectRole).toHaveBeenLastCalledWith("alpha", "worker", { cli: null, model: null, effort: "low" }));
  await pickOption(field("worker", "Model"), "Plain");
  await waitFor(() => expect(role("worker").queryByRole("combobox", { name: "Effort" })).toBeNull());
  expect(client.hive.putProjectRole).toHaveBeenLastCalledWith("alpha", "worker", { cli: null, model: "plain", effort: null });
});
