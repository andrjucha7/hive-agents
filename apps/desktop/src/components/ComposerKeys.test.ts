import { describe, expect, it } from "vitest";
import { composerKey } from "./ComposerKeys";

const key = (k: Partial<Parameters<typeof composerKey>[0]>) =>
  ({ key: "Enter", shiftKey: false, metaKey: false, ctrlKey: false, isComposing: false, ...k });

describe("composerKey", () => {
  it("queues on Enter and leaves Shift+Enter as a newline", () => {
    expect(composerKey(key({}), false)).toBe("queue");
    expect(composerKey(key({ shiftKey: true }), false)).toBeNull();
    expect(composerKey(key({ key: "a" }), false)).toBeNull();
    expect(composerKey(key({ isComposing: true }), false)).toBeNull();
  });

  it("steers on Cmd+Enter on a Mac and Ctrl+Enter elsewhere", () => {
    expect(composerKey(key({ metaKey: true }), true)).toBe("steer");
    expect(composerKey(key({ ctrlKey: true }), false)).toBe("steer");
    expect(composerKey(key({ ctrlKey: true }), true)).toBe("queue");
    expect(composerKey(key({ metaKey: true }), false)).toBe("queue");
  });
});
