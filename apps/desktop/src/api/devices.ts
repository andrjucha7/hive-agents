// Sign-in client (M6-R99): the signed-in devices of a machine, and how a sign-in that ended shows.

/** A signed-in device of a machine; the times are Unix seconds. */
export interface Device {
  id: string;
  /** Null until its first use. */
  label: string | null;
  began: number;
  /** Null for a sign-in from before hived noted uses; exact to about an hour. */
  last_used: number | null;
  ends_at: number;
  /** The device that asks. */
  current: boolean;
}

export const SIGN_IN_ENDED = "Your sign-in to this machine has ended.";
export const ACCESS_ENDED = "The Cloudflare Access sign-in has ended. Reload the page to sign in again.";
/** The desktop app has no page of Access to sign in to: it sends a service token. */
export const SERVICE_TOKEN_REFUSED = "Cloudflare Access refused the service token, or it has expired. Check it in Settings > Security, and its end date in Cloudflare.";
export const isAccessError = (text?: string | null) => text === ACCESS_ENDED || text === SERVICE_TOKEN_REFUSED;
/** The app shows its own notice for these, so an error with this text needs none. */
export const hasOwnNotice = (text: string) => {
  const plain = text.replace(/^Error: /, "");
  return plain === SIGN_IN_ENDED || isAccessError(plain);
};

const followers = new Set<(url: string) => void>();
/** Runs `fn` with the address of a machine whose sign-in or Access check just failed. */
export function onSignInEnded(fn: (url: string) => void): () => void {
  followers.add(fn);
  return () => void followers.delete(fn);
}

export function notifySignInEnded(url: string): void {
  followers.forEach((fn) => fn(url));
}

/** The text for a 401 of hived's passkey or Access check, and tells the followers; null for any other reply. */
export function signInEnded(url: string, status: number, error: unknown, desktop = false): string | null {
  if (status !== 401) return null;
  const msg = String(error);
  if (/^(passkey session required|invalid or expired passkey session)$/.test(msg)) {
    notifySignInEnded(url);
    return SIGN_IN_ENDED;
  }
  if (/^(missing Cloudflare Access assertion|Cloudflare Access rejected:)/.test(msg)) {
    notifySignInEnded(url);
    return desktop ? SERVICE_TOKEN_REFUSED : ACCESS_ENDED;
  }
  return null;
}

/**
 * `fetch` in a browser. Without its sign-in, Cloudflare Access redirects to a login page on another
 * host. Followed, that looks like a network fault; hived itself never redirects.
 */
export async function webFetch(url: string, init: RequestInit, baseUrl?: string): Promise<Response> {
  const res = await fetch(url, { ...init, credentials: "include", redirect: "manual" });
  if (res.type === "opaqueredirect") {
    if (baseUrl) notifySignInEnded(baseUrl);
    throw new Error(ACCESS_ENDED);
  }
  return res;
}

/** Why a web page came in place of an answer of hived. */
export function webPageError(status: number, baseUrl?: string): Error {
  if (status >= 500) return new Error(`The machine did not answer (HTTP ${status})`);
  if (status >= 400) return new Error(`Cloudflare refused the request (HTTP ${status})`);
  if (baseUrl) notifySignInEnded(baseUrl);
  return new Error(ACCESS_ENDED);
}

/** Refuses a Tauri proxy redirect or HTML page from Cloudflare Access. */
export function checkProxyAccess(baseUrl: string, status: number, body: string, htmlOnlyDoc = false): void {
  const trimmed = body.trimStart();
  const isHtml = htmlOnlyDoc ? /^<(!doctype|html)\b/i.test(trimmed) : trimmed.startsWith("<");
  if ((status >= 300 && status < 400) || isHtml) {
    if (status >= 500) throw webPageError(status);
    notifySignInEnded(baseUrl);
    throw new Error(SERVICE_TOKEN_REFUSED);
  }
}

export function devicesApi(request: <T>(path: string, init?: RequestInit) => Promise<T>) {
  return {
    list: () => request<{ devices: Device[] }>("/api/auth/devices").then((r) => r.devices),
    signOut: (id: string) => request<void>(`/api/auth/devices/${encodeURIComponent(id)}`, { method: "DELETE" }),
    signOutAll: () => request<void>("/api/auth/devices", { method: "DELETE" }),
  };
}
