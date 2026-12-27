//! Turns an agent CLI's stdout, line by line, into pieces the chat shows while the
//! turn runs (text deltas, tool blocks) and the reply that is stored once at the end.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, ErrorKind, Read};

/// Something the chat shows while a turn runs.
#[derive(Debug, Clone, PartialEq)]
pub enum TurnPiece {
    /// More reply text, to append to what was streamed so far.
    Text(String),
    /// The text so far is a natural stopping point: send it now rather than wait for more.
    Flush,
    /// A block stored as its own chat message the moment it arrives (tool use, tool result).
    Message {
        kind: String,
        content: String,
        meta: Option<Value>,
    },
    /// How full the context was, sent once when the CLI has ended.
    Usage(TurnUsage),
}

/// The tokens a turn had in its context, as the CLI reported them.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnUsage {
    pub tokens: i64,
    /// The model that answered, if the CLI names it.
    pub model: Option<String>,
}

/// A line of claude's stdio control protocol that the driver must act on.
#[derive(Debug, Clone, PartialEq)]
pub enum ControlLine {
    /// `can_use_tool`: the answer goes back to claude's stdin.
    Ask {
        request_id: String,
        tool: String,
        input: Value,
    },
    /// A control request the driver does not know: it gets an error reply.
    Other { request_id: String, subtype: String },
    /// The turn's `result`: claude reads nothing more from stdin.
    End,
}

/// The control-protocol meaning of one stdout line, if it has one.
pub fn control_of(line: &str) -> Option<ControlLine> {
    let val: Value = serde_json::from_str(line.trim()).ok()?;
    match val.get("type").and_then(Value::as_str)? {
        "result" => Some(ControlLine::End),
        "control_request" => {
            let request_id = str_of(&val, "request_id").to_string();
            let req = &val["request"];
            Some(match str_of(req, "subtype") {
                "can_use_tool" => ControlLine::Ask {
                    request_id,
                    tool: str_of(req, "tool_name").to_string(),
                    input: req.get("input").cloned().unwrap_or(json!({})),
                },
                other => ControlLine::Other {
                    request_id,
                    subtype: other.to_string(),
                },
            })
        }
        _ => None,
    }
}

/// Tool blocks larger than this are cut before they are stored and broadcast.
pub const MAX_BLOCK_BYTES: usize = 64 * 1024;

/// The longest line of a CLI's output that is read; a longer one is left out.
pub const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;

/// The most reply text of one turn; what follows is left out.
pub const MAX_TEXT_BYTES: usize = 2 * 1024 * 1024;

/// One line of a CLI's output.
pub enum OutLine {
    Text(String),
    /// The size of a line over `MAX_LINE_BYTES`.
    TooLong(usize),
}

/// Reads `out` until EOF or `send` returns `false`, with at most one line in memory.
pub fn read_lines(out: impl Read, mut send: impl FnMut(OutLine) -> bool) {
    let mut out = BufReader::new(out);
    let (mut line, mut size) = (Vec::new(), 0);
    loop {
        let buf = match out.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => &[],
        };
        let eof = buf.is_empty();
        let newline = buf.iter().position(|b| *b == b'\n');
        let n = newline.map_or(buf.len(), |i| i + 1);
        size += n;
        if size <= MAX_LINE_BYTES {
            line.extend_from_slice(&buf[..n]);
        } else {
            line = Vec::new();
        }
        out.consume(n);
        if size > 0 && (eof || newline.is_some()) {
            let keep_going = send(match size <= MAX_LINE_BYTES {
                true => OutLine::Text(String::from_utf8_lossy(&line).into_owned()),
                false => OutLine::TooLong(size),
            });
            if !keep_going {
                return;
            }
            line.clear();
            size = 0;
        }
        if eof {
            return;
        }
    }
}

/// The start of `text` that still fits after `used` bytes and a separator of `sep` bytes.
fn fitting<'a>(used: &mut usize, sep: usize, text: &'a str, cut: &mut bool) -> &'a str {
    let room = MAX_TEXT_BYTES.saturating_sub(*used + sep);
    let mut end = text.len().min(room);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    if end < text.len() {
        *cut = true;
        *used = MAX_TEXT_BYTES;
    } else if !text.is_empty() {
        *used += sep + end;
    }
    &text[..end]
}

