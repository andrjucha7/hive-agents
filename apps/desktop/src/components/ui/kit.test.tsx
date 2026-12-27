// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";
import { Badge } from "./badge";
import { Button } from "./button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "./collapsible";
import { Kbd, KbdGroup } from "./kbd";
import { Popover, PopoverContent, PopoverTrigger } from "./popover";
import { Progress } from "./progress";
import { ScrollArea, ScrollBar } from "./scroll-area";
import { Separator } from "./separator";
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from "./tooltip";

afterEach(cleanup);

it("Button renders a button, lets a caller's class win, and can style a link", () => {
  render(
    <>
      <Button className="bg-orbit-accent">Save</Button>
      <Button asChild variant="ghost"><a href="/docs">Docs</a></Button>
    </>,
  );
  const classes = screen.getByRole("button", { name: "Save" }).className.split(" ");
  expect(classes).toContain("bg-orbit-accent");
  expect(classes).not.toContain("bg-orbit-primary");
  expect(screen.getByRole("link", { name: "Docs" }).dataset.slot).toBe("button");
});

it("Badge renders its text in the chosen variant", () => {
  render(<Badge variant="secondary">3</Badge>);
  expect(screen.getByText("3").className).toContain("bg-orbit-secondary");
});

it("Collapsible shows its content only while open", () => {
  render(
    <Collapsible>
      <CollapsibleTrigger>Sessions</CollapsibleTrigger>
      <CollapsibleContent>One session</CollapsibleContent>
    </Collapsible>,
  );
  const trigger = screen.getByRole("button", { name: "Sessions" });
  expect(screen.queryByText("One session")).toBeNull();
  fireEvent.click(trigger);
  expect(screen.getByText("One session")).toBeTruthy();
  fireEvent.click(trigger);
  expect(screen.queryByText("One session")).toBeNull();
});

it("Tooltip opens when its trigger gets focus", async () => {
  render(
    <TooltipProvider>
      <Tooltip>
        <TooltipTrigger>Inbox</TooltipTrigger>
        <TooltipContent>Open the inbox</TooltipContent>
      </Tooltip>
    </TooltipProvider>,
  );
  expect(screen.queryByRole("tooltip")).toBeNull();
  fireEvent.focus(screen.getByRole("button", { name: "Inbox" }));
  expect((await screen.findByRole("tooltip")).textContent).toContain("Open the inbox");
});

it("Separator is decorative unless told otherwise", () => {
  render(<><Separator /><Separator decorative={false} orientation="vertical" /></>);
  expect(screen.getAllByRole("separator")).toHaveLength(1);
  expect(screen.getByRole("separator").getAttribute("aria-orientation")).toBe("vertical");
});

it("Kbd renders the keys of a shortcut", () => {
  render(<KbdGroup><Kbd>Ctrl</Kbd><Kbd>K</Kbd></KbdGroup>);
  expect(screen.getByText("K").tagName).toBe("KBD");
  expect(screen.getByText("Ctrl").parentElement?.textContent).toBe("CtrlK");
});

it("ScrollArea renders its content inside the viewport", () => {
  render(<ScrollArea>Long list</ScrollArea>);
  const viewport = screen.getByText("Long list").closest<HTMLElement>("[data-slot=scroll-area-viewport]");
  expect(viewport).toBeTruthy();
  expect(viewport?.className.split(" ")).toContain("focus-visible:ring-inset");
});

it("ScrollArea lifts horizontal ScrollBar out of Viewport and preserves corner reservation", () => {
  const { container } = render(
    <ScrollArea type="always">
      <div>Wide list</div>
      <ScrollBar orientation="horizontal" />
    </ScrollArea>,
  );
  const vertical = container.querySelector<HTMLElement>("[data-slot=scroll-area-scrollbar][data-orientation=vertical]");
  const horizontal = container.querySelector<HTMLElement>("[data-slot=scroll-area-scrollbar][data-orientation=horizontal]");
  expect(vertical).toBeTruthy();
  expect(horizontal).toBeTruthy();
  expect(horizontal?.closest("[data-slot=scroll-area-viewport]")).toBeNull();
  expect(horizontal?.closest("[data-slot=scroll-area]")).toBeTruthy();
  expect(vertical?.className.split(" ")).not.toContain("data-[orientation=vertical]:h-full");
});

it("Popover opens on click and closes on Escape", () => {
  render(
    <Popover>
      <PopoverTrigger>Usage</PopoverTrigger>
      <PopoverContent aria-label="Usage details">42% left</PopoverContent>
    </Popover>,
  );
  fireEvent.click(screen.getByRole("button", { name: "Usage" }));
  expect(screen.getByRole("dialog", { name: "Usage details" }).textContent).toBe("42% left");
  fireEvent.keyDown(document, { key: "Escape" });
  expect(screen.queryByRole("dialog")).toBeNull();
});

it("Progress reports its value and fills that share of the bar", () => {
  render(<Progress aria-label="Used" value={30} max={120} />);
  const bar = screen.getByRole("progressbar", { name: "Used" });
  expect(bar.getAttribute("aria-valuenow")).toBe("30");
  expect(bar.querySelector<HTMLElement>("[data-slot=progress-indicator]")?.style.width).toBe("25%");
});

it("Progress clamps out-of-range values and falls back on invalid max", () => {
  const err = console.error;
  console.error = () => {};
  try {
    render(
      <>
        <Progress aria-label="Negative" value={-10} max={100} />
        <Progress aria-label="Over" value={150} max={100} />
        <Progress aria-label="ZeroMax" value={50} max={0} />
        <Progress aria-label="NotANumber" value={Number.NaN} max={100} />
      </>,
    );
  } finally {
    console.error = err;
  }
  const widthOf = (name: string) =>
    screen.getByRole("progressbar", { name }).querySelector<HTMLElement>("[data-slot=progress-indicator]")?.style.width;
  expect(widthOf("Negative")).toBe("0%");
  expect(widthOf("Over")).toBe("100%");
  expect(widthOf("ZeroMax")).toBe("50%");
  expect(widthOf("NotANumber")).toBe("0%");
});
