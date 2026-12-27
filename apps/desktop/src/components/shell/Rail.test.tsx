// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ActivityRailButton, InboxRailButton, LoopsRailButton, Rail, SnippetsRailButton } from "./Rail";

afterEach(cleanup);

function makeProps(over: Partial<Parameters<typeof Rail>[0]> = {}): Parameters<typeof Rail>[0] {
  return {
    view: "empty",
    sidebar: true,
    inboxCount: 0,
    toggleSidebar: vi.fn(),
    toggleSettings: vi.fn(),
    newConversation: vi.fn(),
    search: vi.fn(),
    refresh: vi.fn(),
    openInbox: vi.fn(),
    openSnippets: vi.fn(),
    openLoops: vi.fn(),
    openActivity: vi.fn(),
    openDirector: vi.fn(),
    ...over,
  };
}

describe("Rail", () => {
  it("renders workspace controls with the Orbit look, active states, and callbacks", () => {
    const props = makeProps({ view: "inbox", sidebar: true, inboxCount: 3 });
    const { container } = render(<Rail {...props} />);

    const nav = container.querySelector("nav.orbit.bg-orbit-background");
    expect(nav).not.toBeNull();
    expect(container.querySelector("[class*='canvas-']")).toBeNull();
    const buttons = [...nav!.querySelectorAll("button")];
    expect(buttons.length).toBe(10);
    expect(buttons.every((b) => b.dataset.slot === "tooltip-trigger" && b.classList.contains("size-9"))).toBe(true);
    expect(buttons.every((b) => b.classList.contains("aria-pressed:bg-orbit-accent") && b.classList.contains("aria-pressed:text-orbit-foreground"))).toBe(true);
    expect(nav?.querySelector("[data-slot=badge]")?.textContent).toBe("3");
    expect(nav?.getAttribute("aria-label")).toBe("Workspace controls");
    expect(screen.getByAltText("Hive").getAttribute("src")).toBe("/assets/colony.svg?v=2");

    expect(screen.getByTitle("Toggle workspaces").getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByTitle("Inbox").getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByTitle("Inbox").getAttribute("aria-label")).toBe("Inbox, 3 open");
    expect(screen.getByTitle("Inbox").textContent).toBe("3");
    expect(screen.getByTitle("Snippets").getAttribute("aria-pressed")).toBe("false");
    expect(screen.getByTitle("Loops").getAttribute("aria-pressed")).toBe("false");
    expect(screen.getByTitle("Activity").getAttribute("aria-pressed")).toBe("false");
    expect(screen.getByTitle("Settings").getAttribute("aria-pressed")).toBe("false");

    fireEvent.click(screen.getByTitle("Toggle workspaces"));
    fireEvent.click(screen.getByTitle("Inbox"));
    fireEvent.click(screen.getByTitle("New conversation"));
    fireEvent.click(screen.getByTitle("Search sessions (⌘K)"));
    fireEvent.click(screen.getByTitle("Refresh machines"));
    fireEvent.click(screen.getByTitle("Snippets"));
    fireEvent.click(screen.getByTitle("Loops"));
    fireEvent.click(screen.getByTitle("Activity"));
    fireEvent.click(screen.getByTitle("Settings"));

    expect(props.toggleSidebar).toHaveBeenCalledTimes(1);
    expect(props.openInbox).toHaveBeenCalledTimes(1);
    expect(props.newConversation).toHaveBeenCalledTimes(1);
    expect(props.search).toHaveBeenCalledTimes(1);
    expect(props.refresh).toHaveBeenCalledTimes(1);
    expect(props.openSnippets).toHaveBeenCalledTimes(1);
    expect(props.openLoops).toHaveBeenCalledTimes(1);
    expect(props.openActivity).toHaveBeenCalledTimes(1);
    expect(props.toggleSettings).toHaveBeenCalledTimes(1);
  });

  it("shows the name and the shortcut in a tooltip that carries the Orbit colors", async () => {
    render(<Rail {...makeProps()} />);
    fireEvent.focus(screen.getByTitle("Search sessions (⌘K)"));
    const tip = (await screen.findByRole("tooltip")).closest("[data-slot=tooltip-content]")!;
    expect(tip.firstChild?.textContent).toBe("Search sessions");
    expect(tip.querySelector("[data-slot=kbd]")?.textContent).toBe("⌘K");
    // The tooltip opens outside the rail, so it needs its own .orbit root for the variables.
    expect(tip.classList.contains("orbit")).toBe(true);
  });

  it("shows no shortcut for buttons without one, including Snippets", async () => {
    render(<Rail {...makeProps()} />);
    fireEvent.focus(screen.getByTitle("Snippets"));
    const snippetsTip = (await screen.findByRole("tooltip")).closest("[data-slot=tooltip-content]")!;
    expect(snippetsTip.firstChild?.textContent).toBe("Snippets");
    expect(snippetsTip.querySelector("[data-slot=kbd]")).toBeNull();
    fireEvent.blur(screen.getByTitle("Snippets"));

    fireEvent.focus(screen.getByTitle("Loops"));
    const loopsTip = (await screen.findByRole("tooltip")).closest("[data-slot=tooltip-content]")!;
    expect(loopsTip.firstChild?.textContent).toBe("Loops");
    expect(loopsTip.querySelector("[data-slot=kbd]")).toBeNull();
  });

  it("clears workspace and page pressed states while settings is open", () => {
    render(<Rail {...makeProps({ view: "settings", sidebar: true })} />);
    expect(screen.getByTitle("Toggle workspaces").getAttribute("aria-pressed")).toBe("false");
    expect(screen.getByTitle("Settings").getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByTitle("Inbox").getAttribute("aria-pressed")).toBe("false");
    expect(screen.getByTitle("Snippets").getAttribute("aria-pressed")).toBe("false");
    expect(screen.getByTitle("Loops").getAttribute("aria-pressed")).toBe("false");
    expect(screen.getByTitle("Activity").getAttribute("aria-pressed")).toBe("false");
  });

  it("puts Director right after Inbox and opens the Director page", () => {
    const props = makeProps({ view: "director" });
    const { container } = render(<Rail {...props} />);
    const titles = [...container.querySelectorAll("nav button")].map((b) => b.getAttribute("title"));
    expect(titles.indexOf("Director")).toBe(titles.indexOf("Inbox") + 1);
    expect(screen.getByTitle("Director").getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByTitle("Inbox").getAttribute("aria-pressed")).toBe("false");
    fireEvent.click(screen.getByTitle("Director"));
    expect(props.openDirector).toHaveBeenCalledTimes(1);
  });

  it("exports standalone rail buttons", () => {
    const open = vi.fn();
    render(
      <>
        <InboxRailButton active={false} count={0} open={open} />
        <SnippetsRailButton active={true} open={open} />
        <LoopsRailButton active={false} open={open} />
        <ActivityRailButton active={true} open={open} />
      </>,
    );
    expect(screen.getByTitle("Inbox").getAttribute("aria-label")).toBe("Inbox");
    expect(screen.getByTitle("Inbox").textContent).toBe("");
    expect(screen.getByTitle("Snippets").getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByTitle("Loops").getAttribute("aria-pressed")).toBe("false");
    expect(screen.getByTitle("Activity").getAttribute("aria-pressed")).toBe("true");
  });
});
