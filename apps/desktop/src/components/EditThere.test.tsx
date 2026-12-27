// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { HivedClient, saveHosts } from "../api";
import { forgetHandshakes, handshake } from "../api/machines";
import { EditThere } from "./EditThere";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

let body: unknown;
const save = () => act(async () => {
  await new HivedClient("http://m").putNotifications({} as never).catch((e: Error) => (failed = e.message));
});
let failed: string;

beforeEach(async () => {
  localStorage.clear();
  failed = "";
  vi.stubGlobal("fetch", vi.fn(async () => new Response(JSON.stringify(body), { status: 409 })));
  await handshake("http://m", async () => ({ version: "0.6.0", api_version: 1, min_client_api: 1 }));
  saveHosts([{ id: "c", label: "main box", url: "https://main.example/" }]);
});
afterEach(() => {
  cleanup();
  forgetHandshakes();
  vi.unstubAllGlobals();
});

it("says which machine holds the settings, with a link, and closes", async () => {
  body = { error: "global settings are edited on the coordinator", coordinator_url: "https://main.example" };
  render(<EditThere />);
  expect(screen.queryByRole("alert")).toBeNull();
  await save();
  const text = "Not saved. main box holds these settings; change them there.";
  expect(failed).toBe(text);
  expect(screen.getByRole("alert").textContent).toContain(text);
  const link = screen.getByRole("link", { name: "Open main box" });
  expect(link.getAttribute("href")).toBe("https://main.example/");
  expect(link.getAttribute("target")).toBe("_blank");
  expect(link.getAttribute("rel")).toContain("noopener");
  fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
  expect(screen.queryByRole("alert")).toBeNull();
});

it.each([
  ["https://other.example", "other.example", true],
  ["http://127.0.0.1:7777", "127.0.0.1", true],
  ["http://other.example", "other.example", false],
  ["https://a:b@other.example", "other.example", false],
  ["javascript:alert(1)", "The coordinator", false],
  ["", "The coordinator", false],
])("for %s names %s, link: %s", async (coordinator_url, name, linked) => {
  body = { error: "x", coordinator_url };
  render(<EditThere />);
  await save();
  expect(failed).toBe(`Not saved. ${name} holds these settings; change them there.`);
  expect(!!screen.queryByRole("link")).toBe(linked);
});

it("leaves every other 409 as it is", async () => {
  body = { error: "an update is already running" };
  render(<EditThere />);
  await save();
  expect(failed).toBe("an update is already running");
  expect(screen.queryByRole("alert")).toBeNull();
});

it("ignores 409 coordinator_url on passive GET requests", async () => {
  body = { error: "not a write", coordinator_url: "https://main.example/?approve=evil" };
  render(<EditThere />);
  await act(async () => {
    await new HivedClient("http://m").machines.getUpdate().catch((e: Error) => (failed = e.message));
  });
  expect(failed).toBe("not a write");
  expect(screen.queryByRole("alert")).toBeNull();
});

it("strips path, query and hash from coordinator_url and normalizes host matching", async () => {
  body = { error: "x", coordinator_url: "HTTPS://MAIN.EXAMPLE:443/path?approve=evil#frag" };
  render(<EditThere />);
  await save();
  expect(failed).toBe("Not saved. main box holds these settings; change them there.");
  const link = screen.getByRole("link", { name: "Open main box" });
  expect(link.getAttribute("href")).toBe("https://main.example/");
});

it("handles a JSON null 409 body without crashing", async () => {
  body = null;
  render(<EditThere />);
  await save();
  expect(failed).toBe("HTTP 409");
  expect(screen.queryByRole("alert")).toBeNull();
});

it("shows the coordinator notice for a 409 through the Tauri proxy", async () => {
  vi.stubGlobal("__TAURI_INTERNALS__", {});
  vi.mocked(invoke).mockResolvedValue({
    status: 409,
    body: JSON.stringify({ error: "x", coordinator_url: "https://main.example/?approve=bad" }),
  });
  render(<EditThere />);
  await save();
  expect(failed).toBe("Not saved. main box holds these settings; change them there.");
  expect(screen.getByRole("link", { name: "Open main box" }).getAttribute("href")).toBe("https://main.example/");
});
