import type { GitDiffPayload } from "../api";
export type FileKind = "image" | "markdown" | "text";

export function fileKind(path: string): FileKind {
  const ext = path.toLowerCase().split(".").pop() ?? "";
  if (["png", "jpg", "jpeg", "gif", "svg", "webp"].includes(ext)) return "image";
  if (["md", "markdown"].includes(ext)) return "markdown";
  return "text";
}

/** The section of a `git diff` output that belongs to `path`. */
export function filePatch(diff: string, path: string, quoted = false): string | undefined {
  const header = quoted ? `diff --git "a/${path}" "b/${path}"\n` : `diff --git a/${path} b/${path}\n`;
  const start = diff.startsWith(header) ? 0 : diff.indexOf(`\n${header}`) + 1;
  if (start === 0 && !diff.startsWith(header)) return undefined;
  const end = diff.indexOf("\ndiff --git ", start + header.length);
  return diff.slice(start, end < 0 ? diff.length : end + 1);
}

/** The patch to show `path` against HEAD: null when git sees no change,
 *  undefined for an untracked file. Throws when the cut-off diff may lack it. */
export function patchFor(d: GitDiffPayload, path: string): string | null | undefined {
  const raw = d.files.find((f) => gitPath(f.path) === path)?.path;
  if (raw === undefined) return null;
  if (raw.includes(" -> ")) throw new Error("This file was renamed: the diff view cannot show it.");
  // git quotes names with special characters in the diff header too; a space alone it quotes only in status.
  const patch = filePatch(d.diff, path) ?? (raw.startsWith('"') ? filePatch(d.diff, raw.slice(1, -1), true) : undefined);
  if (d.truncated && (!patch || d.diff.endsWith(patch))) throw new Error("The diff is too large to show this file.");
  return patch;
}

/** A path as `git status --porcelain` prints it: unquoted, and the new name of a rename. */
export function gitPath(raw: string): string {
  const p = raw.includes(" -> ") ? raw.slice(raw.lastIndexOf(" -> ") + 4) : raw;
  if (!p.startsWith('"')) return p;
  const esc: Record<string, number> = { a: 7, b: 8, t: 9, n: 10, v: 11, f: 12, r: 13 };
  const bytes: number[] = [];
  for (const m of p.slice(1, -1).matchAll(/\\([0-7]{3}|.)|[^\\]+/g)) {
    if (!m[1]) bytes.push(...new TextEncoder().encode(m[0]));
    else bytes.push(/^[0-7]{3}$/.test(m[1]) ? parseInt(m[1], 8) : (esc[m[1]] ?? m[1].charCodeAt(0)));
  }
  return new TextDecoder().decode(new Uint8Array(bytes));
}

/** The HEAD version of a file: undo the patch's hunks on the current content.
 *  No patch means the file is new, so HEAD has nothing. */
export function headContent(current: string, patch: string | undefined): string {
  if (patch === undefined) return "";
  const now = current.split("\n");
  const old: string[] = [];
  let [i, oldNoEol, newNoEol] = [0, false, false];
  const lines = patch.split("\n");
  for (let k = 0; k < lines.length; k++) {
    const m = /^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@/.exec(lines[k]);
    if (!m) continue;
    const start = m[2] === "0" ? Number(m[1]) : Number(m[1]) - 1;
    while (i < start) old.push(now[i++]);
    for (k++; k < lines.length && !lines[k].startsWith("@@"); k++) {
      const [tag, text] = [lines[k][0], lines[k].slice(1)];
      if (tag === " ") (old.push(text), i++);
      else if (tag === "-") old.push(text);
      else if (tag === "+") i++;
      // "\ No newline at end of file" belongs to the line before it.
      else if (tag === "\\") [oldNoEol, newNoEol] = [oldNoEol || lines[k - 1][0] !== "+", newNoEol || lines[k - 1][0] !== "-"];
    }
    k--;
  }
  while (i < now.length) old.push(now[i++]);
  const head = old.join("\n");
  if (oldNoEol === newNoEol || !old.length) return head;
  return oldNoEol ? head.replace(/\n$/, "") : `${head}\n`;
}
