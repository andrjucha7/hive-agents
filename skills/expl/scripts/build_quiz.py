#!/usr/bin/env python3
"""Build a quiz HTML page from a quiz JSON file. Stdlib only.

Usage: build_quiz.py <path/to/NN-slug.json>   -> writes <path/to/NN-slug.html>
Validates the quiz schema (see references/formats.md) before writing.
"""
import json
import os
import sys

TEMPLATE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "assets", "quiz.html")
TYPES = {"mc", "where", "explain", "purpose"}


def validate(q):
    errs = []
    if not q.get("id") or not q.get("title"):
        errs.append("quiz needs id and title")
    seen = set()
    for i, x in enumerate(q.get("questions", [])):
        tag = f"question {i} ({x.get('id')})"
        if x.get("id") in seen or not x.get("id"):
            errs.append(f"{tag}: missing or duplicate id")
        seen.add(x.get("id"))
        if x.get("type") not in TYPES:
            errs.append(f"{tag}: type must be one of {sorted(TYPES)}")
        if not x.get("prompt"):
            errs.append(f"{tag}: missing prompt")
        if x.get("type") == "mc":
            opts = x.get("options") or []
            if len(opts) < 2 or not isinstance(x.get("answer"), int) or not 0 <= x["answer"] < len(opts):
                errs.append(f"{tag}: mc needs >=2 options and a valid answer index")
        if x.get("type") == "where" and not x.get("accept"):
            errs.append(f"{tag}: where needs a non-empty accept list")
        if x.get("type") in ("explain", "purpose") and any(k in x for k in ("answer", "accept", "key_points")):
            errs.append(f"{tag}: open questions must not carry answers (put rubric in .keys/)")
    if not q.get("questions"):
        errs.append("quiz has no questions")
    return errs


def main():
    if len(sys.argv) != 2:
        raise SystemExit(__doc__)
    src = sys.argv[1]
    with open(src) as f:
        quiz = json.load(f)
    errs = validate(quiz)
    if errs:
        raise SystemExit("invalid quiz:\n  " + "\n  ".join(errs))
    with open(TEMPLATE) as f:
        html = f.read()
    # Escape "</" so quiz text can never close the <script> tag.
    data = json.dumps(quiz, ensure_ascii=False).replace("</", "<\\/")
    html = html.replace("__QUIZ_TITLE__", quiz["title"].replace("<", "&lt;")).replace("__QUIZ_DATA__", data)
    out = os.path.splitext(src)[0] + ".html"
    with open(out, "w") as f:
        f.write(html)
    print(out)


if __name__ == "__main__":
    main()
