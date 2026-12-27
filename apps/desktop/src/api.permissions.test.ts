import { afterEach, describe, expect, it, vi } from "vitest";
import { HivedClient } from "./api";

afterEach(() => vi.unstubAllGlobals());

describe("permissions API", () => {
  it("calls the rule and grant routes", async () => {
    const fetch = vi.fn(async () => new Response("{}", { status: 200 }));
    vi.stubGlobal("fetch", fetch);
    const c = new HivedClient("http://h");
    await c.getPermissions("machine", "kvm 8");
    await c.putPermission("project", "hive", "shell", "deny");
    await c.putPermission("global", "", "web", null);
    await c.listGrants();
    await c.revokeGrant("g/1");
    expect(fetch.mock.calls.map((call) => {
      const [url, init] = call as unknown as [string, RequestInit];
      return [init.method ?? "GET", url.replace("http://h", ""), init.body ? JSON.parse(String(init.body)) : undefined];
    })).toEqual([
      ["GET", "/api/permissions?scope=machine&scope_id=kvm%208", undefined],
      ["PUT", "/api/permissions", { scope: "project", scope_id: "hive", category: "shell", value: "deny" }],
      ["PUT", "/api/permissions", { scope: "global", scope_id: "", category: "web", value: null }],
      ["GET", "/api/permissions/grants", undefined],
      ["DELETE", "/api/permissions/grants/g%2F1", undefined],
    ]);
  });
});

describe("permission mode API", () => {
  it("reads the CLI modes and a session's effective rules", async () => {
    const fetch = vi.fn(async () => new Response("{}", { status: 200 }));
    vi.stubGlobal("fetch", fetch);
    const c = new HivedClient("http://h");
    await c.getCliPermissions();
    await c.getSessionPermissions("s/1");
    expect(fetch.mock.calls.map((call) => (call as unknown as [string])[0].replace("http://h", ""))).toEqual([
      "/api/clis/permissions",
      "/api/sessions/s%2F1/permissions",
    ]);
  });

  it("sends the permission mode with a prompt", async () => {
    const fetch = vi.fn(async () => new Response("{}", { status: 200 }));
    vi.stubGlobal("fetch", fetch);
    await new HivedClient("http://h").sendPrompt("s1", { prompt: "hi", permission_mode: "plan" });
    const [, init] = fetch.mock.calls[0] as unknown as [string, RequestInit];
    expect(JSON.parse(String(init.body))).toEqual({ prompt: "hi", permission_mode: "plan" });
  });
});