#[derive(Default)]
pub struct TurnParser {
    parts: Vec<String>,
    /// Bytes of text in `parts` and of text sent to the chat, up to `MAX_TEXT_BYTES`.
    kept: usize,
    sent: usize,
    cut: bool,
    native_sid: Option<String>,
    streamed_any: bool,
    saw_delta: bool,
    new_block: bool,
    usage: Option<TurnUsage>,
}

impl TurnParser {
    pub fn feed(&mut self, line: &str, emit: &mut dyn FnMut(TurnPiece)) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            self.say(line, emit);
            return;
        };
        if let Some(sid) = ["session_id", "conversation_id", "thread_id"]
            .iter()
            .find_map(|k| val.get(*k).and_then(Value::as_str))
            .filter(|s| is_session_id(s))
        {
            self.native_sid = Some(sid.to_string());
        }
        // A subagent's work reaches the main turn through its tool result.
        if val.get("parent_tool_use_id").is_some_and(|p| !p.is_null()) {
            return;
        }
        self.read_usage(&val);
        match val.get("type").and_then(Value::as_str) {
            Some("stream_event") => self.stream_event(&val["event"], emit),
            Some("assistant") => {
                for block in content_blocks(&val) {
                    match block.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            let text = str_of(block, "text");
                            self.keep(text);
                            if !self.saw_delta {
                                self.stream(text, true, emit);
                            }
                        }
                        Some("tool_use") => emit(message(
                            "tool_use",
                            block.get("name").and_then(Value::as_str).unwrap_or("tool"),
                            block.get("input").cloned(),
                        )),
                        _ => {}
                    }
                }
            }
            Some("user") => {
                for block in content_blocks(&val) {
                    if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                        emit(tool_result(
                            &block["content"],
                            Some(json!({"is_error": block["is_error"]})),
                        ));
                    }
                }
            }
            Some("tool_result") => emit(tool_result(&val["content"], None)),
            Some("control_request") | Some("control_response") => {}
            Some("item.started") | Some("item.completed") => self.codex_item(&val, emit),
            Some("turn.failed") => self.say(str_of(&val["error"], "message"), emit),
            Some("error") => self.say(str_of(&val, "message"), emit),
            Some("result") if val["is_error"] == true => {
                let res = str_of(&val, "result");
                if self.parts.last().map(String::as_str) != Some(res) {
                    self.say(res, emit);
                }
            }
            _ => {
                if let Some(resp) = val.get("response").and_then(Value::as_str) {
                    self.say(resp, emit);
                } else if let Some(res) = val.get("result").and_then(Value::as_str)
                    && self.parts.is_empty()
                {
                    self.say(res, emit);
                }
            }
        }
    }

    /// The reply to store once the turn ends.
    pub fn reply(&self) -> String {
        self.parts.join("\n").trim().to_string()
    }

    pub fn native_session_id(&self) -> Option<&str> {
        self.native_sid.as_deref()
    }

    /// The context tokens of the turn; None if the CLI reported none.
    pub fn usage(&self) -> Option<&TurnUsage> {
        self.usage.as_ref()
    }

    fn read_usage(&mut self, val: &Value) {
        let (usage, model) = match str_of(val, "type") {
            "stream_event" if val["event"]["type"] == "message_start" => {
                let message = &val["event"]["message"];
                (&message["usage"], message["model"].as_str())
            }
            // Claude's result adds up every call of the turn, so the last message_start wins.
            "result" if self.usage.is_none() => (&val["usage"], None),
            // This is the turn total: codex adds up the input of every model call, so a turn
            // with tool calls reads higher than its real context (M6-R111).
            "turn.completed" => (&val["usage"], None),
            _ => return,
        };
        // Codex counts cached tokens inside input_tokens; claude reports them apart.
        let tokens = [
            "input_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
        ]
        .iter()
        .filter_map(|k| usage[*k].as_i64())
        .sum();
        if tokens > 0 {
            self.usage = Some(TurnUsage {
                tokens,
                model: model.map(str::to_string),
            });
        }
    }

    fn stream_event(&mut self, event: &Value, emit: &mut dyn FnMut(TurnPiece)) {
        match event.get("type").and_then(Value::as_str) {
            Some("content_block_start") => {
                self.new_block = event["content_block"]["type"] == "text";
            }
            Some("content_block_delta") if event["delta"]["type"] == "text_delta" => {
                self.saw_delta = true;
                let text = str_of(&event["delta"], "text");
                if !text.is_empty() {
                    let new_part = std::mem::take(&mut self.new_block);
                    self.stream(text, new_part, emit);
                }
            }
            Some("content_block_stop") => emit(TurnPiece::Flush),
            _ => {}
        }
    }

    fn codex_item(&mut self, val: &Value, emit: &mut dyn FnMut(TurnPiece)) {
        let item = &val["item"];
        let done = val["type"] == "item.completed";
        match item.get("type").and_then(Value::as_str) {
            Some("agent_message") if done => self.say(str_of(item, "text"), emit),
            Some("command_execution") if done => emit(message(
                "tool_result",
                str_of(item, "aggregated_output"),
                Some(json!({"exit_code": item["exit_code"]})),
            )),
            Some("command_execution") => emit(message(
                "tool_use",
                "exec",
                Some(json!({"command": item["command"]})),
            )),
            _ => {}
        }
    }

    /// A whole part of the reply.
    fn say(&mut self, text: &str, emit: &mut dyn FnMut(TurnPiece)) {
        self.keep(text);
        self.stream(text, true, emit);
        emit(TurnPiece::Flush);
    }

    fn keep(&mut self, text: &str) {
        let sep = usize::from(!self.parts.is_empty());
        let piece = fitting(&mut self.kept, sep, text, &mut self.cut);
        if !piece.is_empty() || (text.is_empty() && !self.cut) {
            self.parts.push(piece.to_string());
        }
    }

    /// Whether the turn had more text than `MAX_TEXT_BYTES`.
    pub fn cut(&self) -> bool {
        self.cut
    }

    fn stream(&mut self, text: &str, new_part: bool, emit: &mut dyn FnMut(TurnPiece)) {
        let sep = usize::from(new_part && self.streamed_any);
        let text = fitting(&mut self.sent, sep, text, &mut self.cut);
        if text.is_empty() {
            return;
        }
        let text = if sep > 0 {
            format!("\n{text}")
        } else {
            text.to_string()
        };
        self.streamed_any = true;
        emit(TurnPiece::Text(text));
    }
}

