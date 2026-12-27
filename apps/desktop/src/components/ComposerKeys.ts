export type KeyInfo = { key: string; shiftKey: boolean; metaKey: boolean; ctrlKey: boolean; isComposing: boolean };

export const isMac = () => typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.platform);

/** Enter queues, Shift+Enter is a newline, Cmd+Enter (Ctrl+Enter off Mac) steers. */
export function composerKey(e: KeyInfo, mac: boolean): "queue" | "steer" | null {
  if (e.key !== "Enter" || e.shiftKey || e.isComposing) return null;
  return (mac ? e.metaKey : e.ctrlKey) ? "steer" : "queue";
}
