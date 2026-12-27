// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { McpServer } from "../api";
import { McpServerPage } from "./McpServerPage";
import type { McpClient } from "./McpSettings";

afterEach(() => {
  cleanup();
  localStorage.clear();
  vi.restoreAllMocks();
});

const SECTIONS = ["Definition", "Secrets", "Connection test", "Tools", "Logs", "Danger zone"];

function show(over: Partial<McpClient> = {}, name = "github") {
  const server: McpServer = {
    id: `id-${name}`, name, transport: "stdio", command: "npx", args: [], url: null, env_keys: ["TOKEN"], header_keys: [],
    auth: "none", enabled: true, availability: { machines: [], clis: [], roles: [] }, secrets: [{ key: "TOKEN", set: false }], tools: {},
  };
  const client = { getMcpLogs: vi.fn(async () => ({ logs: [] })), ...over } as Partial<McpClient> as McpClient;
  const check = { status: "ok" as const, checked_at: null, error: null,
    tools: [{ name: "push", description: "", rule: "inherit" as const, missing: false }] };
  return render(<McpServerPage client={client} row={{ server, check }} machines={[]} reload={async () => {}} onSaved={() => {}} back={() => {}} />);
}
const header = (name: string) => screen.getByRole("button", { name });
const isOpen = (name: string) => header(name).getAttribute("aria-expanded") === "true";
const body = (name: string) => document.getElementById(header(name).getAttribute("aria-controls")!)!;
const fail = (text: string) => vi.fn(async () => { throw new Error(text); });

describe("the sections of the server page", () => {
  it("are all open at first, except Logs", () => {
    show();
    expect(SECTIONS.filter((s) => !isOpen(s))).toEqual(["Logs"]);
    expect(body("Logs").hidden).toBe(true);
    expect(body("Tools").hidden).toBe(false);
    expect(within(body("Tools")).getByLabelText("push rule")).toBeTruthy();
  });

  it("fold and unfold by their header, which is a button for the keyboard", () => {
    show();
    for (const name of SECTIONS) {
      const before = isOpen(name);
      expect(header(name).tagName).toBe("BUTTON");
      expect(header(name).querySelector("svg")).toBeTruthy();
      fireEvent.click(header(name));
      expect(isOpen(name)).toBe(!before);
      expect(body(name).hidden).toBe(before);
      fireEvent.click(header(name));
      expect(isOpen(name)).toBe(before);
    }
  });

  it("keep the choice per section name, for every server", () => {
    show();
    fireEvent.click(header("Secrets"));
    fireEvent.click(header("Logs"));
    expect(localStorage.getItem("hive.mcp.section.Secrets")).toBe("closed");
    cleanup();
    show({}, "web");
    expect(SECTIONS.filter((s) => !isOpen(s))).toEqual(["Secrets"]);
  });

  it("keep unsaved text while folded", () => {
    show();
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "mine" } });
    fireEvent.click(screen.getByRole("button", { name: "Set" }));
    fireEvent.change(screen.getByLabelText("TOKEN value"), { target: { value: "s3cret" } });
    for (const name of ["Definition", "Secrets", "Definition", "Secrets"]) fireEvent.click(header(name));
    expect((screen.getByLabelText("Name") as HTMLInputElement).value).toBe("mine");
    expect((screen.getByLabelText("TOKEN value") as HTMLInputElement).value).toBe("s3cret");
  });

  it("show the newest log line when Logs opens", () => {
    vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockReturnValue(500);
    show();
    const log = screen.getByRole("log", { hidden: true });
    log.scrollTop = 0; // A hidden element has no scroll position.
    fireEvent.click(header("Logs"));
    expect(log.scrollTop).toBe(500);
  });
});

describe("the Radix look", () => {
  it("shows every section as an accordion in a card, with the stored values under Secrets", () => {
    show();
    for (const name of SECTIONS) {
      expect(header(name).closest(".rt-Card")).toBeTruthy();
      expect(header(name).closest("[data-orientation]")).toBeTruthy();
      expect(body(name).getAttribute("role")).toBe("region");
    }
    expect(within(body("Secrets")).getByRole("group", { name: "TOKEN" })).toBeTruthy();
    expect(screen.queryByText("Stored keys")).toBeNull();
  });

  it("uses Radix fields, switch and buttons, and no legacy class or section", () => {
    show();
    expect(screen.getByLabelText("Name").closest(".rt-TextFieldRoot")).toBeTruthy();
    expect(screen.getByLabelText("Arguments").closest(".rt-TextAreaRoot")).toBeTruthy();
    const enabled = screen.getByRole("switch", { name: "Enabled" });
    expect(enabled.getAttribute("aria-checked")).toBe("true");
    fireEvent.click(enabled);
    expect(enabled.getAttribute("aria-checked")).toBe("false");
    for (const name of ["All servers", "Save", "Set", "Test", "Delete"])
      expect(screen.getByRole("button", { name }).classList.contains("rt-Button")).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Set" }));
    expect(screen.getByLabelText("TOKEN value").closest(".rt-TextFieldRoot")).toBeTruthy();
    expect(document.querySelector(".setting-row, section")).toBeNull();
  });
});

describe("a section with an error", () => {
  it("opens when the logs cannot be read, and does not store that as a choice", async () => {
    show({ getMcpLogs: fail("no logs") });
    await waitFor(() => expect(isOpen("Logs")).toBe(true));
    expect(within(body("Logs")).getByRole("alert").textContent).toBe("no logs");
    expect(localStorage.getItem("hive.mcp.section.Logs")).toBeNull();
  });

  it.each([
    ["Definition", "updateMcpServer", "name must match", () => {
      fireEvent.change(screen.getByLabelText("Name"), { target: { value: "A" } });
      fireEvent.click(screen.getByRole("button", { name: "Save" }));
    }],
    ["Secrets", "putMcpSecrets", "refused", () => {
      fireEvent.click(screen.getByRole("button", { name: "Set" }));
      fireEvent.change(screen.getByLabelText("TOKEN value"), { target: { value: "x" } });
      fireEvent.click(screen.getByRole("button", { name: "Save value" }));
    }],
    ["Connection test", "testMcpServer", "offline", () => fireEvent.click(screen.getByRole("button", { name: "Test" }))],
    ["Tools", "putMcpToolRule", "refused", () => fireEvent.change(screen.getByLabelText("push rule"), { target: { value: "deny" } })],
    ["Danger zone", "deleteMcpServer", "refused", () => {
      fireEvent.click(screen.getByRole("button", { name: "Delete" }));
      fireEvent.click(screen.getByRole("button", { name: "Delete server" }));
    }],
  ] as const)("opens %s when it was folded before the refusal came", async (name, call, text, run) => {
    show({ [call]: fail(text) });
    run();
    fireEvent.click(header(name));
    expect(isOpen(name)).toBe(false);
    await waitFor(() => expect(isOpen(name)).toBe(true));
    expect(within(body(name)).getByRole("alert").textContent).toBe(text);
    // The user can still fold it.
    fireEvent.click(header(name));
    expect(isOpen(name)).toBe(false);
  });
});
