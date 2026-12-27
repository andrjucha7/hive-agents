// @ts-ignore: the app has no Node types
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const read = (path: string): Uint8Array => readFileSync(new URL(`../${path}`, import.meta.url));
const text = (bytes: Uint8Array) => new TextDecoder("latin1").decode(bytes);
const uint32 = (bytes: Uint8Array, at: number) => new DataView(bytes.buffer, bytes.byteOffset).getUint32(at);

/** The icns entries: type → the PNG width, or null for the raw 16 and 32 px formats. */
function icnsEntries(icns: Uint8Array) {
  const entries = new Map<string, number | null>();
  for (let at = 8; at < icns.length; at += uint32(icns, at + 4)) {
    const png = text(icns.subarray(at + 9, at + 12)) === "PNG";
    entries.set(text(icns.subarray(at, at + 4)), png ? uint32(icns, at + 24) : null);
  }
  return entries;
}

describe("logo", () => {
  it("colony.svg is flat: two colours, no gradient, filter or stroke", () => {
    const svg = text(read("public/assets/colony.svg"));
    expect(svg).not.toMatch(/gradient|filter|stroke|shadow|style|opacity/i);
    expect(new Set(svg.match(/fill="[^"]+"/g))).toEqual(new Set(['fill="#161617"', 'fill="#c09a56"']));
  });

  it("the browser tab loads the logo under a new URL, past the cached old one", () => {
    const html = text(read("index.html"));
    expect(html).toContain('href="/assets/colony.svg?v=2"');
    expect(html).toContain('href="/assets/colony.png?v=2"');
  });

  it("icon.icns holds every size from 16 to 1024", () => {
    const icns = read("src-tauri/icons/icon.icns");
    expect(text(icns.subarray(0, 4))).toBe("icns");
    expect(uint32(icns, 4)).toBe(icns.length);
    const entries = icnsEntries(icns);
    // 16 and 32 px at 1x: raw colour plus mask.
    for (const type of ["is32", "s8mk", "il32", "l8mk"]) expect([...entries.keys()]).toContain(type);
    const pngs = { ic11: 32, ic12: 64, ic07: 128, ic13: 256, ic08: 256, ic14: 512, ic09: 512, ic10: 1024 };
    for (const [type, width] of Object.entries(pngs)) expect([type, entries.get(type)]).toEqual([type, width]);
  });
});
