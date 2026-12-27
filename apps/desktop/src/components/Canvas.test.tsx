import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { ProviderLogo, ProviderPicker, SessionMark, Thread } from "./Canvas";
import { SessionTree, sessionKey } from "./SessionTree";
import type { HostSessionRef } from "../api";

it("keeps same-named sessions on separate hosts distinct and shows the running CLI", () => {
  const items = ["east", "west"].map(
    (hostId) =>
      ({
        hostId,
        hostLabel: hostId,
        hostUrl: "",
        session: {
          project: "orbit",
          id: "1",
          role: "chat",
          slice: null,
          status: "idle",
          container: "",
          worktree: "/orbit",
          stop_reason: null,
          restart_count: 0,
          created_at: 0,
          updated_at: 0,
          cli: "claude",
          model: null,
          effort: null,
          native_session_id: null,
          last_activity_at: 0,
        },
      }) satisfies HostSessionRef,
  );
  const html = renderToStaticMarkup(
    <SessionTree
      items={items}
      selected={sessionKey("west", "1")}
      open={() => {}}
      provider={() => "claude"}
      activity={(i) =>
        i.hostId === "east" ? { state: "working", cli: "agy" } : { state: "finished", cli: null }
      }
    />,
  );
  expect(html).toMatch(
    /east · .*aria-current="false".*Antigravity.*Working.*west · .*aria-current="true".*Claude Code.*Finished/,
  );
});

it("names the CLI that wrote each answer for a screen reader only, also after a switch", () => {
  const messages = ["claude", "codex", "pi", "agy"].map((cli, id) => ({
    id, session_id: "a", turn: id, role: "assistant", kind: "assistant", content: "OK", meta: { cli }, ts: 10,
  }));
  const html = renderToStaticMarkup(<Thread messages={messages} cli="pi" />);
  expect([...html.matchAll(/<span class="sr-only[^"]*">([^<,]+), \d/g)].map((m) => m[1])).toEqual([
    "Claude Code", "Codex", "Pi", "Antigravity",
  ]);
  expect(html).not.toMatch(/<img|<header/);
});

it("distinguishes work, a successful turn, a failed turn and an empty idle session", () => {
  const mark = (state: "working" | "finished" | "error" | "ready") =>
    renderToStaticMarkup(<SessionMark status="idle" state={state} />);
  expect(mark("working")).toContain('aria-label="Working"');
  expect(mark("finished")).toContain('aria-label="Finished"');
  expect(mark("error")).toContain('aria-label="Failed"');
  expect(mark("ready")).not.toContain("Finished");
});

it("shows the reply being written after the stored messages, marked busy", () => {
  const messages = [
    { id: 1, session_id: "a", turn: 1, role: "user", kind: "user", content: "hi", meta: { cli: "codex" }, ts: 10 },
  ];
  const html = renderToStaticMarkup(
    <Thread messages={messages} cli="claude" streaming={{ turn: 1, text: "Hello so far" }} />,
  );
  expect(html).toMatch(/hi.*aria-busy="true".*Codex.*Hello so far/);
  expect(renderToStaticMarkup(<Thread messages={messages} cli="claude" />)).not.toContain("aria-busy");
});

it("marks a stopped reply as Stopped, not as failed", () => {
  const msg = (id: number, kind: string, meta: Record<string, unknown> | null) =>
    ({ id, session_id: "s", turn: id, role: "assistant", kind, content: `m${id}`, meta, ts: 0 });
  const html = renderToStaticMarkup(
    <Thread cli="claude" messages={[msg(1, "assistant", { status: "stopped" }), msg(2, "error", null), msg(3, "assistant", null)]} />,
  );
  expect(html.match(/Stopped/g)?.length).toBe(1);
  expect(html).toMatch(/Stopped<\/span>.*m1/);
  expect(html).toMatch(/data-accent-color="red"[^>]*>m2/);
});

