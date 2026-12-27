// @ts-ignore: the app has no Node types
import { readFileSync } from "node:fs";
import { expect, it } from "vitest";

const read = (path: string): string => readFileSync(path, "utf8");
const declared = (css: string) => new Set([...css.matchAll(/(--[\w-]+)\s*:/g)].map((m) => m[1]));

it("declares only prefixed names, so no Orbit token collides with Radix or the legacy CSS", () => {
  const orbit = declared(read("src/ui/orbit.css"));
  expect(orbit.size).toBeGreaterThan(0);
  expect([...orbit].filter((name) => !/^--(color-)?orbit-|^--font-geist$/.test(name))).toEqual([]);
  const others = ["node_modules/@radix-ui/themes/styles.css", "src/canvas.css", "src/entry.css"].map(read).join("\n");
  expect([...declared(others)].filter((name) => orbit.has(name))).toEqual([]);
});

it("maps every Orbit Tailwind colour to a token that exists", () => {
  const css = read("src/ui/orbit.css");
  const used = [...css.matchAll(/var\((--orbit-[\w-]+)\)/g)].map((m) => m[1]);
  expect(used.length).toBeGreaterThan(0);
  expect(used.filter((name) => !declared(css).has(name))).toEqual([]);
});

it("orders the Radix layer between Tailwind's base and its utilities", () => {
  const css = read("src/index.css").trimStart();
  expect(css.startsWith("@layer theme, base, radix, components, utilities;")).toBe(true);
  expect(css).toContain('@import "@radix-ui/themes/styles.css" layer(radix);');
  expect(css).toContain('@import "@fontsource-variable/geist";');
  expect(css).toContain('@import "./ui/orbit.css";');
});

it("keeps Radix defaults override inside @layer radix so utilities still win", () => {
  const css = read("src/index.css");
  const radixLayer = css.match(/@layer\s+radix\s*\{[\s\S]*?\n\}/)?.[0] ?? "";
  expect(radixLayer).toContain(".radix-themes");
  expect(radixLayer).toContain("--default-font-family:");
  expect(radixLayer).toContain("overflow-wrap: normal");
});
