// @vitest-environment jsdom
// @ts-ignore: the app has no Node types
import { readFileSync } from "node:fs";
import { Dialog } from "@radix-ui/themes";
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";
import { Providers } from "@/ui/Providers";

afterEach(cleanup);

it("wraps the app in the dark amber Radix theme without a background of its own", () => {
  render(<Providers><p>app</p></Providers>);
  const root = screen.getByText("app").closest<HTMLElement>(".radix-themes")!;
  expect(root.classList.contains("dark")).toBe(true);
  expect({ ...root.dataset }).toMatchObject({
    isRootTheme: "true",
    accentColor: "amber",
    grayColor: "sand",
    radius: "medium",
    panelBackground: "solid",
    hasBackground: "false",
  });
});

it("gives Geist to the root theme and to a dialog in a portal", () => {
  const rule = readFileSync("src/index.css", "utf8").match(/^ *\.radix-themes \{[^}]*\}/m)![0];
  const style = document.head.appendChild(document.createElement("style"));
  style.textContent = rule;
  render(
    <Providers>
      <p>app</p>
      <Dialog.Root open>
        <Dialog.Content aria-describedby={undefined}><Dialog.Title>dialog</Dialog.Title></Dialog.Content>
      </Dialog.Root>
    </Providers>,
  );
  const theme = (text: string) => screen.getByText(text).closest<HTMLElement>(".radix-themes")!;
  const font = (el: HTMLElement) => getComputedStyle(el).getPropertyValue("--default-font-family");
  expect(theme("dialog")).not.toBe(theme("app"));
  expect(font(theme("dialog"))).toContain("Geist Variable");
  expect(font(theme("app"))).toBe(font(theme("dialog")));
  style.remove();
});