fn content_blocks(val: &Value) -> &[Value] {
    val["message"]["content"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn str_of<'a>(val: &'a Value, key: &str) -> &'a str {
    val.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn tool_result(content: &Value, meta: Option<Value>) -> TurnPiece {
    let content: std::borrow::Cow<str> = match content {
        Value::String(s) => s.into(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n")
            .into(),
        Value::Null => "".into(),
        other => other.to_string().into(),
    };
    message("tool_result", &content, meta)
}

/// A tool block, cut to [`MAX_BLOCK_BYTES`] so one huge output cannot flood the store or the event stream.
fn message(kind: &str, content: &str, meta: Option<Value>) -> TurnPiece {
    let meta = meta.map(|m| {
        let raw = m.to_string();
        if raw.len() > MAX_BLOCK_BYTES {
            json!({"truncated": true, "preview": bounded(&raw)})
        } else {
            m
        }
    });
    TurnPiece::Message {
        kind: kind.into(),
        content: bounded(content),
        meta,
    }
}

/// Copies at most `MAX_BLOCK_BYTES` of `text`, cut at a character boundary.
fn bounded(text: &str) -> String {
    if text.len() <= MAX_BLOCK_BYTES {
        return text.to_string();
    }
    let mut cut = MAX_BLOCK_BYTES;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}\n[truncated {} bytes]", &text[..cut], text.len() - cut)
}

/// Session ids are passed back to a CLI as an argument, so only plain ids are kept.
fn is_session_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(fixture: &str) -> (Vec<TurnPiece>, TurnParser) {
        let mut parser = TurnParser::default();
        let mut pieces = Vec::new();
        for line in fixture.lines() {
            parser.feed(line, &mut |p| pieces.push(p));
        }
        (pieces, parser)
    }

    fn streamed_text(pieces: &[TurnPiece]) -> String {
        pieces
            .iter()
            .filter_map(|p| match p {
                TurnPiece::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect()
    }

    fn messages(pieces: &[TurnPiece]) -> Vec<(String, String)> {
        pieces
            .iter()
            .filter_map(|p| match p {
                TurnPiece::Message { kind, content, .. } => Some((kind.clone(), content.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn claude_partial_messages_stream_text_and_tool_blocks_in_order() {
        let (pieces, parser) = run(include_str!("../tests/fixtures/claude-stream.jsonl"));
        assert_eq!(streamed_text(&pieces), "Done.");
        assert_eq!(
            messages(&pieces),
            vec![
                ("tool_use".to_string(), "Bash".to_string()),
                ("tool_result".to_string(), "hi".to_string()),
            ]
        );
        let first_text = pieces.iter().position(|p| matches!(p, TurnPiece::Text(_)));
        let tool_result = pieces
            .iter()
            .position(|p| matches!(p, TurnPiece::Message { kind, .. } if kind == "tool_result"));
        assert!(
            tool_result < first_text,
            "tool blocks arrive before the reply text"
        );
        assert_eq!(parser.reply(), "Done.");
        assert_eq!(
            parser.native_session_id(),
            Some("d5ca4f04-5bbb-4660-838b-e575d85eb9b8")
        );
    }

    #[test]
    fn claude_tool_use_keeps_its_input_as_meta() {
        let (pieces, _) = run(include_str!("../tests/fixtures/claude-stream.jsonl"));
        let meta = pieces.iter().find_map(|p| match p {
            TurnPiece::Message { kind, meta, .. } if kind == "tool_use" => meta.clone(),
            _ => None,
        });
        assert_eq!(meta.unwrap()["command"], json!("echo hi"));
    }

    #[test]
    fn codex_items_become_reply_text_and_command_blocks() {
        let (pieces, parser) = run(include_str!("../tests/fixtures/codex-exec.jsonl"));
        assert_eq!(parser.reply(), "I’ll run `echo hi`.\ndone");
        assert_eq!(streamed_text(&pieces), "I’ll run `echo hi`.\ndone");
        assert_eq!(
            messages(&pieces),
            vec![
                ("tool_use".to_string(), "exec".to_string()),
                ("tool_result".to_string(), "hi\n".to_string()),
            ]
        );
        assert_eq!(
            parser.native_session_id(),
            Some("01a295ce-d2b0-7a43-a578-5e09190b9205")
        );
    }

    #[test]
    fn a_session_id_that_is_not_an_id_is_ignored() {
        let (_, parser) = run(r#"{"session_id":"--dangerously-skip-permissions"}"#);
        assert_eq!(parser.native_session_id(), None);
        let (_, parser) = run(r#"{"session_id":"abc 123"}"#);
        assert_eq!(parser.native_session_id(), None);
    }

    #[test]
    fn huge_tool_output_and_input_are_cut_to_a_bounded_size() {
        let big = "x".repeat(MAX_BLOCK_BYTES * 3);
        let line = json!({"type":"user","message":{"content":[
            {"type":"tool_result","content": big, "is_error": false}
        ]}})
        .to_string();
        let (pieces, _) = run(&line);
        let TurnPiece::Message { content, .. } = &pieces[0] else {
            panic!("expected a tool result")
        };
        assert!(content.len() < MAX_BLOCK_BYTES + 100, "{}", content.len());
        assert!(
            content.ends_with("[truncated 131072 bytes]"),
            "{}",
            &content[content.len() - 40..]
        );

        let line = json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","name":"Write","input":{"content": big}}
        ]}})
        .to_string();
        let (pieces, _) = run(&line);
        let TurnPiece::Message {
            meta: Some(meta), ..
        } = &pieces[0]
        else {
            panic!("expected a tool use with meta")
        };
        assert!(meta.to_string().len() < MAX_BLOCK_BYTES + 100);
        assert_eq!(meta["truncated"], json!(true));
    }

    #[test]
    fn cutting_text_keeps_whole_characters() {
        let text = "é".repeat(MAX_BLOCK_BYTES);
        let cut = bounded(&text);
        assert!(cut.starts_with('é') && cut.contains("[truncated"));
    }

    #[test]
    fn text_is_flushed_when_a_text_block_ends() {
        let (pieces, _) = run(concat!(
            r#"{"type":"stream_event","event":{"type":"content_block_start","content_block":{"type":"text"}}}"#,
            "\n",
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Let me"}}}"#,
            "\n",
            r#"{"type":"stream_event","event":{"type":"content_block_stop"}}"#
        ));
        assert_eq!(pieces.last(), Some(&TurnPiece::Flush));
    }

    #[test]
    fn an_empty_first_delta_keeps_the_separator_between_blocks() {
        let block = |text: &str| {
            format!(
                "{}\n{}\n{}\n",
                r#"{"type":"stream_event","event":{"type":"content_block_start","content_block":{"type":"text"}}}"#,
                json!({"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":""}}}),
                json!({"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":text}}}),
            )
        };
        let (pieces, _) = run(&(block("A.") + &block("B.")));
        assert_eq!(streamed_text(&pieces), "A.\nB.");
    }

    #[test]
    fn subagent_output_stays_out_of_the_reply_and_the_stream() {
        let (pieces, parser) = run(concat!(
            r#"{"type":"assistant","parent_tool_use_id":"toolu_1","message":{"content":[{"type":"text","text":"sub says"},{"type":"tool_use","name":"Read","input":{}}]}}"#,
            "\n",
            r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"text","text":"main"}]}}"#
        ));
        assert_eq!(streamed_text(&pieces), "main");
        assert!(messages(&pieces).is_empty());
        assert_eq!(parser.reply(), "main");
    }

    #[test]
    fn errors_reported_by_the_cli_end_up_in_the_reply() {
        let (_, parser) = run(concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"partial"}]}}"#,
            "\n",
            r#"{"type":"result","is_error":true,"result":"API Error: overloaded"}"#
        ));
        assert_eq!(parser.reply(), "partial\nAPI Error: overloaded");
        let (_, parser) =
            run(r#"{"type":"turn.failed","error":{"message":"usage limit reached"}}"#);
        assert_eq!(parser.reply(), "usage limit reached");
        let (_, parser) = run(r#"{"type":"error","message":"stream disconnected"}"#);
        assert_eq!(parser.reply(), "stream disconnected");
    }

    #[test]
    fn plain_text_output_streams_line_by_line() {
        let (pieces, parser) = run("hello\n\nworld\n");
        assert_eq!(streamed_text(&pieces), "hello\nworld");
        assert_eq!(parser.reply(), "hello\nworld");
    }

    #[test]
    fn a_result_line_is_the_reply_only_when_nothing_else_was_said() {
        let (pieces, parser) = run(r#"{"type":"result","result":"only this","session_id":"s1"}"#);
        assert_eq!(streamed_text(&pieces), "only this");
        assert_eq!(parser.reply(), "only this");

        let (_, parser) = run(concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"said"}]}}"#,
            "\n",
            r#"{"type":"result","result":"said","session_id":"s1"}"#
        ));
        assert_eq!(parser.reply(), "said");
    }

    #[test]
    fn whole_assistant_messages_stream_when_the_cli_sends_no_deltas() {
        let (pieces, parser) = run(concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"one"}]}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"two"}]}}"#
        ));
        assert_eq!(streamed_text(&pieces), "one\ntwo");
        assert_eq!(parser.reply(), "one\ntwo");
    }

    #[test]
    fn claude_usage_is_the_last_call_not_the_sum_of_the_turn() {
        let fixture = include_str!("../tests/fixtures/claude-usage.jsonl");
        let (_, parser) = run(fixture);
        let usage = parser.usage().unwrap();
        assert_eq!(usage.tokens, 2 + 226 + 47336);
        assert_eq!(usage.model.as_deref(), Some("claude-haiku-5-5"));

        // Without partial messages only the result reports usage.
        let (_, parser) = run(fixture.lines().last().unwrap());
        assert_eq!(parser.usage().unwrap().tokens, 4 + 35447 + 59451);
    }

    #[test]
    fn codex_usage_comes_from_turn_completed() {
        let (_, parser) = run(include_str!("../tests/fixtures/codex-usage.jsonl"));
        let usage = parser.usage().unwrap();
        assert_eq!((usage.tokens, usage.model.as_deref()), (40226, None));
    }

    #[test]
    fn no_usage_without_a_report_from_the_main_turn() {
        let (_, parser) = run("hello\nworld\n");
        assert_eq!(parser.usage(), None);
        let (_, parser) = run(concat!(
            r#"{"type":"stream_event","parent_tool_use_id":"t1","event":{"type":"message_start","message":{"usage":{"input_tokens":9}}}}"#,
            "\n",
            r#"{"type":"result","is_error":true,"result":"no login","usage":{"input_tokens":0}}"#
        ));
        assert_eq!(parser.usage(), None);
    }
}
