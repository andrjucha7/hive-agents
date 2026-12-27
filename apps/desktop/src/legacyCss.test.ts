// @ts-ignore: the app has no Node types
import { readdirSync, readFileSync } from "node:fs";
import { expect, it } from "vitest";

const read = (path: string): string => readFileSync(path, "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
const css = ["src/canvas.css", "src/entry.css"].map(read).join("\n");
const source = (readdirSync("src", { recursive: true }) as string[])
  .filter((f) => /\.tsx?$/.test(f) && !/\.test\.tsx?$/.test(f))
  .map((f) => read(`src/${f}`))
  .join("\n");

it("has a rule only for a class that some component still uses", () => {
  const classes = new Set([...css.matchAll(/\.([a-z][\w-]*)(?=[^{}]*\{)/g)].map((m) => m[1]));
  expect(classes.has("canvas")).toBe(true);
  const used = (name: string) => new RegExp(`(?<![\\w-])className=[^\\n]*?["'\`\\s]${name}(?![\\w-])`).test(source);
  expect([...classes].filter((name) => !used(name))).toEqual([]);
});

const buttonSelectors = (text: string): string[] => {
  const out: string[] = [];
  for (const [, header] of text.matchAll(/([^{}@;]+)\{/g)) {
    // Split selector lists on top-level commas, keeping commas inside :not(...) intact.
    let depth = 0;
    let start = 0;
    for (let i = 0; i <= header.length; i++) {
      const ch = header[i];
      if (ch === "(") depth++;
      else if (ch === ")") depth--;
      else if ((ch === "," || i === header.length) && depth === 0) {
        const selector = header.slice(start, i).trim();
        if (/\bbutton\b/.test(selector)) out.push(selector);
        start = i + 1;
      }
    }
  }
  return out;
};

it("styles buttons only in the base layer and never a Radix or Orbit button", () => {
  const base = css.match(/@layer base \{[\s\S]*?\n\}/)?.[0] ?? "";
  expect(buttonSelectors(css.replace(base, ""))).toEqual([]);
  const body = base.replace(/^@layer base \{/, "").replace(/\}\s*$/, "");
  const required = ['[class*="rt-"]', "[data-slot]", "[data-radix-collection-item]"];
  const missing = buttonSelectors(body).filter((selector) => required.some((guard) => !selector.includes(guard)));
  expect(missing).toEqual([]);
});

it("declares no legacy variable that nothing uses", () => {
  const names = [...css.matchAll(/^\s*(--[\w-]+)\s*:/gm)].map((m) => m[1]);
  // Tailwind reads --color-x-n for its x-n utilities.
  const used = (name: string) => `${css}\n${source}`.includes(`var(${name})`)
    || (name.startsWith("--color-") && new RegExp(`-${name.slice(8)}(?!\\d)`).test(source));
  expect(names.filter((name) => !used(name))).toEqual([]);
  expect(names.filter((name) => name === "--panel" || name === "--muted")).toEqual([]);
});
