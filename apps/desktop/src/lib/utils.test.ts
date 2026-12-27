import { expect, it } from "vitest";
import { cn } from "@/lib/utils";

it("joins class names, skips falsy ones and lets the last Tailwind class win", () => {
  expect(cn("px-2 flex", false, { hidden: false, grow: true }, "px-4")).toBe("flex grow px-4");
  expect(cn("bg-orbit-panel", "bg-orbit-accent")).toBe("bg-orbit-accent");
});
