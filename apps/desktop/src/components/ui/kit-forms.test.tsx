// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { pickOption } from "@/test/radix";
import { Input } from "./input";
import { Label } from "./label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "./select";
import { Switch } from "./switch";
import { Textarea } from "./textarea";

afterEach(cleanup);

it("Label names the Input it points to", () => {
  render(<><Label htmlFor="name">Name</Label><Input id="name" /></>);
  expect(screen.getByLabelText("Name").tagName).toBe("INPUT");
});

it("Input takes text and lets a caller's class win", () => {
  const change = vi.fn();
  render(<Input aria-label="Port" className="h-7" onChange={(e) => change(e.target.value)} />);
  const input = screen.getByRole("textbox", { name: "Port" });
  fireEvent.change(input, { target: { value: "8080" } });
  expect(change).toHaveBeenCalledExactlyOnceWith("8080");
  const classes = input.className.split(" ");
  expect(classes).toContain("h-7");
  expect(classes).not.toContain("h-9");
});

it("Textarea takes text and lets a caller's class win", () => {
  const change = vi.fn();
  render(<Textarea aria-label="Prompt" className="min-h-40" onChange={(e) => change(e.target.value)} />);
  const textarea = screen.getByRole("textbox", { name: "Prompt" });
  expect(textarea.tagName).toBe("TEXTAREA");
  fireEvent.change(textarea, { target: { value: "one\ntwo" } });
  expect(change).toHaveBeenCalledExactlyOnceWith("one\ntwo");
  const classes = textarea.className.split(" ");
  expect(classes).toContain("min-h-40");
  expect(classes).not.toContain("min-h-16");
});

it("Switch turns on by a click on its Label, and stays put while disabled", () => {
  const change = vi.fn();
  render(
    <>
      <Label htmlFor="sync">Sync</Label>
      <Switch id="sync" onCheckedChange={change} />
      <Switch aria-label="Locked" disabled onCheckedChange={change} />
    </>,
  );
  const sync = screen.getByRole("switch", { name: "Sync" });
  expect(sync.getAttribute("aria-checked")).toBe("false");
  fireEvent.click(screen.getByText("Sync"));
  expect(sync.getAttribute("aria-checked")).toBe("true");
  fireEvent.click(screen.getByRole("switch", { name: "Locked" }));
  expect(change).toHaveBeenCalledExactlyOnceWith(true);
});

it("Select shows its placeholder, then the option picked", async () => {
  const change = vi.fn();
  render(
    <Select onValueChange={change}>
      <SelectTrigger aria-label="Effort"><SelectValue placeholder="Default" /></SelectTrigger>
      <SelectContent>
        <SelectItem value="low">Low</SelectItem>
        <SelectItem value="high">High</SelectItem>
      </SelectContent>
    </Select>,
  );
  const trigger = screen.getByRole("combobox", { name: "Effort" });
  expect(trigger.textContent).toBe("Default");
  await pickOption(trigger, "High");
  expect(change).toHaveBeenCalledExactlyOnceWith("high");
  expect(trigger.textContent).toBe("High");
  expect(screen.queryByRole("option")).toBeNull();
});
