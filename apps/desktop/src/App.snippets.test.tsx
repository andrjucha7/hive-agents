// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { App } from "./App";
import { Providers } from "./ui/Providers";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

it("opens the Snippets page in the center from the rail", async () => {
  vi.stubGlobal("fetch", vi.fn(async (url: string) =>
    String(url).includes("/api/snippets") ? new Response(JSON.stringify({ snippets: [] }), { status: 200 }) : new Response("{}", { status: 404 })));
  vi.stubGlobal("WebSocket", class { close() {} addEventListener() {} send() {} });
  render(<App />, { wrapper: Providers });
  fireEvent.click(screen.getByTitle("Snippets"));
  expect(await screen.findByRole("navigation", { name: "Snippet list" })).toBeTruthy();
  expect(screen.getByRole("heading", { name: "Snippets" }).className).toContain("rt-Heading");
  fireEvent.click(screen.getByTitle("Settings"));
  expect(screen.queryByRole("navigation", { name: "Snippet list" })).toBeNull();
});
