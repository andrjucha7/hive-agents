// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { HttpError, type McpCheck, type McpServer } from "../api";
import { McpSettings, type McpClient } from "./McpSettings";

afterEach(() => {
  cleanup();
  localStorage.clear();
  vi.restoreAllMocks();
});

const server = (name: string, over: Partial<McpServer> = {}): McpServer => ({
  id: `id-${name}`, name, transport: "stdio", command: "npx", args: ["-y", "a b"], url: null, env_keys: [], header_keys: [],
  auth: "none", enabled: true, availability: { machines: [], clis: [], roles: [] }, secrets: [], tools: {}, ...over,
});
const check = (over: Partial<McpCheck> = {}): McpCheck => ({ status: null, checked_at: null, error: null, tools: [], ...over });
const tool = (name: string, over = {}) => ({ name, description: `does ${name}`, rule: "inherit" as const, missing: false, ...over });

async function show(servers: McpServer[], checks: Record<string, McpCheck> = {}, over: Partial<McpClient> = {}) {
  const db = { servers, checks };
  const find = (id: string) => db.servers.find((s) => s.id === id)!;
  const client: McpClient = {
    listMcpServers: vi.fn(async () => ({ servers: db.servers })),
    getMcpTools: vi.fn(async (id) => db.checks[id] ?? check()),
    createMcpServer: vi.fn(async (s) => {
      const made = server(s.name, { ...s, id: "new" });
      db.servers = [...db.servers, made];
      return { server: made };
    }),
    updateMcpServer: vi.fn(async (id, s) => ({ server: { ...find(id), ...s } })),
    deleteMcpServer: vi.fn(async (id) => void (db.servers = db.servers.filter((s) => s.id !== id))),
    putMcpSecrets: vi.fn(async (id) => ({ server: find(id) })),
    putMcpToolRule: vi.fn(async (id) => ({ server: find(id) })),
    testMcpServer: vi.fn(async (id) => db.checks[id] ?? check()),
    getMcpLogs: vi.fn(async () => ({ logs: [{ ts: 1766300000, level: "info", line: "-> initialize" }] })),
    exportMcp: vi.fn(async () => ({ mcpServers: {} })),
    importMcp: vi.fn(async () => ({ created: [], updated: [], skipped: [] })),
    ...over,
  };
  const handlers: Parameters<Parameters<typeof McpSettings>[0]["subscribe"]>[0][] = [];
  const subscribe = (h: (typeof handlers)[number]) => {
    handlers.push(h);
    return () => void handlers.splice(handlers.indexOf(h), 1);
  };
  render(<McpSettings client={client} machines={["kvm8", "mac"]} subscribe={subscribe} />);
  if (servers.length) await screen.findByRole("button", { name: servers[0].name });
  else await screen.findByText("No MCP servers yet.");
  return { client, db, changed: () => act(async () => handlers.forEach((h) => h.event({ type: "mcp_changed" }))) };
}
const open = (name: string) => fireEvent.click(screen.getByRole("button", { name }));
const button = (name: string) => fireEvent.click(screen.getByRole("button", { name }));
const type = (label: string, value: string) => fireEvent.change(screen.getByLabelText(label), { target: { value } });

