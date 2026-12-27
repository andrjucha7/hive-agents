// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Session } from "../../api";
import { Providers } from "../../ui/Providers";
import { SessionHeader } from "./SessionHeader";

afterEach(cleanup);

const session: Session = {
  id: "s1", project: "acme", slice: "login", role: "chat", container: "", worktree: "/w/acme", status: "running", stop_reason: null,
  restart_count: 0, created_at: 1, updated_at: 1, cli: "claude", model: null, effort: null, native_session_id: null, last_activity_at: 1,
};

const listProviders = vi.fn(async () => ({ providers: [{ cli: "codex", installed: true, login: { state: "logged_in" } }] }));

function makeProps(over: Partial<Parameters<typeof SessionHeader>[0]> = {}): Parameters<typeof SessionHeader>[0] {
  return {
    session, cli: "claude", hostLabel: "Box", terminalOpen: false, drawerOpen: false,
    toggleTerminal: vi.fn(), wake: vi.fn(), sleep: vi.fn(), stop: vi.fn(), archive: vi.fn(), toggleDrawer: vi.fn(),
    client: { listProviders } as never, handOff: vi.fn(),
    view: { shown: "chat", change: vi.fn() },
    ...over,
  };
}

describe("SessionHeader", () => {
  it("shows the session and calls back for each button", () => {
    const props = makeProps();
    const { container } = render(<SessionHeader {...props} />);
    expect(container.innerHTML).not.toContain("canvas-header");
    expect(screen.getByText("acme / login").className).toContain("rt-Heading");
    expect(screen.getByText("Box").closest(".rt-Badge")).toBeTruthy();
    expect(screen.getByTitle("Claude Code")).toBeTruthy();
    expect(screen.queryByTitle("Wake session")).toBeNull();
    expect(screen.getByTitle("Toggle terminal (⌘J)").getAttribute("aria-pressed")).toBe("false");
    expect(screen.getByTitle("Toggle terminal (⌘J)").getAttribute("data-accent-color")).toBe("gray");
    expect(screen.getByTitle("Toggle Diff & PR Drawer").getAttribute("aria-pressed")).toBe("false");
    expect(screen.getByTitle("Toggle Diff & PR Drawer").getAttribute("data-accent-color")).toBe("gray");
    expect(screen.getByTitle("Sleep session").getAttribute("data-accent-color")).toBe("gray");
    for (const [title, call] of [
      ["Toggle terminal (⌘J)", props.toggleTerminal], ["Sleep session", props.sleep], ["Stop session", props.stop],
      ["Archive session", props.archive], ["Toggle Diff & PR Drawer", props.toggleDrawer],
    ] as const) {
      fireEvent.click(screen.getByTitle(title));
      expect(call).toHaveBeenCalledTimes(1);
    }
  });

  it("offers Wake in place of Sleep for a sleeping session, and marks the open panels", () => {
    const props = makeProps({ session: { ...session, slice: null, status: "sleeping" }, terminalOpen: true, drawerOpen: true });
    render(<SessionHeader {...props} />);
    expect(screen.getByText("acme")).toBeTruthy();
    expect(screen.queryByTitle("Sleep session")).toBeNull();
    const wake = screen.getByTitle("Wake session");
    expect(wake.getAttribute("data-accent-color")).toBe("green");
    fireEvent.click(wake);
    expect(props.wake).toHaveBeenCalledTimes(1);
    const terminal = screen.getByTitle("Toggle terminal (⌘J)");
    const drawer = screen.getByTitle("Toggle Diff & PR Drawer");
    expect(terminal.getAttribute("aria-pressed")).toBe("true");
    expect(terminal.getAttribute("data-accent-color")).toBe("amber");
    expect(drawer.getAttribute("aria-pressed")).toBe("true");
    expect(drawer.getAttribute("data-accent-color")).toBe("amber");
  });

  it.each(["running", "sleeping"] as const)("shows the buttons of a %s session as Radix icon buttons with a native title only", (status) => {
    render(<SessionHeader {...makeProps({ session: { ...session, status } })} />);
    const buttons = screen.getAllByRole("button");
    expect(buttons).toHaveLength(6);
    for (const button of buttons) {
      expect(button.className).toContain("rt-IconButton");
      expect(button.title).not.toBe("");
      fireEvent.focus(button);
      expect(screen.queryByRole("tooltip")).toBeNull();
    }
  });

  it("hands the chat off to the CLI picked under Hand off to…", async () => {
    const props = makeProps();
    render(<SessionHeader {...props} />, { wrapper: Providers });
    fireEvent.keyDown(screen.getByTitle("Hand off to…"), { key: "Enter" });
    fireEvent.click(await screen.findByRole("menuitem", { name: /Codex/ }));
    expect(props.handOff).toHaveBeenCalledExactlyOnceWith("codex");
  });

  it("cuts a long name and scrolls nowhere: its title says it in full, and the machine", () => {
    const { container } = render(<SessionHeader {...makeProps()} />);
    expect(container.innerHTML).not.toContain("rt-r-ox-auto");
    const name = screen.getByText("acme / login");
    expect(name.className).toContain("rt-truncate");
    expect(name.title).toBe("acme / login · Box");
  });

  it("switches between the chat and the terminal view, or says why not on a click", async () => {
    const change = vi.fn();
    const app = render(<SessionHeader {...makeProps({ view: { shown: "chat", change } })} />, { wrapper: Providers });
    const item = (name: string) => screen.getByRole("radio", { name }) as HTMLButtonElement;
    expect(item("Chat").getAttribute("aria-checked")).toBe("true");
    fireEvent.click(item("Terminal view"));
    expect(change).toHaveBeenCalledExactlyOnceWith("tui");
    app.rerender(<SessionHeader {...makeProps({ view: { shown: "chat", change, disabled: "The session is archived" } })} />);
    expect(item("Terminal view").disabled).toBe(true);
    fireEvent.click(item("Terminal view").closest("[title]")!);
    expect(await screen.findByText("The session is archived")).toBeTruthy();
    expect(change).toHaveBeenCalledTimes(1);
    fireEvent.keyDown(document, { key: "Escape" });
    const trigger = item("Terminal view").closest("[title]") as HTMLElement;
    expect(trigger.tabIndex).toBe(0);
    fireEvent.keyDown(trigger, { key: "Enter" });
    expect(await screen.findByText("The session is archived")).toBeTruthy();
  });

  it("says on Sleep that the running turn ends first only in chat view for a chat with a running turn", () => {
    const long = "Sleep session (the running turn ends first)";
    const { rerender } = render(<SessionHeader {...makeProps({ turnRuns: true })} />);
    expect(screen.getByTitle(long)).toBeTruthy();
    rerender(<SessionHeader {...makeProps({ turnRuns: true, view: { shown: "tui", change: vi.fn() } })} />);
    expect(screen.getByTitle("Sleep session")).toBeTruthy();
    rerender(<SessionHeader {...makeProps({ turnRuns: true, session: { ...session, role: "worker" } })} />);
    expect(screen.getByTitle("Sleep session")).toBeTruthy();
    rerender(<SessionHeader {...makeProps({ turnRuns: false })} />);
    expect(screen.getByTitle("Sleep session")).toBeTruthy();
  });
});
