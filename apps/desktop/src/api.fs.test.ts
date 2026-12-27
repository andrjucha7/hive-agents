import { afterEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...a: unknown[]) => invoke(...a) }));

import { HivedClient, HttpError } from "./api";

const g = globalThis as Record<string, unknown>;
afterEach(() => {
  delete g.window;
  vi.unstubAllGlobals();
  invoke.mockReset();
});

function reply(status: number, body: BodyInit, type = "application/json") {
  return vi.fn(async () => new Response(body, { status, headers: { "content-type": type } }));
}

describe("file API", () => {
  it("writes with the expected hash and reports a conflict as HTTP 409", async () => {
    const fetch = reply(409, JSON.stringify({ error: "file changed on disk" }));
    vi.stubGlobal("fetch", fetch);
    const err = await new HivedClient("http://h")
      .fsWrite("s1", false, { path: "a.txt", content: "x", expected_hash: "abc" })
      .catch((e) => e);
    expect(err).toBeInstanceOf(HttpError);
    expect((err as HttpError).status).toBe(409);
    expect(err.message).toBe("file changed on disk");
    const [url, init] = fetch.mock.calls[0] as unknown as [string, RequestInit];
    expect(url).toBe("http://h/api/sessions/s1/fs/write");
    expect(JSON.parse(String(init.body))).toEqual({ path: "a.txt", content: "x", expected_hash: "abc" });
  });

  it("uses the workspace routes for workspaces", async () => {
    const fetch = reply(200, JSON.stringify({ path: "d" }));
    vi.stubGlobal("fetch", fetch);
    await new HivedClient("http://h").fsOp("w1", true, "create", { path: "d", kind: "dir" });
    expect((fetch.mock.calls[0] as unknown as [string])[0]).toBe("http://h/api/workspaces/w1/fs/create");
  });

  it("reads an image as bytes over fetch", async () => {
    vi.stubGlobal("fetch", reply(200, new Uint8Array([137, 80, 78, 71]), "image/png"));
    const blob = await new HivedClient("http://h").fsImage("s1", false, "a b.png");
    expect(blob.type).toBe("image/png");
    expect([...new Uint8Array(await blob.arrayBuffer())]).toEqual([137, 80, 78, 71]);
  });

  it("decodes a base64 image body from the Tauri proxy", async () => {
    g.window = { __TAURI_INTERNALS__: {}, location: { origin: "tauri://localhost" } };
    invoke.mockResolvedValue({ status: 200, body: btoa("\x89PNG"), base64: true });
    const blob = await new HivedClient("http://h").fsImage("s1", false, "x.png");
    expect([...new Uint8Array(await blob.arrayBuffer())]).toEqual([0x89, 80, 78, 71]);
    expect(invoke.mock.calls[0][1]).toMatchObject({
      req: { url: "http://h/api/sessions/s1/fs/read?path=x.png", method: "GET" },
    });
  });

  it("builds an svg image from the text read", async () => {
    vi.stubGlobal("fetch", reply(200, JSON.stringify({ content: "<svg/>", hash: "h", mtime: 1 })));
    const blob = await new HivedClient("http://h").fsImage("s1", false, "i.svg");
    expect(blob.type).toBe("image/svg+xml");
    expect(await blob.text()).toBe("<svg/>");
  });
});
