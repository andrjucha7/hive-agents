import { describe, expect, it } from "vitest";
import { fileKind, filePatch, gitPath, headContent, patchFor } from "./EditorModel";

describe("fileKind", () => {
  it("sends images to the image preview, markdown to the previewable editor", () => {
    for (const f of ["a.png", "b/c.JPG", "d.jpeg", "e.gif", "f.svg", "g.webp"]) {
      expect(fileKind(f)).toBe("image");
    }
    expect(fileKind("README.md")).toBe("markdown");
    expect(fileKind("notes.markdown")).toBe("markdown");
    expect(fileKind("src/main.rs")).toBe("text");
    expect(fileKind("Makefile")).toBe("text");
  });
});

const DIFF = `diff --git a/other.txt b/other.txt
index 1..2 100644
--- a/other.txt
+++ b/other.txt
@@ -1 +1 @@
-x
+y
diff --git a/src/a.txt b/src/a.txt
index 3..4 100644
--- a/src/a.txt
+++ b/src/a.txt
@@ -1,3 +1,3 @@
 one
-two
+TWO
 three
@@ -6,2 +6,3 @@
 six
 seven
+eight
`;

describe("headContent", () => {
  it("picks the file's section of a unified diff", () => {
    const patch = filePatch(DIFF, "src/a.txt");
    expect(patch).toContain("+TWO");
    expect(patch).not.toContain("+y");
    expect(filePatch(DIFF, "missing.txt")).toBeUndefined();
  });

  it("rebuilds the HEAD version by undoing the hunks", () => {
    const now = "one\nTWO\nthree\nfour\nfive\nsix\nseven\neight\n";
    expect(headContent(now, filePatch(DIFF, "src/a.txt"))).toBe(
      "one\ntwo\nthree\nfour\nfive\nsix\nseven\n",
    );
  });

  it("keeps the end-of-file newline of HEAD when the change adds or removes it", () => {
    const added = "@@ -1,2 +1,2 @@\n a\n-b\n\\ No newline at end of file\n+b\n";
    expect(headContent("a\nb\n", added)).toBe("a\nb");
    const removed = "@@ -1,2 +1,2 @@\n a\n-b\n+b\n\\ No newline at end of file\n";
    expect(headContent("a\nb", removed)).toBe("a\nb\n");
    const neither = "@@ -1,2 +1,2 @@\n a\n-b\n\\ No newline at end of file\n+c\n\\ No newline at end of file\n";
    expect(headContent("a\nc", neither)).toBe("a\nb");
    expect(headContent("x", "@@ -0,0 +1 @@\n+x\n\\ No newline at end of file\n")).toBe("");
  });

  it("treats a file with no patch (untracked) as new: HEAD is empty", () => {
    expect(headContent("hello\n", undefined)).toBe("");
  });
});

describe("patchFor", () => {
  const payload = (files: string[], diff: string, truncated = false) => ({
    path: "/w", branch: "main", head: "abc", diff, truncated,
    files: files.map((path) => ({ path, status: "M", added: 1, deleted: 1 })),
  });
  it("is null for a file without changes and undefined for an untracked file", () => {
    expect(patchFor(payload(["other.txt"], DIFF), "a.txt")).toBeNull();
    expect(patchFor(payload(["new.txt"], ""), "new.txt")).toBeUndefined();
    expect(patchFor(payload(["other.txt"], DIFF), "other.txt")).toContain("@@ -1 +1 @@");
  });
  it("reads quoted and renamed paths from git status", () => {
    expect(gitPath('"my file.txt"')).toBe("my file.txt");
    expect(gitPath('"caf\\303\\251 \\"q\\".txt"')).toBe('café "q".txt');
    expect(gitPath("old.txt -> new.txt")).toBe("new.txt");
    expect(gitPath("src/a.ts")).toBe("src/a.ts");
  });
  it("finds the patch of a file git quotes, and refuses a renamed file", () => {
    const diff = 'diff --git "a/caf\\303\\251.txt" "b/caf\\303\\251.txt"\n@@ -1 +1 @@\n-x\n+y\n';
    expect(patchFor(payload(['"caf\\303\\251.txt"'], diff), "café.txt")).toContain("+y");
    const spaced = "diff --git a/my file.txt b/my file.txt\n@@ -1 +1 @@\n-x\n+y\n";
    expect(patchFor(payload(['"my file.txt"'], spaced), "my file.txt")).toContain("+y");
    expect(() => patchFor(payload(["old.txt -> new.txt"], "diff --git a/old.txt b/new.txt\n"), "new.txt")).toThrow(/renamed/);
  });
  it("refuses a patch that the truncated diff may have cut", () => {
    expect(patchFor(payload(["other.txt"], DIFF, true), "other.txt")).toContain("+y");
    expect(() => patchFor(payload(["src/a.txt"], DIFF, true), "src/a.txt")).toThrow(/too large/);
    expect(() => patchFor(payload(["other.txt", "gone.txt"], DIFF, true), "gone.txt")).toThrow(/too large/);
  });
});
