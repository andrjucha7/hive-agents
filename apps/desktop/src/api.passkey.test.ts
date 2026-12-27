import { afterEach, expect, it, vi } from "vitest";
import { HivedClient } from "./api";

afterEach(() => vi.unstubAllGlobals());

it("sends the signed parts of a passkey login", async () => {
  const bytes = (...b: number[]) => new Uint8Array(b).buffer;
  const get = vi.fn().mockResolvedValue({
    id: "AQ",
    response: { clientDataJSON: bytes(1), authenticatorData: bytes(2), signature: bytes(3) },
  });
  vi.stubGlobal("navigator", { credentials: { get } });
  const fetchMock = vi
    .fn()
    .mockResolvedValueOnce(
      new Response(JSON.stringify({ challenge: "AA", rpId: "box.example", allowCredentials: [] }))
    )
    .mockResolvedValueOnce(new Response(JSON.stringify({ token: "t" })));
  vi.stubGlobal("fetch", fetchMock);

  await new HivedClient("https://box.example").loginPasskey();

  expect(JSON.parse(fetchMock.mock.calls[1][1].body)).toEqual({
    credential_id: "AQ",
    client_data_json: "AQ",
    authenticator_data: "Ag",
    signature: "Aw",
  });
});
