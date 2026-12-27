---
name: expl
description: Turn the current project (code repo, infra/config folder, docs) into a self-paced course: short Markdown lessons grounded in the real files, plus HTML quizzes served locally, graded by Claude, with progress, weak spots and spaced review tracked across sessions in .expl/. Use when the user runs /expl (with optional path or subcommand next/check/status/ask), or asks to learn, understand, be onboarded to, be walked through, or be quizzed/tested on the project or a part of it — e.g. "teach me how this repo works", "quiz me on this codebase", "I inherited this project, help me get it". Not for explaining a single diff/PR or answering one quick question about the code.
argument-hint: "[path] | next | check | status | ask <question>"
---

# /expl — learn a project by working through it

The user wants to *understand and retain* how a project works, not just get an answer. You act as a course author and examiner: you read the project, write short lessons that point at the real files, quiz the user, grade honestly, and adapt what comes next to what they got wrong.

Everything lives in `.expl/` at the project root (the git root if there is one, otherwise the current directory). Formats for every file are in [references/formats.md](references/formats.md) — read it before writing any `.expl/` file for the first time in a session.

```
.expl/
├── progress.json        # learner profile, curriculum state, scores, weak spots
├── curriculum.md        # human-readable outline with ✅/⏳ marks
├── notes.md             # /expl ask Q&A log
├── lessons/NN-slug.md   # lesson text (the user reads these)
├── quizzes/NN-slug.json # quiz source (you write this)
├── quizzes/NN-slug.html # built quiz page (script generates it)
├── answers/NN-slug.json # submitted answers (server writes this)
├── .keys/NN-slug.json   # rubric for open questions (never served)
└── server.json          # running quiz server port/pid
```

