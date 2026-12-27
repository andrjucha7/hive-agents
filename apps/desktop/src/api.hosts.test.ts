// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DEFAULT_HOSTS, HostConfig, loadHosts } from "./api";

const ORIGIN = "https://hive-p1.hosts.example";

function setOrigin(origin: string) {
  vi.stubGlobal("location", new URL(origin + "/"));
}

describe("loadHosts and the page's own origin", () => {
  beforeEach(() => {
    localStorage.clear();
    setOrigin(ORIGIN);
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
    localStorage.clear();
  });

  it("adds the page's origin first when the list does not have it", () => {
    const hosts = loadHosts();
    expect(hosts[0]).toEqual({ id: ORIGIN, label: "hive-p1.hosts.example", url: ORIGIN });
    expect(hosts.slice(1)).toEqual(DEFAULT_HOSTS);
  });

  it("does not write the added host to localStorage", () => {
    loadHosts();
    expect(localStorage.getItem("hive.hosts.v2")).toBeNull();
  });

  it("leaves a saved list that already has the origin unchanged", () => {
    const saved: HostConfig[] = [
      { id: "kvm8", label: "kvm8", url: "https://kvm8.hosts.example" },
      { id: "p1", label: "preview", url: ORIGIN + "/" },
    ];
    localStorage.setItem("hive.hosts.v2", JSON.stringify(saved));
    expect(loadHosts()).toEqual(saved);
  });

  it("adds nothing in the Tauri desktop app", () => {
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    expect(loadHosts()).toEqual(DEFAULT_HOSTS);
  });

  it("adds nothing on a non-http origin", () => {
    setOrigin("tauri://localhost");
    expect(loadHosts()).toEqual(DEFAULT_HOSTS);
  });
});
