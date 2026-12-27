// @vitest-environment jsdom
import { Select as Themes } from "@radix-ui/themes";
import { cleanup, render, screen } from "@testing-library/react";
import { Select } from "radix-ui";
import { afterEach, expect, it, vi } from "vitest";
import { Providers } from "@/ui/Providers";
import { pickOption } from "./radix";

afterEach(cleanup);

it("picks an option of a Radix Themes Select", async () => {
  const change = vi.fn();
  render(
    <Providers>
      <Themes.Root defaultValue="a" onValueChange={change}>
        <Themes.Trigger aria-label="Letter" />
        <Themes.Content>
          <Themes.Item value="a">Alpha</Themes.Item>
          <Themes.Item value="b">Beta</Themes.Item>
        </Themes.Content>
      </Themes.Root>
    </Providers>,
  );
  await pickOption(screen.getByRole("combobox", { name: "Letter" }), "Beta");
  expect(change).toHaveBeenCalledExactlyOnceWith("b");
});

it("picks an option of a Select built on the radix-ui primitive, as shadcn does", async () => {
  const change = vi.fn();
  render(
    <Select.Root defaultValue="a" onValueChange={change}>
      <Select.Trigger aria-label="Letter"><Select.Value /></Select.Trigger>
      <Select.Portal>
        <Select.Content position="popper">
          <Select.Viewport>
            <Select.Item value="a"><Select.ItemText>Alpha</Select.ItemText></Select.Item>
            <Select.Item value="b"><Select.ItemText>Beta</Select.ItemText></Select.Item>
            <Select.Item value="c"><Select.ItemText>Gamma</Select.ItemText></Select.Item>
          </Select.Viewport>
        </Select.Content>
      </Select.Portal>
    </Select.Root>,
  );
  await pickOption(screen.getByRole("combobox", { name: "Letter" }), /gam/i);
  expect(change).toHaveBeenCalledExactlyOnceWith("c");
});

it("gives jsdom the browser APIs that Radix calls", () => {
  const el = document.createElement("div");
  expect(el.hasPointerCapture(1)).toBe(false);
  expect(() => { el.releasePointerCapture(1); el.scrollIntoView(); }).not.toThrow();
  expect(() => new ResizeObserver(() => {}).observe(el)).not.toThrow();
  expect(window.matchMedia("(min-width: 1px)").media).toBe("(min-width: 1px)");
});
