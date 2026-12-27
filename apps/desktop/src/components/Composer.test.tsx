// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { pickOption } from "../test/radix";
import { Providers } from "../ui/Providers";
import { Composer, NewChat } from "./NewChat";
import { tuiBlock } from "./TuiPane";

afterEach(cleanup);

function composer(running = false) {
  const h = { send: vi.fn(), steer: vi.fn(), stop: vi.fn() };
  render(
    <Composer draft="hello" setDraft={() => {}} options={{ cli: "claude", model: "", effort: "medium" }}
      change={() => {}} disabled={false} palette={() => {}} running={running} {...h} />,
  );
  return h;
}

describe("Composer", () => {
  it("queues on Enter and steers on Ctrl+Enter", () => {
    const h = composer(true);
    const box = screen.getByLabelText("Message");
    fireEvent.keyDown(box, { key: "Enter" });
    expect(h.send).toHaveBeenCalledTimes(1);
    fireEvent.keyDown(box, { key: "Enter", shiftKey: true });
    expect(h.send).toHaveBeenCalledTimes(1);
    fireEvent.keyDown(box, { key: "Enter", ctrlKey: true });
    expect(h.steer).toHaveBeenCalledTimes(1);
    expect(h.send).toHaveBeenCalledTimes(1);
  });

  it("sends at once with Ctrl+Enter when no turn runs", () => {
    const h = composer(false);
    fireEvent.keyDown(screen.getByLabelText("Message"), { key: "Enter", ctrlKey: true });
    expect(h.steer).toHaveBeenCalledTimes(1);
    expect(h.send).not.toHaveBeenCalled();
  });

  it("shows Stop only while a turn runs", () => {
    composer(false);
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
    cleanup();
    const h = composer(true);
    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    expect(h.stop).toHaveBeenCalled();
  });
});

it("says that an archived chat is read-only, and sends nothing", () => {
  const send = vi.fn();
  const steer = vi.fn();
  render(<Composer draft="kept text" setDraft={() => {}} options={{ cli: "claude", model: "", effort: "medium" }}
    change={() => {}} disabled={false} readOnly send={send} steer={steer} palette={() => {}} />);
  const box = screen.getByLabelText<HTMLTextAreaElement>("Message");
  expect(box.disabled).toBe(true);
  expect(box.value).toBe("");
  expect(box.placeholder).toBe("Archived. You can only read this chat.");
  expect(screen.queryByRole("button")).toBeNull();
  fireEvent.keyDown(box, { key: "Enter" });
  fireEvent.keyDown(box, { key: "Enter", ctrlKey: true });
  expect(send).not.toHaveBeenCalled();
  expect(steer).not.toHaveBeenCalled();
});

describe("Composer permission mode", () => {
  it("shows Auto-edit by default and reports a new mode", async () => {
    const change = vi.fn();
    render(
      <Composer draft="" setDraft={() => {}} options={{ cli: "claude", model: "", effort: "medium" }}
        change={change} disabled={false} send={() => {}} palette={() => {}} />, { wrapper: Providers },
    );
    const mode = screen.getByLabelText("Permission mode");
    expect(mode.textContent).toBe("Auto-edit");
    await pickOption(mode, "Plan");
    expect(change).toHaveBeenCalledWith({ permission_mode: "plan" });
  });

  it("shows the mode the session keeps", () => {
    render(
      <Composer draft="" setDraft={() => {}} options={{ cli: "codex", model: "", effort: "medium", permission_mode: "ask" }}
        change={() => {}} disabled={false} send={() => {}} palette={() => {}} />,
    );
    expect(screen.getByLabelText("Permission mode").textContent).toBe("Ask");
  });
});

describe("Composer of a session", () => {
  const change = vi.fn();
  let event: (e: { type: string; [k: string]: unknown }) => void;
  const show = (sessionId?: string, options = { cli: "claude", model: "opus", effort: "medium" }) => render(
    <Composer draft="" setDraft={() => {}} options={options} change={change} disabled={false}
      send={() => {}} palette={() => {}} sessionId={sessionId} subscribe={(h) => { event = h.event; return () => {}; }} />,
  );

  it("follows a handoff of its session to the new CLI", () => {
    change.mockClear();
    show("s1");
    const message = (session_id: string, to_cli: string) =>
      ({ type: "chat_message", message: { session_id, kind: "handoff", meta: { from_cli: "claude", to_cli } } });
    act(() => { event(message("s2", "pi")); event(message("s1", "claude")); });
    expect(change).not.toHaveBeenCalled();
    act(() => event(message("s1", "codex")));
    expect(change).toHaveBeenCalledExactlyOnceWith({ cli: "codex", model: "", effort: "medium" });
  });

  it("keeps the picked model when a CLI-switch handoff lands on the CLI already chosen", () => {
    change.mockClear();
    show("s1", { cli: "codex", model: "gpt-6.2-sol", effort: "high" });
    act(() => event({ type: "chat_message", message: { session_id: "s1", kind: "handoff", meta: { from_cli: "claude", to_cli: "codex" } } }));
    expect(change).not.toHaveBeenCalled();
  });
});