it("notes under a user message what its CLI did not enforce", () => {
  const user = (id: number, meta: Record<string, unknown>) =>
    ({ id, session_id: "s", turn: id, role: "user", kind: "user", content: `u${id}`, meta, ts: 0 });
  const html = renderToStaticMarkup(
    <Thread cli="codex" messages={[user(1, { cli: "codex", unsupported: ["ask"] }), user(2, { cli: "claude", unsupported: [] })]} />,
  );
  expect(html.match(/not enforced/g)?.length).toBe(1);
  expect(html).toMatch(/u1<\/div><span class="canvas-unsupported">Ask: not enforced by codex/);
});

const message = (id: number, role: string, kind: string, content: string, meta: Record<string, unknown> | null = null) =>
  ({ id, session_id: "s", turn: id, role, kind, content, meta, ts: 0 });

it("draws messages as plain articles, the user's on the right", () => {
  const html = renderToStaticMarkup(
    <Thread cli="claude" messages={[message(1, "user", "user", "ask"), message(2, "assistant", "assistant", "answer")]} />,
  );
  expect(html.match(/<article/g)).toHaveLength(2);
  expect(html).not.toContain("rt-Card");
  expect(html).toMatch(/<article[^>]*style="margin-left:auto;max-width:85%;width:fit-content"[^>]*>.*ask<\/div>/);
  expect(html.match(/margin-left:auto/g)).toHaveLength(1);
  expect(html).toMatch(/rt-Text[^>]*>answer<\/div>/);
});

it("names the Director as the author of its line and of the answer it sent", () => {
  const html = renderToStaticMarkup(
    <Thread cli="codex" messages={[message(1, "user", "user", "ask", { prompt_id: 6 }), message(2, "assistant", "assistant", "Run them?"),
      message(3, "director", "director_answer", "Director answered from the learning “x”.", { prompt_id: 7 }), message(4, "user", "user", "Yes", { prompt_id: 7 })]} />,
  );
  expect([...html.matchAll(/sr-only[^"]*">([^<,]*),/g)].map((m) => m[1])).toEqual(["You", "Codex", "Director", "Director"]);
  expect(html).toContain("Director answered from the learning “x”.");
});

it("says who wrote a message and when, and shows the time only with the pointer, the focus or on touch", () => {
  const html = renderToStaticMarkup(
    <Thread cli="codex" fork={() => {}} messages={[message(1, "user", "user", "ask"), message(2, "assistant", "assistant", "answer"), message(3, "assistant", "error", "failed")]} />,
  );
  const time = new Date(0).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  expect([...html.matchAll(/sr-only[^"]*">([^<]*)</g)].map((m) => m[1])).toEqual([`You, ${time}`, `Codex, ${time}`, `Codex, ${time}`]);
  const rows = html.match(/<div[^>]*opacity-0[^>]*>/g) ?? [];
  expect(rows).toHaveLength(3);
  // Out of the flow, below the text: it moves and covers nothing.
  for (const c of ["absolute", "top-full", "group-hover/message:opacity-100", "group-focus-within/message:opacity-100", "[@media(hover:none)]:opacity-100"])
    for (const row of rows) expect(row).toContain(c);
  expect(html.match(/<time aria-hidden="true"/g)).toHaveLength(3);
});

it("keeps the chat font without the card that set it", () => {
  const html = renderToStaticMarkup(<Thread cli="claude" messages={[message(1, "user", "user", "ask"), message(2, "assistant", "assistant", "answer")]} streaming={{ turn: 3, text: "so far" }} />);
  expect(html.match(/<article[^>]*font-\(family-name:--default-font-family\)/g)).toHaveLength(3);
});

it("puts the text on the line of the message box", () => {
  // The box is min(100% - 32px, 710px) wide: 16px on each side.
  const html = renderToStaticMarkup(<Thread cli="claude" messages={[message(1, "assistant", "assistant", "answer")]} />);
  expect(html).toMatch(/^<div style="[^"]*--max-width:742px[^"]*" class="[^"]*rt-r-px-4/);
  // Centred in the pane, not in what a scrollbar leaves of it.
  expect(html).toMatch(/^<div style="[^"]*--ml:max\(0px, \(100cqw - 742px\) \/ 2\)/);
});

