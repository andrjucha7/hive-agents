# .expl/ file formats

Lesson ids are `NN-slug` (zero-padded number + kebab-case topic), e.g. `03-request-routing`. The same id names the lesson `.md`, quiz `.json`/`.html`, answers file and key file.

## progress.json

```json
{
  "version": 1,
  "project": "rakazo",
  "root": "/abs/path/to/project",
  "focus": ".",                       
  "created": "2026-11-13",
  "learner": {
    "experience": "some",             
    "goal": "contribute",             
    "notes": "knows Docker well, new to FastAPI"
  },
  "curriculum": [
    {
      "id": "01-big-picture",
      "title": "The big picture",
      "kind": "map",                  
      "files": ["README.md", "docker-compose.yml"],
      "status": "checked",            
      "score": 0.8,                   
      "checked_at": "2026-11-13"
    },
    { "id": "02-config-loading", "title": "How config is loaded", "kind": "module", "files": ["app/config.py"], "status": "todo" }
  ],
  "weak_spots": [
    { "topic": "why settings are cached with lru_cache", "lesson": "02-config-loading", "misses": 1, "hits": 0, "last_seen": "2026-11-13" }
  ]
}
```

- `focus`: path the course is scoped to, relative to root.
- `experience`: `none` | `some` | `comfortable`. `goal`: `maintain` | `contribute` | `understand` | `review`.
- `kind`: `map` | `module` | `trace`.
- `status`: `todo` → `generated` → `answered` → `checked`, or `skipped`.
- `score`: fraction 0–1 over all questions (review questions included).

## curriculum.md

```markdown
# Course: <project> (<focus>)
Goal: contribute · Level: some · Avg score: 78%

1. ✅ The big picture — 80%
2. ⏳ How config is loaded
3. ▫️ Database layer
4. ▫️ Trace: a signup request end-to-end
```

## lessons/NN-slug.md

```markdown
# Lesson 3 — Request routing
> ~5 min · Files: `app/main.py`, `app/routes/` · Kind: module

## Why this exists
...
## How it works
... `app/main.py:42` ...
```python
# app/main.py:40-48
<verbatim excerpt>
```
```mermaid
flowchart LR ...
```
## Key takeaways
- ...
## Quiz
Open <http://127.0.0.1:8765/quizzes/03-request-routing.html>, then run `/expl check`.
```

`/expl check` appends `## Feedback` (score + per-question notes with file:line pointers).

## quizzes/NN-slug.json  (embedded in the page — no open-question answers here!)

```json
{
  "id": "03-request-routing",
  "title": "Request routing",
  "questions": [
    {
      "id": "r1", "type": "mc", "review_of": "why settings are cached with lru_cache",
      "prompt": "Why is get_settings() wrapped in lru_cache?",
      "options": ["To avoid re-reading env vars on every request", "Because FastAPI requires it", "To make settings mutable"],
      "answer": 0,
      "explanation": "Settings are parsed once; see app/config.py:18."
    },
    {
      "id": "q1", "type": "purpose",
      "prompt": "What does this middleware do, and why is it registered before the router?",
      "code": "# app/main.py:30-36\n<verbatim excerpt>",
      "lang": "python"
    },
    {
      "id": "q2", "type": "where",
      "prompt": "You need to add a new /health endpoint. Which file would you change?",
      "accept": ["app/routes/system.py", "routes/system.py", "system.py"],
      "explanation": "System endpoints live in app/routes/system.py."
    },
    { "id": "q3", "type": "explain", "prompt": "In your own words: how does a request reach a route handler?" }
  ]
}
```

- `type`: `mc` | `where` (closed, page gives instant feedback) · `explain` | `purpose` (open, Claude-graded).
- `code` + `lang` optional on any question; shown as a code block.
- `where.accept`: matched case-insensitively; an answer matches if it equals or ends with an accepted entry.
- `review_of`: optional; marks a spaced-review question and names the weak-spot topic.

## .keys/NN-slug.json  (rubric for open questions, never served)

```json
{
  "q1": { "key_points": ["adds request id header", "must run before routing so handlers see it"], "reference": "app/main.py:30-36" },
  "q3": { "key_points": ["uvicorn → FastAPI app", "router include_router prefixes", "dependency injection runs first"], "reference": "app/main.py, app/routes/__init__.py" }
}
```

Score: 1 = all key points with correct mechanism; 0.5 = partially / right area but vague; 0 = wrong or missing.

## answers/NN-slug.json  (written by the server)

```json
{
  "id": "03-request-routing",
  "submitted_at": "2026-11-13T14:02:11",
  "answers": {
    "r1": { "value": 0, "correct": true },
    "q1": { "value": "It adds ..." },
    "q2": { "value": "app/routes/system.py", "correct": true },
    "q3": { "value": "..." }
  }
}
```

`correct: true/false` (closed questions only) is the page's instant verdict for closed questions. A re-submission overwrites the file; grade the latest.

## notes.md

```markdown
## 2026-11-13 — Why is Redis used here?
Short answer citing `path:line`.
```
