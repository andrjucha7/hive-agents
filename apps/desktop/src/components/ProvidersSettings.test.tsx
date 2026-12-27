// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { HttpError, type ProviderEntry, type ProviderJob, type UsageEntry, type UsagePolicy } from "../api";
import { pickOption } from "@/test/radix";
import { ProvidersSettings, type ProvidersClient } from "./ProvidersSettings";

// jsdom lacks what the Radix Select uses to open.
beforeAll(() => {
  Element.prototype.scrollIntoView = vi.fn();
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const CHECKED = 1766300000;
const entry = (cli: string, over: Partial<ProviderEntry> = {}): ProviderEntry => ({
  cli, installed: true, path: `/bin/${cli}`, version: `${cli} 1.0`, login: { state: "logged_in" },
  models: [{ id: "a", label: "A" }, { id: "b", label: "B" }], models_source: "cli", efforts: [], checked_at: CHECKED, ...over,
});
const usage = (cli: string, over: Partial<UsageEntry> = {}): UsageEntry => ({
  cli, status: "unavailable", reason: "not reported", windows: [], refreshed_at: CHECKED, stale: false, ...over,
});
const four = () => [
  entry("claude", { login: { state: "logged_in", account_label: "me@example.com" } }),
  entry("pi", { login: { state: "unknown" } }),
  entry("codex", { login: { state: "logged_out" } }),
  entry("agy", { installed: false, version: null, path: null, login: { state: "unknown" } }),
];

async function show(over: Partial<ProvidersClient> = {}, usages: UsageEntry[] = [], disabled = false) {
  const client: ProvidersClient = {
    listProviders: vi.fn(async () => ({ providers: four() })),
    refreshProviders: vi.fn(async () => ({ providers: four() })),
    planProviderJob: vi.fn(async (_cli, action) => ({
      plan: { action, argv: ["claude", "update"], display: "claude update" }, confirm: "tok", expires_at: 0,
    })),
    startProviderJob: vi.fn(async () => ({ job_id: "j1" })),
    getProviderJob: vi.fn(async (): Promise<ProviderJob> => { throw new Error("no job"); }),
    getUsage: vi.fn(async () => ({ usage: usages })),
    refreshUsage: vi.fn(async () => ({ usage: usages })),
    getUsagePolicy: vi.fn(async (cli): Promise<UsagePolicy> => ({ cli, action: "notify", threshold_pct: 10, fallback_cli: null, updated_at: null })),
    putUsagePolicy: vi.fn(async (cli, p) => ({ cli, ...p, updated_at: 1 })),
    ...over,
  };
  const handlers: Parameters<Parameters<typeof ProvidersSettings>[0]["subscribe"]>[0][] = [];
  const subscribe = (h: (typeof handlers)[number]) => {
    handlers.push(h);
    return () => void handlers.splice(handlers.indexOf(h), 1);
  };
  const view = <ProvidersSettings client={client} subscribe={subscribe} />;
  render(disabled ? <fieldset disabled>{view}</fieldset> : view);
  await screen.findByRole("region", { name: "claude" });
  return {
    client,
    emit: (e: { type: string; [k: string]: unknown }) => act(() => handlers.forEach((h) => h.event(e))),
    resync: () => act(async () => handlers.forEach((h) => h.resync())),
  };
}
const row = (cli: string) => within(screen.getByRole("region", { name: cli }));
const click = (cli: string, name: string) => fireEvent.click(row(cli).getByRole("button", { name }));

describe("provider rows", () => {
  it("shows install state, version, login, model count and check time per CLI", async () => {
    await show();
    expect(screen.getAllByRole("region")).toHaveLength(4);
    expect(row("claude").getByText("claude 1.0")).toBeTruthy();
    expect(row("claude").getByText("Logged in as me@example.com")).toBeTruthy();
    expect(row("claude").getByText("2 models")).toBeTruthy();
    expect(row("claude").getByText(`Checked ${new Date(CHECKED * 1000).toLocaleString()}`)).toBeTruthy();
    expect(row("pi").getByText("Login unknown")).toBeTruthy();
    expect(row("agy").getByText("Not installed")).toBeTruthy();
    expect(row("agy").getByRole("button", { name: "Install" })).toBeTruthy();
    expect(row("agy").queryByText("Login unknown")).toBeNull();
  });

  it("refreshes the providers and the usage; a too early usage refresh is no error", async () => {
    const { client } = await show({
      refreshProviders: vi.fn(async () => ({ providers: [entry("claude", { version: "claude 9" })] })),
      refreshUsage: vi.fn(async () => { throw new HttpError("usage was refreshed less than 30 s ago", 429); }),
    });
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await screen.findByText("claude 9");
    expect(client.refreshUsage).toHaveBeenCalled();
    await screen.findByRole("button", { name: "Refresh" });
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("follows providers_changed", async () => {
    const { emit } = await show();
    emit({ type: "providers_changed", providers: [entry("claude", { version: "claude 2.0" })] });
    expect(row("claude").getByText("claude 2.0")).toBeTruthy();
  });

  it("shows the login command with Copy when logged out, and no credential input", async () => {
    const writeText = vi.fn(async () => {});
    vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
    await show({ listProviders: async () => ({ providers: four().map((p) => ({ ...p, installed: true, login: { state: "logged_out" as const } })) }) });
    for (const [cli, cmd] of [["claude", "claude auth login"], ["codex", "codex login"], ["pi", "pi"], ["agy", "agy login"]]) {
      expect(row(cli).getByText(cmd, { selector: "code" })).toBeTruthy();
      click(cli, "Copy");
      expect(writeText).toHaveBeenLastCalledWith(cmd);
      await row(cli).findByText("Copied");
    }
    expect(screen.queryAllByRole("textbox")).toHaveLength(0);
    expect(document.querySelector('input[type="password"]')).toBeNull();
  });
});

describe("install and update", () => {
  it("shows the exact command first; Cancel sends nothing", async () => {
    const { client } = await show();
    click("claude", "Update");
    const dialog = await row("claude").findByRole("alertdialog");
    expect(within(dialog).getByText("claude update", { selector: "code" })).toBeTruthy();
    expect(client.planProviderJob).toHaveBeenCalledWith("claude", "update");
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(row("claude").queryByRole("alertdialog")).toBeNull();
    expect(client.startProviderJob).not.toHaveBeenCalled();
  });

  it("posts the token, shows the live log, then the new version", async () => {
    let started: (v: { job_id: string }) => void = () => {};
    const { client, emit } = await show({ startProviderJob: vi.fn(() => new Promise<{ job_id: string }>((r) => (started = r))) });
    click("claude", "Update");
    fireEvent.click(await row("claude").findByRole("button", { name: "Confirm" }));
    expect(client.startProviderJob).toHaveBeenCalledWith("claude", "update", "tok");
    // The first lines can arrive before the answer to the POST.
    emit({ type: "provider_job", job_id: "j1", cli: "claude", line: "Checking" });
    await act(async () => started({ job_id: "j1" }));
    emit({ type: "provider_job", job_id: "j1", cli: "claude", line: "Downloading" });
    emit({ type: "provider_job", job_id: "j2", cli: "codex", line: "other job" });
    expect(row("claude").getByRole("log").textContent).toBe("Checking\nDownloading\n");
    expect((row("claude").getByRole("button", { name: "Update" }) as HTMLButtonElement).disabled).toBe(true);
    emit({ type: "provider_job_finished", job_id: "j1", cli: "claude", exit_code: 0, timed_out: false, version_before: "claude 1.0", version_after: "claude 1.1" });
    expect(row("claude").getByText("Finished: claude 1.0 → claude 1.1")).toBeTruthy();
    expect(row("claude").queryByRole("log")).toBeNull();
    expect(row("claude").getByText("claude 1.1")).toBeTruthy();
    expect((row("claude").getByRole("button", { name: "Update" }) as HTMLButtonElement).disabled).toBe(false);
  });

  it("installs a missing CLI with the install action, then shows its version", async () => {
    const { client, emit } = await show({ startProviderJob: vi.fn(async () => ({ job_id: "j9" })) });
    click("agy", "Install");
    fireEvent.click(await row("agy").findByRole("button", { name: "Confirm" }));
    expect(client.planProviderJob).toHaveBeenCalledWith("agy", "install");
    expect(client.startProviderJob).toHaveBeenCalledWith("agy", "install", "tok");
    await row("agy").findByRole("log");
    emit({ type: "provider_job_finished", job_id: "j9", cli: "agy", exit_code: 0, timed_out: false, version_before: null, version_after: "1.5" });
    expect(row("agy").getByText("Finished: not installed → 1.5")).toBeTruthy();
    expect(row("agy").getByText("1.5")).toBeTruthy();
    expect(row("agy").getByRole("button", { name: "Update" })).toBeTruthy();
  });

  it("says when a job failed or timed out", async () => {
    const { emit } = await show();
    click("claude", "Update");
    fireEvent.click(await row("claude").findByRole("button", { name: "Confirm" }));
    await row("claude").findByRole("log");
    const end = { type: "provider_job_finished", job_id: "j1", cli: "claude", version_before: "claude 1.0", version_after: "claude 1.0" };
    emit({ ...end, exit_code: 3, timed_out: false });
    expect(row("claude").getByText("Failed with exit code 3")).toBeTruthy();
    emit({ ...end, exit_code: null, timed_out: true });
    expect(row("claude").getByText("Failed: timed out")).toBeTruthy();
  });

  it("reads the job again after missed events", async () => {
    const { resync } = await show({
      getProviderJob: vi.fn(async () => ({ job_id: "j1", cli: "claude", action: "update", running: false, exit_code: 0,
        timed_out: false, version_before: "claude 1.0", version_after: "claude 1.1", output: "all\nlines\n" })),
    });
    click("claude", "Update");
    fireEvent.click(await row("claude").findByRole("button", { name: "Confirm" }));
    await row("claude").findByRole("log");
    await resync();
    expect(row("claude").queryByRole("log")).toBeNull();
    expect(row("claude").getByText("Finished: claude 1.0 → claude 1.1")).toBeTruthy();
  });

  const job = (over: Partial<ProviderJob> = {}): ProviderJob => ({ job_id: "j1", cli: "claude", action: "update", running: true,
    exit_code: null, timed_out: false, version_before: "claude 1.0", version_after: null, output: "", ...over });

  it("ends a job that the daemon forgot in a restart, so Update works again", async () => {
    const { resync } = await show({ getProviderJob: vi.fn(async () => { throw new HttpError("unknown job", 404); }) });
    click("claude", "Update");
    fireEvent.click(await row("claude").findByRole("button", { name: "Confirm" }));
    await row("claude").findByText("Running…");
    await resync();
    expect(row("claude").getByText("Result unknown: Hive restarted during this job.")).toBeTruthy();
    expect((row("claude").getByRole("button", { name: "Update" }) as HTMLButtonElement).disabled).toBe(false);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("does not ask for a finished job again after a reconnect", async () => {
    const { client, emit, resync } = await show();
    click("claude", "Update");
    fireEvent.click(await row("claude").findByRole("button", { name: "Confirm" }));
    await row("claude").findByRole("log");
    await act(async () => emit({ type: "provider_job_finished", ...job(), exit_code: 0, version_after: "claude 1.1" }));
    vi.mocked(client.getProviderJob).mockClear();
    await resync();
    expect(client.getProviderJob).not.toHaveBeenCalled();
  });

  it("picks up a running job after the page was opened again", async () => {
    const { client, emit } = await show({ getProviderJob: vi.fn(async () => job({ output: "one\ntwo\n" })) });
    await act(async () => emit({ type: "provider_job", job_id: "j1", cli: "claude", line: "two" }));
    expect(client.getProviderJob).toHaveBeenCalledWith("j1");
    expect(row("claude").getByRole("log").textContent).toBe("one\ntwo\n");
    expect(row("claude").getByText("Running…")).toBeTruthy();
    emit({ type: "provider_job", job_id: "j1", cli: "claude", line: "three" });
    expect(row("claude").getByRole("log").textContent).toBe("one\ntwo\nthree\n");
    expect(client.getProviderJob).toHaveBeenCalledTimes(1);
  });

  it("keeps the whole log of a failed job, also when lines were missed", async () => {
    const { emit } = await show({ getProviderJob: vi.fn(async () => job({ running: false, exit_code: 3, output: "one\ntwo\nthree\n" })) });
    await act(async () => emit({ type: "provider_job_finished", ...job(), exit_code: 3 }));
    expect(row("claude").getByRole("log").textContent).toBe("one\ntwo\nthree\n");
    expect(row("claude").getByText("Failed with exit code 3")).toBeTruthy();
  });

  it("keeps the log of a job that exits 0 but leaves no version, such as a failed download", async () => {
    const end = { exit_code: 0, version_before: null, version_after: null };
    const { emit } = await show({ getProviderJob: vi.fn(async () => job({ running: false, ...end, output: "curl: (6) Could not resolve host\n" })) });
    await act(async () => emit({ type: "provider_job_finished", ...job(), ...end }));
    expect(row("claude").getByRole("log").textContent).toBe("curl: (6) Could not resolve host\n");
  });

  it("shows a refusal in the row", async () => {
    await show({ planProviderJob: vi.fn(async () => { throw new HttpError("turns running", 409); }) });
    click("claude", "Update");
    expect((await row("claude").findByRole("alert")).textContent).toBe("turns running");
    expect(row("claude").queryByRole("alertdialog")).toBeNull();
  });
});

describe("usage", () => {
  it("shows a bar per window, or Unavailable and the reason", async () => {
    const at = "2026-12-22T18:00:00Z";
    const { emit } = await show({}, [
      usage("claude", { status: "ok", reason: undefined, windows: [
        { name: "5-hour", used_pct: 28, remaining_pct: 72, resets_at: at },
        { name: "weekly", used_pct: 95, remaining_pct: 5, resets_at: null },
      ] }),
      usage("pi"),
    ]);
    const bar = await row("claude").findByRole("progressbar", { name: "5-hour left" });
    // The bar fills with what is left, like the sidebar usage popover (M6-R86).
    expect(bar.getAttribute("aria-valuenow")).toBe("72");
    expect((bar.firstElementChild as HTMLElement).style.width).toBe("72%");
    // The popover has no warning colour, so a low window keeps the accent colour too.
    const low = row("claude").getByRole("progressbar", { name: "weekly left" }).firstElementChild as HTMLElement;
    expect([low.style.width, low.style.background]).toEqual(["5%", "var(--accent)"]);
    expect(row("claude").getByText(`72% left · resets ${new Date(at).toLocaleString()}`)).toBeTruthy();
    expect(row("claude").getByText("5% left")).toBeTruthy();
    expect(row("pi").getByText("Usage: Unavailable (not reported)")).toBeTruthy();
    expect(row("pi").queryByRole("progressbar")).toBeNull();
    emit({ type: "usage_changed", usage: [usage("pi", { reason: "quota-axi failed" })] });
    expect(row("pi").getByText("Usage: Unavailable (quota-axi failed)")).toBeTruthy();
  });
});

describe("agy usage", () => {
  const win = (name: string) => ({ name, used_pct: 10, remaining_pct: 90, resets_at: null });

  it("shows only the Gemini windows on the agy card", async () => {
    const windows = ["Gemini 5-hour", "Gemini weekly", "Claude/GPT 5-hour", "Claude/GPT weekly"].map(win);
    await show({}, [usage("agy", { status: "ok", reason: undefined, windows })]);
    await row("agy").findByText("Gemini weekly");
    expect(row("agy").getAllByRole("progressbar").map((b) => b.getAttribute("aria-label"))).toEqual(["Gemini 5-hour left", "Gemini weekly left"]);
  });

  it("fills the whole bar at 100% left", async () => {
    await show({}, [usage("agy", { status: "ok", reason: undefined, windows: [{ ...win("Gemini weekly"), used_pct: 0, remaining_pct: 100 }] })]);
    const bar = await row("agy").findByRole("progressbar");
    expect((bar.firstElementChild as HTMLElement).style.width).toBe("100%");
  });

  it("says Unavailable when agy reports no Gemini window", async () => {
    await show({}, [usage("agy", { status: "ok", reason: undefined, windows: [win("Claude/GPT weekly")] })]);
    expect(await row("agy").findByText("Usage: Unavailable (no Gemini usage reported)")).toBeTruthy();
  });
});

describe("usage policy", () => {
  it("saves Pause with a threshold; the fallback CLI shows only for Fallback", async () => {
    const { client } = await show();
    const action = await row("claude").findByLabelText("When usage is low");
    expect(row("claude").queryByLabelText("Fallback CLI")).toBeNull();
    await pickOption(action, "Pause");
    fireEvent.change(row("claude").getByLabelText("Threshold %"), { target: { value: "25" } });
    click("claude", "Save");
    expect(client.putUsagePolicy).toHaveBeenCalledWith("claude", { action: "pause", threshold_pct: 25, fallback_cli: null });
    await row("claude").findByText("Saved.");
    await pickOption(action, "Fallback");
    const other = row("claude").getByLabelText("Fallback CLI");
    expect(other.textContent).toBe("Choose a CLI");
    fireEvent.keyDown(other, { key: "ArrowDown" });
    expect((await screen.findAllByRole("option")).map((o) => o.textContent)).toEqual(["Choose a CLI", "pi", "codex", "agy"]);
    fireEvent.keyDown(screen.getByRole("option", { name: "codex" }), { key: "Enter" });
    click("claude", "Save");
    expect(client.putUsagePolicy).toHaveBeenLastCalledWith("claude", { action: "fallback", threshold_pct: 25, fallback_cli: "codex" });
    await waitFor(() => row("claude").getByText("Saved."));
    // The fallback can be cleared again.
    await pickOption(other, "Choose a CLI");
    click("claude", "Save");
    expect(client.putUsagePolicy).toHaveBeenLastCalledWith("claude", { action: "fallback", threshold_pct: 25, fallback_cli: null });
    await waitFor(() => row("claude").getByText("Saved."));
  });

  it("shows the saved policy and a server 400 inline", async () => {
    await show({
      getUsagePolicy: vi.fn(async (cli): Promise<UsagePolicy> => ({ cli, action: "pause", threshold_pct: 40, fallback_cli: null, updated_at: 1 })),
      putUsagePolicy: vi.fn(async () => { throw new HttpError("threshold_pct must be 1 to 99", 400); }),
    });
    const threshold = (await row("claude").findByLabelText("Threshold %")) as HTMLInputElement;
    expect(threshold.value).toBe("40");
    expect(row("claude").getByLabelText("When usage is low").textContent).toBe("Pause");
    fireEvent.change(threshold, { target: { value: "0" } });
    click("claude", "Save");
    expect((await row("claude").findByRole("alert")).textContent).toBe("threshold_pct must be 1 to 99");
  });

  it("closes only the list on Escape, not Settings", async () => {
    await show();
    const onWindow = vi.fn();
    window.addEventListener("keydown", onWindow);
    fireEvent.keyDown(await row("claude").findByLabelText("When usage is low"), { key: "ArrowDown" });
    onWindow.mockClear();
    fireEvent.keyDown(await screen.findByRole("option", { name: "Pause" }), { key: "Escape" });
    window.removeEventListener("keydown", onWindow);
    expect(screen.queryByRole("option")).toBeNull();
    expect(onWindow).not.toHaveBeenCalled();
  });

  it("does not open the policy lists while disabled by an offline fieldset", async () => {
    await show({}, [], true);
    const action = await row("claude").findByLabelText("When usage is low");
    expect(action.matches(":disabled")).toBe(true);
    fireEvent.pointerDown(action, { button: 0, ctrlKey: false, pointerType: "mouse" });
    fireEvent.click(action);
    fireEvent.keyDown(action, { key: "ArrowDown" });
    expect(screen.queryByRole("option")).toBeNull();
    expect(action.classList.contains("disabled:pointer-events-none")).toBe(true);
  });
});

describe("Orbit look", () => {
  it("uses the Orbit controls and badges, and no legacy class", async () => {
    await show();
    const slot = (el: Element) => el.getAttribute("data-slot");
    const action = await row("claude").findByLabelText("When usage is low");
    expect(slot(action)).toBe("select-trigger");
    expect(slot(row("claude").getByLabelText("Threshold %"))).toBe("input");
    expect(screen.getAllByRole("button").map(slot)).toEqual(screen.getAllByRole("button").map(() => "button"));
    for (const el of [action, ...screen.getAllByRole("button")]) {
      expect(el.classList.contains("py-0!")).toBe(true);
      expect(el.classList.contains("outline-none!")).toBe(true);
    }
    expect(slot(row("claude").getByText("claude 1.0"))).toBe("badge");
    expect(slot(row("codex").getByText("Logged out"))).toBe("badge");
    expect(document.querySelector(".setting-row, section, select")).toBeNull();
  });

  it("styles the command confirmation and job log blocks with border, radius and padding", async () => {
    const { emit } = await show({
      getProviderJob: vi.fn(async () => ({
        job_id: "j1", cli: "claude", action: "update", running: false, exit_code: 3,
        timed_out: false, version_before: "claude 1.0", version_after: null, output: "failed\n",
      })),
    });
    click("claude", "Update");
    const confirmPre = (await row("claude").findByRole("alertdialog")).querySelector("pre")!;
    for (const cls of ["border", "border-orbit-border", "rounded-md"]) expect(confirmPre.classList.contains(cls)).toBe(true);
    expect(confirmPre.className).toMatch(/\bp-\d/);
    fireEvent.click(row("claude").getByRole("button", { name: "Cancel" }));
    await act(async () => emit({
      type: "provider_job_finished", job_id: "j1", cli: "claude", exit_code: 3,
      timed_out: false, version_before: "claude 1.0", version_after: null,
    }));
    const logPre = row("claude").getByRole("log");
    for (const cls of ["border", "border-orbit-border", "rounded-md"]) expect(logPre.classList.contains(cls)).toBe(true);
    expect(logPre.className).toMatch(/\bp-\d/);
  });
});

describe("usage reader", () => {
  const reader = (over: Partial<ProviderEntry> = {}) =>
    entry("quota-axi", { version: "0.1.72", login: { state: "unknown" }, models: [], ...over });
  const missing = () => reader({ installed: false, version: null, path: null });
  const list = (r: ProviderEntry) => ({ listProviders: async () => ({ providers: four(), usage_reader: r }) });
  const end = { type: "provider_job_finished", job_id: "j1", cli: "quota-axi", exit_code: 0, timed_out: false };

  it("has one row with version and Update, without login, models or usage policy", async () => {
    const { client } = await show(list(reader()));
    expect(row("quota-axi").getByText("0.1.72")).toBeTruthy();
    expect(row("quota-axi").getByRole("button", { name: "Update" })).toBeTruthy();
    for (const text of [/Login/, /models/, "When usage is low"]) expect(row("quota-axi").queryByText(text)).toBeNull();
    expect(client.getUsagePolicy).not.toHaveBeenCalledWith("quota-axi");
    // It is no fallback for a CLI.
    await pickOption(await row("claude").findByRole("combobox", { name: "When usage is low" }), "Fallback");
    fireEvent.keyDown(row("claude").getByRole("combobox", { name: "Fallback CLI" }), { key: "ArrowDown" });
    expect((await screen.findAllByRole("option")).map((o) => o.textContent)).not.toContain("quota-axi");
  });

  it("installs after the same confirmation, then shows the version", async () => {
    const { client, emit } = await show(list(missing()));
    expect(row("quota-axi").getByText("Not installed")).toBeTruthy();
    click("quota-axi", "Install");
    expect(client.startProviderJob).not.toHaveBeenCalled();
    fireEvent.click(await row("quota-axi").findByRole("button", { name: "Confirm" }));
    expect(client.startProviderJob).toHaveBeenCalledWith("quota-axi", "install", "tok");
    await row("quota-axi").findByRole("log");
    emit({ ...end, version_before: null, version_after: "0.1.72" });
    expect(row("quota-axi").getByText("Finished: not installed → 0.1.72")).toBeTruthy();
    expect(row("quota-axi").getByRole("button", { name: "Update" })).toBeTruthy();
  });

  it("says when an update found nothing newer, and follows providers_changed", async () => {
    const { emit } = await show(list(reader()));
    click("quota-axi", "Update");
    fireEvent.click(await row("quota-axi").findByRole("button", { name: "Confirm" }));
    await row("quota-axi").findByRole("log");
    emit({ ...end, version_before: "0.1.72", version_after: "0.1.72" });
    expect(row("quota-axi").getByText("Already the newest version: 0.1.72")).toBeTruthy();
    emit({ type: "providers_changed", providers: four(), usage_reader: reader({ version: "0.2.0" }) });
    expect(row("quota-axi").getByText("0.2.0")).toBeTruthy();
  });
});
