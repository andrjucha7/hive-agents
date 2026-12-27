import { afterEach, expect, it, vi } from "vitest";
import { HivedClient, type McpServerInput } from "./api";

afterEach(() => vi.unstubAllGlobals());

it("calls the MCP routes", async () => {
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {}, removeItem: () => {} });
  const fetch = vi.fn(async (_url: string, _init?: RequestInit) => new Response("{}", { status: 200 }));
  vi.stubGlobal("fetch", fetch);
  const c = new HivedClient("http://k");
  const input = { name: "a" } as McpServerInput;
  await c.listMcpServers();
  await c.createMcpServer(input);
  await c.updateMcpServer("i/d", input);
  await c.putMcpSecrets("id", { TOKEN: null });
  await c.deleteMcpServer("id");
  await c.getMcpTools("id");
  await c.putMcpToolRule("id", "a/b", "deny");
  await c.testMcpServer("id");
  await c.getMcpLogs("id", 200);
  await c.exportMcp();
  await c.importMcp({ mcpServers: {} });
  expect(fetch.mock.calls.map(([url, init]) => [init?.method ?? "GET", url.replace("http://k/api/mcp", ""), init?.body])).toEqual([
    ["GET", "/servers", undefined],
    ["POST", "/servers", '{"name":"a"}'],
    ["PUT", "/servers/i%2Fd", '{"name":"a"}'],
    ["PUT", "/servers/id/secrets", '{"TOKEN":null}'],
    ["DELETE", "/servers/id", undefined],
    ["GET", "/servers/id/tools", undefined],
    ["PUT", "/servers/id/tools/a%2Fb", '{"value":"deny"}'],
    ["POST", "/servers/id/test", undefined],
    ["GET", "/servers/id/logs?limit=200", undefined],
    ["GET", "/export", undefined],
    ["POST", "/import", '{"mcpServers":{}}'],
  ]);
});
