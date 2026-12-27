// @vitest-environment jsdom
import { Button } from "@radix-ui/themes";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { Providers } from "../ui/Providers";
import { HandoffMenu } from "./HandoffMenu";

afterEach(cleanup);

const entry = (cli: string, installed = true, state = "logged_in") => ({ cli, installed, login: { state }, models: [], efforts: [] });

async function menu(entries: object[], exclude?: string) {
  const pick = vi.fn();
  const listProviders = vi.fn(async () => ({ providers: entries }));
  render(<HandoffMenu client={{ listProviders } as never} exclude={exclude} pick={pick}><Button>Go</Button></HandoffMenu>, { wrapper: Providers });
  expect(listProviders).not.toHaveBeenCalled();
  fireEvent.keyDown(screen.getByRole("button", { name: "Go" }), { key: "Enter" });
  return pick;
}

it("offers only the CLIs that are installed and signed in", async () => {
  const pick = await menu([entry("claude"), entry("codex"), entry("pi", false), entry("agy", true, "logged_out")]);
  await screen.findByRole("menuitem", { name: /Codex/ });
  expect(screen.getAllByRole("menuitem")).toHaveLength(2);
  fireEvent.click(screen.getByRole("menuitem", { name: /Codex/ }));
  expect(pick).toHaveBeenCalledExactlyOnceWith("codex");
});

it("leaves out the excluded CLI and says when none is left", async () => {
  const pick = await menu([entry("claude"), entry("codex", true, "unknown")], "claude");
  const none = await screen.findByText("No other CLI is installed and signed in");
  fireEvent.click(none);
  expect(pick).not.toHaveBeenCalled();
});

it("stops showing loading when the provider list is empty or fails to load", async () => {
  await menu([]);
  expect(await screen.findByText("No other CLI is installed and signed in")).toBeTruthy();
  cleanup();
  const listProviders = vi.fn(async () => { throw new Error("offline"); });
  render(<HandoffMenu client={{ listProviders } as never} pick={() => {}}><Button>Go</Button></HandoffMenu>, { wrapper: Providers });
  fireEvent.keyDown(screen.getByRole("button", { name: "Go" }), { key: "Enter" });
  expect(await screen.findByText("Could not read the CLIs")).toBeTruthy();
});