describe("the server list", () => {
  it("shows transport, status dot, tool count and availability", async () => {
    await show(
      [
        server("github", { availability: { machines: ["kvm8"], clis: ["claude", "pi"], roles: ["worker"] } }),
        server("web", { transport: "http", enabled: false }),
        server("mail"),
      ],
      { "id-github": check({ status: "ok", tools: [tool("a"), tool("b"), tool("old", { missing: true })] }), "id-mail": check({ status: "auth_required" }) },
    );
    const row = (name: string) => within(screen.getByRole("listitem", { name }));
    expect(row("github").getByText("stdio")).toBeTruthy();
    expect(row("github").getByRole("img", { name: "Connected" })).toBeTruthy();
    expect(row("github").getByText("2 tools")).toBeTruthy();
    expect(row("github").getByText("kvm8 · claude, pi · worker")).toBeTruthy();
    expect(row("web").getByText("http")).toBeTruthy();
    expect(row("web").getByRole("img", { name: "Not tested" })).toBeTruthy();
    expect(row("web").getByText("Off")).toBeTruthy();
    expect(row("web").getByText("Everywhere")).toBeTruthy();
    expect(row("mail").getByRole("img", { name: "Login needed" })).toBeTruthy();
    for (const name of ["Add", "Import", "Export"]) expect(screen.getByRole("button", { name })).toBeTruthy();
  });

  it("is Radix cards with a status badge, and no legacy class or section", async () => {
    await show([server("github"), server("web", { enabled: false })], { "id-github": check({ status: "error" }) });
    const row = screen.getByRole("listitem", { name: "github" });
    expect(row.classList.contains("rt-Card")).toBe(true);
    const badge = within(row).getByRole("img", { name: "Failed" });
    expect(badge.classList.contains("rt-Badge")).toBe(true);
    expect(badge.getAttribute("data-accent-color")).toBe("red");
    expect(badge.textContent).toBe("Failed");
    expect(badge.title).toBe("Failed");
    for (const name of ["Add", "Import", "Export", "github"])
      expect(screen.getByRole("button", { name }).classList.contains("rt-Button")).toBe(true);
    expect(document.querySelector(".setting-row, section")).toBeNull();
  });

  it("refreshes on mcp_changed", async () => {
    const { db, changed } = await show([server("github")]);
    db.servers = [server("github"), server("linear")];
    await changed();
    expect(await screen.findByRole("button", { name: "linear" })).toBeTruthy();
  });
});