describe("NewChat", () => {
  const host = (id: string, label: string) => ({ id, label, url: "http://localhost" });
  const folder = { id: "f", name: "Demo", path: "/demo", created_at: 0, repos: [{ name: "app", path: "/demo/app" }] };
  function newChat(over: Partial<Parameters<typeof NewChat>[0]> = {}) {
    vi.stubGlobal("fetch", vi.fn(async () => new Response("{}")));
    const h = { select: vi.fn(), start: vi.fn(), add: vi.fn(), terminal: vi.fn(), toggle: vi.fn() };
    const view = render(
      <NewChat host={host("a", "Box")} machines={[host("a", "Box"), host("b", "Lab")]} folders={[folder] as never}
        selected="/demo/app" connected open={false} draft="" setDraft={() => {}} busy={false} palette={() => {}} {...h} {...over} />,
      { wrapper: Providers },
    );
    return { ...h, container: view.container };
  }
  afterEach(() => vi.unstubAllGlobals());

  it("picks the machine and the workspace", async () => {
    const h = newChat();
    const workspace = screen.getByRole("combobox", { name: "Workspace" });
    expect(workspace.textContent).toBe("/demo/app");
    await pickOption(workspace, "/demo");
    expect(h.select).toHaveBeenLastCalledWith("a", "/demo");
    await pickOption(screen.getByRole("combobox", { name: "Machine" }), "Lab");
    expect(h.select).toHaveBeenLastCalledWith("b");
  });

  it("shows only folder and branch in the status line", () => {
    newChat({ folders: [{ ...folder, repos: [{ ...folder.repos[0], branch: "main" }] }] as never });
    expect(screen.getByRole("button", { name: /^app/ }).textContent).toBe("app (main)");
  });

  it("starts the chat in the workspace with the chosen options", async () => {
    const h = newChat();
    await pickOption(screen.getByLabelText("Effort"), "High");
    await pickOption(screen.getByLabelText("Permission mode"), "Plan");
    fireEvent.click(screen.getByRole("button", { name: "Start chat" }));
    expect(h.start).toHaveBeenCalledExactlyOnceWith("app", "/demo/app",
      { cli: "claude", model: "", effort: "high", permission_mode: "plan" });
  });

  it("offers a folder, and no start, without a workspace", () => {
    const h = newChat({ folders: [] });
    expect(screen.queryByLabelText("Workspace")).toBeNull();
    expect((screen.getByRole("button", { name: "Start chat" }) as HTMLButtonElement).disabled).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Add folder" }));
    expect(h.add).toHaveBeenCalled();
  });

  it("locks the pickers while a chat starts", () => {
    newChat({ busy: true });
    for (const name of ["Machine", "Workspace"])
      expect((screen.getByRole("combobox", { name }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("disables the view switch with the reason", () => {
    const why = (over: Parameters<typeof newChat>[0]) => {
      newChat({ tuiBlock, ...over });
      const radio = screen.getByRole("radio", { name: "Terminal view" }) as HTMLButtonElement;
      const title = radio.closest("[title]")!.getAttribute("title");
      const { disabled } = radio;
      cleanup();
      return disabled ? title : undefined;
    };
    expect(why({})).toBeUndefined();
    expect(why({ connected: false, folders: [] })).toBe("The machine is not connected");
    expect(why({ folders: [] })).toBe("Choose a folder first");
    expect(why({ busy: true })).toBe("The conversation is starting");
    const block = vi.fn(() => "Not with this CLI");
    expect(why({ tuiBlock: block })).toBe("Not with this CLI");
    expect(block).toHaveBeenLastCalledWith(expect.objectContaining({ role: "chat" }), "claude",
      { connected: true, running: false, started: false });
  });

  it.each(["Codex", "Antigravity"])("offers the terminal view for a new %s conversation", async (name) => {
    newChat({ tuiBlock });
    await pickOption(screen.getByLabelText("Provider"), new RegExp(name));
    expect(screen.getByLabelText("Provider").textContent).toContain(name);
    expect((screen.getByRole("radio", { name: "Terminal view" }) as HTMLButtonElement).disabled).toBe(false);
  });

  it("places the view switch left of the terminal button inside a container header with narrow-pane icons", () => {
    newChat({ tuiBlock });
    const termBtn = screen.getByTitle("Open host terminal");
    const radio = screen.getByRole("radio", { name: "Terminal view" });
    const switcherWrap = radio.closest("[title]")!;
    expect(switcherWrap.nextElementSibling).toBe(termBtn);
    expect(switcherWrap.closest(".\\@container")).toBeTruthy();
    expect(radio.querySelector("svg")?.getAttribute("class")).toContain("@2xl:hidden");
    expect(within(radio).getAllByText("Terminal view")[0].className).toContain("@max-2xl:hidden");
  });

  it("drops legacy classes and adds no nested Theme inside Providers", () => {
    const { container } = newChat();
    expect(container.querySelectorAll(".radix-themes")).toHaveLength(1);
    expect(container.innerHTML).not.toMatch(/canvas-|entry-controls|new-chat|provider-trigger/);
  });

  it("deduplicates workspace paths shared across folders", async () => {
    const dup = { id: "f2", name: "App", path: "/demo/app", created_at: 0, repos: [] };
    newChat({ folders: [folder, dup] as never });
    fireEvent.keyDown(screen.getByRole("combobox", { name: "Workspace" }), { key: "ArrowDown" });
    const opts = await screen.findAllByRole("option");
    expect(opts.map((o) => o.textContent)).toEqual(["/demo", "/demo/app"]);
  });
});