it("shows a command block in Radix Code inside a scroll area", () => {
  const html = renderToStaticMarkup(
    <Thread cli="claude" messages={[message(1, "assistant", "command", "out", { command: "ls", exit_code: 0 })]} />,
  );
  expect(html).toContain('aria-label="Command: ls"');
  expect(html).toMatch(/rt-Code[^>]*>\$ ls</);
  expect(html).toMatch(/rt-ScrollAreaRoot.*out/);
  expect(html).not.toContain("canvas-command");
});

it("wraps a running command header so narrow panes keep the command and Stop visible", () => {
  const html = renderToStaticMarkup(
    <Thread
      cli="claude"
      messages={[]}
      commands={[{ id: "r1", session_id: "s", snippet_id: "sn", command: "sleep 120 && echo done", started_at: Math.floor(Date.now() / 1000) }]}
      stopCommand={async () => {}}
    />,
  );
  expect(html).toContain('aria-label="Running command: sleep 120 &amp;&amp; echo done"');
  expect(html).toMatch(/<header[^>]*rt-r-fw-wrap/);
  expect(html).toMatch(/<header[^>]*rt-r-ai-center/);
  expect(html).toContain("Stop");
});

it("folds tool details in a collapsible Radix Box", () => {
  const html = renderToStaticMarkup(
    <Thread cli="claude" messages={[message(1, "assistant", "tool_use", "Read file", { path: "a" })]} />,
  );
  expect(html).toMatch(/<details class="rt-Box[^"]*"><summary/);
  expect(html).toMatch(/rt-ScrollAreaRoot.*Read file/);
});

it("draws the reply being written as plain busy text", () => {
  const html = renderToStaticMarkup(<Thread cli="codex" messages={[]} streaming={{ turn: 1, text: "so far" }} />);
  expect(html).toMatch(/<article[^>]*aria-busy="true"/);
  expect(html).toMatch(/rt-Text[^>]*>so far<\/div>/);
  expect(html).not.toMatch(/rt-Card|<img|<header|aria-label="Working"/);
});

it("shows that the agent works until its answer has text, without saying which CLI", () => {
  const html = (over: object) => renderToStaticMarkup(<Thread cli="codex" messages={[message(1, "user", "user", "ask")]} {...over} />);
  for (const streaming of [undefined, { turn: 1, text: "\n" }]) {
    const row = html({ working: true, streaming }).split("ask</div>")[1];
    // As high as a line of text, in the place where the answer starts.
    expect(row).toMatch(/<article aria-busy="true"[^>]*><div class="[^"]*h-\(--line-height-2\)[^"]*"><svg[^>]*aria-label="Working"/);
    expect(row).not.toMatch(/absolute top-full[^>]*><svg|Codex|<img/);
    expect(html({ streaming })).not.toContain("Working");
  }
  expect(html({ working: true, streaming: { turn: 1, text: "so far" }, messages: [] })).toContain("so far");
  // Opened during a tool step after some text: nothing moves, so the row shows.
  const step = html({ working: true, streaming: { turn: 1, text: "so far" }, messages: [message(1, "assistant", "tool_use", "Read")] });
  expect(step).toMatch(/so far<\/div><div class="[^"]*absolute top-full[^"]*"><svg[^>]*aria-label="Working"/);
  // The reply is stored a moment before the queue says the turn has ended.
  for (const kind of ["assistant", "error", "handoff"])
    expect(html({ working: true, messages: [message(1, "assistant", kind, "done")] })).not.toContain("Working");
});