Scripts (in this skill's `scripts/` dir, Python 3 stdlib only):
- `build_quiz.py <quiz.json>` → writes the matching `.html` next to it.
- `quiz_server.py start|stop|status --root <project>/.expl` → local server on 127.0.0.1 that serves quizzes and saves submissions to `answers/`. `start` is idempotent and prints the base URL.

## Dispatch on the argument

| Argument | Action |
|---|---|
| none or a path | **Start / resume** |
| `next` | **Next lesson** |
| `check` | **Check answers** |
| `status` | **Status** |
| `ask <question>` | **Ask** |

There is one course per project. If `.expl/progress.json` exists and the user passes a path outside the stored focus, ask: add lessons on that path to the existing curriculum, or start fresh (move the old `.expl/` contents to `.expl/archive/<date>/` first). Never silently overwrite progress — it's the user's learning history.

---

## Start / resume

**If `.expl/progress.json` exists → resume:** start the quiz server, print a 3-line status (current lesson, last score, top weak spots), check for unchecked answers in `answers/` (if any, offer to run check), otherwise point at the current lesson + quiz link. Done.

**Otherwise → new course:**

1. **Calibrate (2–3 questions, one message).** Ask: experience with this stack/domain (none / some / comfortable), goal (maintain it / contribute features / just understand it / interview or review prep), and optionally anything they already know about the project. Wait for answers. This matters because a "just understand it" learner needs the *why* and the data flow; a "contribute" learner needs where-things-live and conventions.

2. **Survey the project.** Read README/docs, manifest files (package.json, pyproject, go.mod, compose files…), entry points, directory layout, and skim the central modules. For large repos, dispatch an Explore subagent to map it rather than reading everything yourself. Respect the focus path if given. You are building a mental model you will teach from, so note: what the project does, the main moving parts, how a request/job/data flows through them, and what's surprising or non-obvious.

3. **Write the curriculum.** Order:
   - Lesson 1 is always the **big-picture map**: what it does, the parts, one Mermaid diagram.
   - Then **module lessons** in dependency order (foundations before things that use them).
   - After every 2–3 module lessons, a **trace lesson**: follow one real flow end-to-end through the files already covered ("what happens when a user logs in").
   - Each lesson = one concept, ~5 min reading. A typical project is 6–15 lessons; split rather than cram.
   Save `progress.json` and `curriculum.md`. Add `.expl/` to `.gitignore` (create it if missing; skip if not a git repo) — the course is personal study material and shouldn't pollute the repo.

4. **Generate lesson 1 + quiz** (see *Writing a lesson* and *Writing a quiz*), build the HTML, start the server, and tell the user: the curriculum in brief, the lesson path, and the quiz URL. Mention the loop: read → take quiz → `/expl check` → `/expl next`.

## Next lesson

1. If the latest lesson has submitted-but-unchecked answers, run **check** first — the next lesson should adapt to those results.
2. If the latest lesson has no answers at all, say so and ask if they want to skip it (mark `skipped`) or go back to it.
3. Pick the next `todo` lesson — unless the user named a topic ("teach me X next"), in which case insert or reorder in the curriculum.
4. Adapt: if the last scores were low (<60%), slow down — smaller scope, more concrete walkthrough, and re-explain the missed concept briefly in the opening. If high (>85%) twice in a row, raise difficulty — fewer recall questions, more "explain why" and "where would you change".
5. Write lesson + quiz, include spaced review (below), build, ensure server is running, give the link.

## Check answers

1. Find answer files in `answers/` whose lesson is not yet `checked` in progress.json. If none, tell the user which quiz is open and give the URL. If the server wasn't usable and they paste answers instead, parse those.
2. Closed questions (`mc`, `where`): the page already scored them; re-verify against the quiz JSON (for `where`, accept reasonable equivalents — a different but correct file/function counts; note it).
3. Open questions (`explain`, `purpose`): grade against `.keys/NN-slug.json`. Score each 0, 0.5 or 1. Be honest — a vague answer that names the right file but misses the mechanism is 0.5, not 1. Inflated grades destroy the point of testing.
4. Append a `## Feedback` section to the lesson `.md`: per question, the score, what was right, what was missing, and a pointer to the exact file/lines that show the correct answer. Keep it encouraging but specific.
5. Update progress.json: lesson score, status `checked`, and weak spots — add a weak spot for each concept scored < 1, increment `misses` if it exists; when a review question on a weak spot is answered correctly, increment `hits` and drop it after 2 hits.
6. Report in chat: score, the 1–2 key misconceptions, and "run `/expl next` when ready".

## Status

Print the curriculum with ✅ checked / 📝 answered-not-checked / ⏳ current / ▫️ todo / ⏭ skipped, score per lesson, overall average, top weak spots, and the current quiz URL (start the server if needed). Also refresh `curriculum.md`.

## Ask

Answer the question grounded in the actual files (cite `path:line`). Append Q + concise answer to `.expl/notes.md` with the date. If the question exposes a gap the curriculum doesn't cover, offer to add a lesson for it.

---

## Writing a lesson

The lesson is something the user reads on their own, so it must stand alone and stay short (~5 minutes, roughly 400–800 words plus code excerpts).

- **Ground everything in real files.** Reference `path/to/file.ext:LINE` and quote short excerpts (≤15 lines) of the actual code — never invented or "simplified" pseudo-code presented as the project's. The user should be able to open the file and see the same thing.
- **Lead with why**, then what, then how: what problem this part solves, what it is, how it works.
- Use one Mermaid diagram when there's a structure or flow to show; skip it when there isn't.
- Explain jargon the first time it appears, at the user's calibrated level.
- End with **Key takeaways** (3–5 bullets) and a **Quiz** line with the URL.
- Mention non-obvious things: gotchas, implicit conventions, why something is done a surprising way. These are what make someone actually competent in a codebase.

## Writing a quiz

4–6 questions per lesson, plus 1–2 spaced-review questions when weak spots exist (placed first, flagged `review_of`). Mix the types:

- `mc` — multiple choice, one correct option, 3–4 plausible distractors drawn from real misconceptions (not joke options).
- `explain` — "Explain in your own words…" (open, Claude-graded).
- `purpose` — "What does this part of the project do / why does it exist?" with a file, function or snippet shown (open, Claude-graded).
- `where` — "Where would you change X?" — user types a file path or function name; `accept` lists correct answers (instant feedback, re-verified at check).

Aim for questions that test understanding over recall: "why does X go through Y" beats "what is the name of Y". Put open-question rubrics (key points that must appear) in `.keys/NN-slug.json`, never in the quiz JSON — the quiz JSON is embedded in the page the user sees.

Then run `python3 <skill-dir>/scripts/build_quiz.py .expl/quizzes/NN-slug.json`.

## Quiz server

Run `python3 <skill-dir>/scripts/quiz_server.py start --root <project>/.expl`. It prints the base URL; the quiz is at `<base>/quizzes/NN-slug.html`. Open it for the user with `open <url>` on macOS. If the server can't start, give the user the file path of the HTML instead — the page has a **Copy answers** button they can paste back into `/expl check`.