describe("the server page", () => {
  it("adds a server and opens its page", async () => {
    const { client } = await show([]);
    button("Add");
    type("Name", "files");
    type("Command", "npx");
    type("Arguments", "-y\nmy server\n");
    button("Save");
    await screen.findByRole("heading", { name: "files" });
    expect(client.createMcpServer).toHaveBeenCalledWith(
      expect.objectContaining({ name: "files", transport: "stdio", command: "npx", args: ["-y", "my server"], enabled: true }),
    );
  });

  it("switches to a URL and names the Authorization header for a bearer token", async () => {
    const { client } = await show([server("github")]);
    open("github");
    type("Transport", "http");
    expect(screen.queryByLabelText("Command")).toBeNull();
    type("URL", "https://mcp.dev");
    type("Auth", "bearer");
    button("Save");
    await waitFor(() => expect(client.updateMcpServer).toHaveBeenCalledWith("id-github",
      expect.objectContaining({ transport: "http", url: "https://mcp.dev", auth: "bearer", header_keys: ["Authorization"] })));
  });

  it("drops the fields of the other transport, so a re-import does not see a moved server", async () => {
    const { client } = await show([server("github"), server("web", { transport: "http", command: null, args: [], url: "https://mcp.dev" })]);
    open("github");
    type("Transport", "http");
    type("URL", "https://mcp.dev");
    button("Save");
    await waitFor(() => expect(client.updateMcpServer).toHaveBeenLastCalledWith("id-github",
      expect.objectContaining({ command: null, args: [], url: "https://mcp.dev" })));
    button("All servers");
    open("web");
    type("Transport", "stdio");
    type("Command", "npx");
    button("Save");
    await waitFor(() => expect(client.updateMcpServer).toHaveBeenLastCalledWith("id-web", expect.objectContaining({ command: "npx", url: null })));
  });

  it("names the Authorization header when Auth is chosen before the transport", async () => {
    const { client } = await show([server("github")]);
    open("github");
    type("Auth", "bearer");
    type("Transport", "http");
    type("URL", "https://mcp.dev");
    button("Save");
    await waitFor(() => expect(client.updateMcpServer).toHaveBeenCalledWith("id-github", expect.objectContaining({ header_keys: ["Authorization"] })));
  });

  it("keeps arguments that a text box cannot show when they were not edited", async () => {
    const { client } = await show([server("github", { args: ["a\nb", ""] })]);
    open("github");
    type("Command", "node");
    button("Save");
    await waitFor(() => expect(client.updateMcpServer).toHaveBeenCalledWith("id-github",
      expect.objectContaining({ command: "node", args: ["a\nb", ""] })));
  });

  it("sets, replaces and clears a secret and never shows it", async () => {
    const { client, db, changed } = await show([server("github", { env_keys: ["TOKEN", "OTHER"], auth: "env",
      secrets: [{ key: "TOKEN", set: true }, { key: "OTHER", set: false }] })]);
    open("github");
    const secret = (key: string) => within(screen.getByRole("group", { name: key }));
    expect(secret("TOKEN").getByText("set")).toBeTruthy();
    expect(secret("OTHER").getByText("not set")).toBeTruthy();
    fireEvent.click(secret("TOKEN").getByRole("button", { name: "Replace" }));
    const input = secret("TOKEN").getByLabelText("TOKEN value") as HTMLInputElement;
    expect(input.type).toBe("password");
    expect(input.value).toBe("");
    fireEvent.change(input, { target: { value: "s3cret" } });
    fireEvent.click(secret("TOKEN").getByRole("button", { name: "Save value" }));
    await waitFor(() => expect(client.putMcpSecrets).toHaveBeenCalledWith("id-github", { TOKEN: "s3cret" }));
    await waitFor(() => expect(screen.queryByLabelText("TOKEN value")).toBeNull());
    fireEvent.click(secret("TOKEN").getByRole("button", { name: "Clear" }));
    await waitFor(() => expect(client.putMcpSecrets).toHaveBeenLastCalledWith("id-github", { TOKEN: null }));
    db.servers = [{ ...db.servers[0], secrets: [{ key: "TOKEN", set: false }] }];
    await changed();
    await waitFor(() => expect(secret("TOKEN").getByText("not set")).toBeTruthy());
  });

  it("sets a tool rule and clears it with Inherit", async () => {
    const { client } = await show([server("github")], { "id-github": check({ status: "ok", tools: [tool("push", { rule: "ask" }), tool("gone", { missing: true })] }) });
    open("github");
    const rule = screen.getByLabelText("push rule") as HTMLSelectElement;
    expect([...rule.options].map((o) => o.text)).toEqual(["Inherit", "Allow", "Ask", "Deny"]);
    expect(rule.value).toBe("ask");
    expect(screen.getByText("does push")).toBeTruthy();
    expect(screen.getByText("No longer listed")).toBeTruthy();
    fireEvent.change(rule, { target: { value: "deny" } });
    await waitFor(() => expect(client.putMcpToolRule).toHaveBeenCalledWith("id-github", "push", "deny"));
    fireEvent.change(rule, { target: { value: "inherit" } });
    await waitFor(() => expect(client.putMcpToolRule).toHaveBeenLastCalledWith("id-github", "push", null));
  });

  it("limits a server to roles; all is the default and the last choice stays", async () => {
    const { client } = await show([server("github", { availability: { machines: ["gone"], clis: [], roles: [] } })]);
    open("github");
    const group = (name: string) => within(screen.getByRole("group", { name }));
    const box = (g: string, name: string) => group(g).getByLabelText(name) as HTMLInputElement;
    expect(box("Roles", "All").checked).toBe(true);
    expect(box("CLIs", "All").checked).toBe(true);
    expect(box("Machines", "gone").checked).toBe(true);
    expect(box("Machines", "mac").checked).toBe(false);
    fireEvent.click(box("Roles", "worker"));
    expect(box("Roles", "All").checked).toBe(false);
    // An empty list means "all", so the last choice cannot be taken away by accident.
    expect(box("Roles", "worker").disabled).toBe(true);
    button("Save");
    await waitFor(() => expect(client.updateMcpServer).toHaveBeenCalledWith("id-github",
      expect.objectContaining({ availability: { machines: ["gone"], clis: [], roles: ["worker"] } })));
  });

  it("tests the connection and shows the result, the tools and the last 200 log lines", async () => {
    const { client, db } = await show([server("github")]);
    vi.mocked(client.testMcpServer).mockImplementation(async (id) => (db.checks[id] = check({ status: "ok", checked_at: 1, tools: [tool("push")] })));
    open("github");
    button("Logs");
    expect((await screen.findByRole("log")).textContent).toContain("-> initialize");
    expect(client.getMcpLogs).toHaveBeenCalledWith("id-github", 200);
    button("Test");
    expect(await screen.findByText(/Connected · 1 tool/)).toBeTruthy();
    expect(screen.getByLabelText("push rule")).toBeTruthy();
    vi.mocked(client.testMcpServer).mockImplementation(async (id) => (db.checks[id] = check({ status: "error", checked_at: 2, error: "exited with code 1" })));
    button("Test");
    expect(await screen.findByText(/exited with code 1/)).toBeTruthy();
    type("Command", "other");
    expect((screen.getByRole("button", { name: "Test" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("keeps an unsaved edit when mcp_changed refreshes the server", async () => {
    const { db, changed } = await show([server("github")]);
    open("github");
    type("Command", "mine");
    db.servers = [server("github", { command: "theirs", secrets: [{ key: "TOKEN", set: true }] })];
    await changed();
    expect(await screen.findByRole("group", { name: "TOKEN" })).toBeTruthy();
    expect((screen.getByLabelText("Command") as HTMLInputElement).value).toBe("mine");
  });

  it.each([["Environment names", "stdio", "TOKEN=abc123"], ["Header names", "http", "Authorization: Bearer abc123"]] as const)(
    "refuses a pasted value in %s without sending or repeating it", async (label, transport, line) => {
      const { client } = await show([server("github", { transport, url: "https://mcp.dev" })]);
      open("github");
      type(label, line);
      button("Save");
      const alert = await screen.findByRole("alert");
      expect(alert.textContent).not.toContain("abc123");
      expect(alert.parentElement!.contains(screen.getByLabelText(label))).toBe(true);
      expect(client.updateMcpServer).not.toHaveBeenCalled();
    });

  it("keeps a limit another window set while a different list is edited", async () => {
    const { client, db, changed } = await show([server("github")]);
    open("github");
    const box = (g: string, name: string) => within(screen.getByRole("group", { name: g })).getByLabelText(name) as HTMLInputElement;
    fireEvent.click(box("Machines", "mac"));
    db.servers = [server("github", { availability: { machines: [], clis: [], roles: ["worker"] } })];
    await changed();
    await waitFor(() => expect(box("Roles", "worker").checked).toBe(true));
    button("Save");
    await waitFor(() => expect(client.updateMcpServer).toHaveBeenCalledWith("id-github",
      expect.objectContaining({ availability: { machines: ["mac"], clis: [], roles: ["worker"] } })));
  });

  it("keeps what is typed while a save runs", async () => {
    let finish = () => {};
    const { client } = await show([server("github")], {}, {
      updateMcpServer: vi.fn((_id, s) => new Promise<{ server: McpServer }>((done) => { finish = () => done({ server: server("github", s) }); })),
    });
    open("github");
    type("Command", "node");
    button("Save");
    type("Name", "renamed");
    await act(async () => finish());
    await waitFor(() => expect(client.listMcpServers).toHaveBeenCalledTimes(2));
    expect((screen.getByLabelText("Name") as HTMLInputElement).value).toBe("renamed");
    // Leaving during a save must not open the page again.
    button("Save");
    button("All servers");
    await act(async () => finish());
    expect(await screen.findByRole("button", { name: "Export" })).toBeTruthy();
  });

  it("shows the saved values when the refresh after a save fails", async () => {
    const { client } = await show([server("github")]);
    open("github");
    type("Command", "node");
    vi.mocked(client.listMcpServers).mockRejectedValue(new Error("offline"));
    button("Save");
    expect(await screen.findByText("offline")).toBeTruthy();
    expect((screen.getByLabelText("Command") as HTMLInputElement).value).toBe("node");
    // The next save must not put the old command back.
    fireEvent.click(screen.getByLabelText("Enabled"));
    button("Save");
    await waitFor(() => expect(client.updateMcpServer).toHaveBeenLastCalledWith("id-github", expect.objectContaining({ command: "node", enabled: false })));
  });

  it("shows a refused tool rule in the row of the tool", async () => {
    const text = 'tool name must match [A-Za-z0-9_-]+: "files.read"';
    await show([server("github")], { "id-github": check({ status: "ok", tools: [tool("files.read"), tool("push")] }) },
      { putMcpToolRule: vi.fn(async () => { throw new HttpError(text, 400); }) });
    open("github");
    fireEvent.change(screen.getByLabelText("files.read rule"), { target: { value: "deny" } });
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toBe(text);
    expect(alert.closest("tr")!.contains(screen.getByLabelText("files.read rule"))).toBe(true);
  });

  it("drops the Authorization header, and so its token, when Auth is no longer bearer", async () => {
    const { client } = await show([server("web", { transport: "http", url: "https://mcp.dev", auth: "bearer", header_keys: ["X-Org", "Authorization"] })]);
    open("web");
    type("Auth", "none");
    button("Save");
    await waitFor(() => expect(client.updateMcpServer).toHaveBeenCalledWith("id-web", expect.objectContaining({ auth: "none", header_keys: ["X-Org"] })));
  });

  it("deletes a server only after a confirm step", async () => {
    const { client } = await show([server("github"), server("web")]);
    open("github");
    button("Delete");
    const ask = () => within(screen.getByRole("alertdialog", { name: "Delete github" }));
    fireEvent.click(ask().getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(client.deleteMcpServer).not.toHaveBeenCalled();
    button("Delete");
    fireEvent.click(ask().getByRole("button", { name: "Delete server" }));
    await waitFor(() => expect(client.deleteMcpServer).toHaveBeenCalledWith("id-github"));
    expect(await screen.findByRole("button", { name: "web" })).toBeTruthy();
    await waitFor(() => expect(screen.queryByRole("button", { name: "github" })).toBeNull());
  });

  it.each([
    ['name must match [a-z0-9_-]{1,40} without __: "A"', 400, "Name"],
    ['an MCP server named "github" exists', 409, "Name"],
    ["a stdio server needs a command", 400, "Command"],
  ])("shows %s next to its field", async (text, status, label) => {
    await show([server("github")], {}, { updateMcpServer: vi.fn(async () => { throw new HttpError(text, status); }) });
    open("github");
    type("Command", "x");
    button("Save");
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toBe(text);
    expect(alert.parentElement!.contains(screen.getByLabelText(label))).toBe(true);
    expect(screen.getByLabelText(label).getAttribute("aria-invalid")).toBe("true");
  });

  it("shows a URL error next to the URL", async () => {
    const text = 'an http or sse server needs an http(s) URL: ""';
    await show([server("github", { transport: "http" })], {}, { updateMcpServer: vi.fn(async () => { throw new HttpError(text, 400); }) });
    open("github");
    type("URL", "x");
    button("Save");
    expect((await screen.findByRole("alert")).parentElement!.contains(screen.getByLabelText("URL"))).toBe(true);
  });
});

describe("import and export", () => {
  const result = { created: ["github"], updated: ["web"], skipped: [{ name: "Bad", reason: "name must match" }] };

  it.each(["Import", "Export"])("opens %s as a Radix dialog; Escape closes only the dialog", async (name) => {
    await show([server("github")]);
    const escape = vi.fn();
    window.addEventListener("keydown", escape);
    expect(screen.queryByRole("dialog")).toBeNull();
    button(name);
    const dialog = screen.getByRole("dialog", { name: `${name} MCP servers` });
    expect(dialog.classList.contains("rt-DialogContent")).toBe(true);
    fireEvent.keyDown(dialog, { key: "Escape" });
    window.removeEventListener("keydown", escape);
    expect(screen.queryByRole("dialog")).toBeNull();
    // Settings closes on an Escape that reaches the window.
    expect(escape).not.toHaveBeenCalled();
  });

  it("forgets the pasted text when the dialog closes", async () => {
    await show([]);
    button("Import");
    type("MCP JSON", "s3cret");
    button("Close");
    button("Import");
    expect((screen.getByLabelText("MCP JSON") as HTMLTextAreaElement).value).toBe("");
  });

  it("shows the imported server in the list behind the dialog", async () => {
    const { db } = await show([], {}, { importMcp: vi.fn(async () => {
      db.servers = [server("github")];
      return result;
    }) });
    button("Import");
    type("MCP JSON", "{}");
    button("Import JSON");
    await screen.findByText("Created: github");
    button("Close");
    expect(await screen.findByRole("listitem", { name: "github" })).toBeTruthy();
  });

  it("shows a failed export in the dialog", async () => {
    await show([], {}, { exportMcp: vi.fn(async () => { throw new Error("offline"); }) });
    button("Export");
    button("Export JSON");
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toBe("offline");
    expect(screen.getByRole("dialog").contains(alert)).toBe(true);
  });

  it("disables Export JSON while running and skips the download if the dialog closes first", async () => {
    let finish!: (data: Record<string, unknown>) => void;
    const exportMcp = vi.fn(() => new Promise<Record<string, unknown>>((done) => { finish = done; }));
    const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
    vi.stubGlobal("URL", Object.assign(URL, { createObjectURL: () => "blob:x", revokeObjectURL: () => {} }));
    await show([], {}, { exportMcp });
    button("Export");
    const submit = screen.getByRole("button", { name: "Export JSON" }) as HTMLButtonElement;
    fireEvent.click(submit);
    expect(submit.disabled).toBe(true);
    fireEvent.click(submit);
    expect(exportMcp).toHaveBeenCalledTimes(1);
    button("Close");
    await act(async () => finish({ mcpServers: {} }));
    expect(click).not.toHaveBeenCalled();
  });

  it("imports pasted JSON and shows what happened", async () => {
    const { client } = await show([], {}, { importMcp: vi.fn(async () => result) });
    button("Import");
    type("MCP JSON", "{nope");
    button("Import JSON");
    expect((await screen.findByRole("alert")).textContent).toContain("not valid JSON");
    expect(client.importMcp).not.toHaveBeenCalled();
    type("MCP JSON", '{"mcpServers":{"github":{"command":"npx"}}}');
    button("Import JSON");
    expect(await screen.findByText("Created: github")).toBeTruthy();
    expect(screen.getByText("Updated: web")).toBeTruthy();
    expect(screen.getByText("Skipped: Bad (name must match)")).toBeTruthy();
    expect(client.importMcp).toHaveBeenCalledWith({ mcpServers: { github: { command: "npx" } } });
    // The pasted text can hold secrets.
    expect((screen.getByLabelText("MCP JSON") as HTMLTextAreaElement).value).toBe("");
  });

  it("imports a file and shows a refusal inline", async () => {
    const { client } = await show([], {}, { importMcp: vi.fn(async () => { throw new HttpError("no MCP servers found", 400); }) });
    button("Import");
    fireEvent.change(screen.getByLabelText("MCP file"), { target: { files: [new File(['{"a":1}'], "mcp.json")] } });
    expect((await screen.findByRole("alert")).textContent).toBe("no MCP servers found");
    expect(client.importMcp).toHaveBeenCalledWith({ a: 1 });
  });

  it("downloads the server's export as it is", async () => {
    const data = { mcpServers: { github: { command: "npx", env: { TOKEN: "" } } } };
    let blob: Blob | undefined;
    vi.stubGlobal("URL", Object.assign(URL, { createObjectURL: (b: Blob) => ((blob = b), "blob:x"), revokeObjectURL: () => {} }));
    const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
    await show([], {}, { exportMcp: vi.fn(async () => data) });
    button("Export");
    expect(screen.getByText("Arguments and URLs are exported as they are.")).toBeTruthy();
    expect(click).not.toHaveBeenCalled();
    button("Export JSON");
    await waitFor(() => expect(click).toHaveBeenCalled());
    expect((click.mock.contexts[0] as HTMLAnchorElement).download).toBe("mcp-servers.json");
    const text = await new Promise((done) => {
      const r = new FileReader();
      r.onload = () => done(r.result);
      r.readAsText(blob!);
    });
    expect(JSON.parse(text as string)).toEqual(data);
  });
});
