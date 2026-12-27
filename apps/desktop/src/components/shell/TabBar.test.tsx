// @vitest-environment jsdom
import { cleanup, createEvent, fireEvent, render, screen, within } from "@testing-library/react";
import { useState } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { TabBar, type TabItem } from "./TabBar";

afterEach(cleanup);

const items: TabItem[] = [
  { id: 1, name: "alpha", title: "alpha · Box", icon: <i data-testid="logo" />, status: <b>Working</b> },
  { id: 2, name: "Loops", icon: <i /> },
  { id: 3, name: "beta", icon: <i /> },
];
const closed = vi.fn();
const add = vi.fn();
/** Closes like the app: the tab on the right takes over, else the one on the left. */
function Bar() {
  const [s, set] = useState({ list: items, active: 1 });
  return (
    <TabBar tabs={s.list} active={s.active} focus={(active) => set((p) => ({ ...p, active }))} add={add}
      close={(id) => {
        closed(id);
        set((p) => {
          const at = p.list.findIndex((t) => t.id === id);
          const list = p.list.filter((t) => t.id !== id);
          return { list, active: p.active === id ? (list[at] ?? list[at - 1]).id : p.active };
        });
      }} />
  );
}
const tab = (name: string | RegExp) => screen.getByRole("tab", { name });
const active = () => screen.getAllByRole("tab").filter((t) => t.getAttribute("aria-selected") === "true").map((t) => t.textContent);

it("shows icon, name and status, and one tab stop", () => {
  render(<Bar />);
  expect(screen.getByRole("tablist", { name: "Open tabs" })).toBeTruthy();
  expect(within(tab(/alpha/)).getByTestId("logo")).toBeTruthy();
  expect(within(tab(/alpha/)).getByText("Working")).toBeTruthy();
  expect(screen.getAllByRole("tab").map((t) => t.tabIndex)).toEqual([0, -1, -1]);
  expect(within(tab("beta")).getByText("beta").className).toContain("truncate");
});

it("selects by click and adds with +", () => {
  render(<Bar />);
  fireEvent.click(tab("Loops"));
  expect(active()).toEqual(["Loops"]);
  fireEvent.click(screen.getByRole("button", { name: "New tab" }));
  expect(add).toHaveBeenCalledTimes(1);
});

it("moves with the arrow keys, Home and End, and takes the focus along", () => {
  render(<Bar />);
  const press = (key: string) => fireEvent.keyDown(document.activeElement!, { key });
  tab(/alpha/).focus();
  for (const [key, name] of [["ArrowRight", "Loops"], ["End", "beta"], ["ArrowRight", "alphaWorking"], ["ArrowLeft", "beta"], ["Home", "alphaWorking"]]) {
    press(key);
    expect(active()).toEqual([name]);
    expect(document.activeElement?.textContent).toBe(name);
  }
});

it("closes with Delete and keeps the focus in the bar", () => {
  render(<Bar />);
  tab(/alpha/).focus();
  fireEvent.keyDown(document.activeElement!, { key: "Delete" });
  expect(closed).toHaveBeenLastCalledWith(1);
  expect(document.activeElement).toBe(tab("Loops"));
});

it("closes with the button and the middle button, without selecting the tab", () => {
  render(<Bar />);
  fireEvent.click(screen.getByRole("button", { name: "Close Loops" }));
  expect(closed).toHaveBeenLastCalledWith(2);
  // Without this the browser starts to scroll.
  const down = createEvent.mouseDown(tab("beta"), { button: 1 });
  fireEvent(tab("beta"), down);
  expect(down.defaultPrevented).toBe(true);
  fireEvent(tab("beta"), new MouseEvent("auxclick", { bubbles: true, button: 2 }));
  expect(closed).toHaveBeenLastCalledWith(2);
  fireEvent(tab("beta"), new MouseEvent("auxclick", { bubbles: true, button: 1 }));
  expect(closed).toHaveBeenLastCalledWith(3);
  expect(active()).toEqual(["alphaWorking"]);
});

it("leaves the shortcuts of the browser alone", () => {
  closed.mockClear();
  render(<Bar />);
  tab(/alpha/).focus();
  for (const key of ["w", "t", "ArrowRight", "Delete"]) {
    expect(fireEvent.keyDown(document.activeElement!, { key, ctrlKey: true })).toBe(true);
    expect(fireEvent.keyDown(document.activeElement!, { key, metaKey: true })).toBe(true);
  }
  expect(closed).not.toHaveBeenCalled();
  expect(active()).toEqual(["alphaWorking"]);
});