it("picks the provider with the Radix Themes Select and keeps its label", () => {
  const html = renderToStaticMarkup(<ProviderPicker value="codex" onChange={() => {}} />);
  expect(html).toMatch(/<button[^>]*aria-label="Provider"/);
  expect(html).toContain("rt-SelectTrigger");
  expect(html).not.toContain("rt-variant-ghost");
  expect(html).toContain("Codex");
  expect(html).not.toMatch(/provider-trigger|provider-menu/);
});

it("styles the finished mark and provider logo without legacy canvas.css classes", () => {
  const done = renderToStaticMarkup(<SessionMark status="idle" state="finished" />);
  expect(done).not.toContain("canvas-finished");
  expect(done).toContain("border-radius:50%");
  const logo = renderToStaticMarkup(<ProviderLogo cli="claude" />);
  expect(logo).not.toContain("provider-logo");
  expect(logo).toMatch(/width="18".*height="18"/);
});

it("rotates the tool chevron when its details block opens", () => {
  const html = renderToStaticMarkup(
    <Thread cli="claude" messages={[message(1, "assistant", "tool_use", "Read file", { path: "a" })]} />,
  );
  expect(html).toMatch(/<details class="[^"]*\bgroup\b[^"]*">/);
  expect(html).toContain("group-open:rotate-180");
});

it("shows a handoff as a folded block with the document as plain text", () => {
  const message = {
    id: 1, session_id: "a", turn: 1, role: "assistant", kind: "handoff", content: "# Plan\n<img src=x onerror=alert(1)>",
    meta: { from_cli: "claude", to_cli: "codex", reason: "cli_switch", path: "/h/1.md" }, ts: 10,
  };
  const html = renderToStaticMarkup(<Thread messages={[message]} cli="codex" />);
  expect(html).toMatch(/<details(?![^>]* open)[^>]*>.*<summary[^>]*>.*Handoff from Claude Code to Codex.*<\/summary>.*# Plan/s);
  expect(html).toContain("&lt;img src=x");
  expect(html).not.toContain("cli_switch");
});

it("renders a handoff safely when meta fields are missing or non-string", () => {
  const message = {
    id: 1, session_id: "a", turn: 1, role: "assistant", kind: "handoff", content: "doc",
    meta: { from_cli: { toString: null } }, ts: 10,
  };
  const html = renderToStaticMarkup(<Thread messages={[message]} cli="claude" />);
  expect(html).toContain("Handoff from unknown to unknown");
  expect(html).not.toContain("undefined");
});

it("offers Fork on what was said, not on tool steps, errors or the reply being written", () => {
  const messages = [
    message(1, "user", "user", "ask"), message(2, "assistant", "tool_use", "Read"), message(3, "assistant", "assistant", "answer"),
    message(4, "assistant", "command", "out", { command: "ls", exit_code: 0 }),
    message(5, "assistant", "error", "turn failed"), message(6, "assistant", "status", "ready"),
  ];
  const count = (fork?: (id: number) => void) =>
    renderToStaticMarkup(<Thread cli="claude" messages={messages} streaming={{ turn: 5, text: "so far" }} fork={fork} />).match(/aria-label="Message menu"/g)?.length;
  expect(count(() => {})).toBe(2);
  expect(count()).toBeUndefined();
});

it("marks the fork point after the last copied message", () => {
  const forked = (id: number) => ({ forked_from: { session_id: "p", message_id: id } });
  const messages = [message(11, "user", "user", "ask", forked(1)), message(12, "assistant", "tool_use", "Read", forked(2)), message(13, "user", "user", "new")];
  const html = renderToStaticMarkup(<Thread cli="claude" messages={messages} forkedFrom={(id) => `Forked from ${id}`} />);
  expect(html.match(/Forked from p/g)).toHaveLength(1);
  expect(html).toMatch(/Read[^]*Forked from p[^]*new/);
  expect(html.split("Forked from p")[1]).not.toMatch(/rt-Card|<header/);
  expect(renderToStaticMarkup(<Thread cli="claude" messages={[message(1, "user", "user", "ask")]} forkedFrom={() => "Forked"} />)).not.toContain("Forked");
});
