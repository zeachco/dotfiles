// The claude-code transcript tailer: scans ~/.claude/projects, tails the
// transcripts written recently, parses the claude JSONL into Replies, and
// feeds the store keyed by the session id. Daemon-side only: std + serde_json,
// no TUI types. (specs/monitoring.md, the agent-transcripts section.)
//
// Claude Code (the Anthropic coding CLI) talks TLS straight to Anthropic, so
// los's proxy cannot see its chats. But claude writes every session to disk:
// ~/.claude/projects/<sanitized-cwd>/<sessionId>.jsonl, one JSON line per
// event. This module scans that directory instead of sniff_llms's packet
// route (no lsof, no per-pid session records, no capture in los). The parsing
// is a port of sniff_llms's claudecode addon.

// staged: the daemon wires the Scanner when the consumer loop lands; the
// allow goes away with the first caller (same convention as domain/wire.rs).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::{Value, json};

use crate::addons::monitoring::daemon::agents::{Reply, Tail};
use crate::addons::monitoring::daemon::store::Store;
use crate::addons::monitoring::domain::json::str_field;
use crate::addons::monitoring::domain::turn::ToolCall;

/// A transcript is tracked only when its last write is within this window, so
/// old history is not loaded when the daemon starts.
const ACTIVE_WINDOW_SECS: u64 = 600;

/// One transcript being followed: the byte tail, plus what the claude JSONL
/// leaves between replies — the user prompts waiting for an answer (`pending`).
struct FileState {
    tail: Tail,
    pending: Vec<Value>,
    /// The model, from the latest assistant line read.
    model: Option<String>,
    /// The mtime when this file was last read, to skip idle files.
    last_mtime: Option<SystemTime>,
}

/// The claude-code transcript scanner: every tracked transcript, by path.
#[derive(Default)]
pub struct Scanner {
    files: HashMap<PathBuf, FileState>,
}

impl Scanner {
    /// A scanner with nothing tracked yet; the first `scan` fills it.
    pub fn new() -> Self {
        Self::default()
    }

    /// One pass over the real `~/.claude/projects`.
    pub fn scan(&mut self, store: &mut Store) {
        let Some(home) = std::env::var_os("HOME") else {
            return;
        };
        let dir = PathBuf::from(home).join(".claude").join("projects");
        self.scan_dir(store, &dir);
    }

    /// One pass over the transcript files under `dir` (the projects directory,
    /// or a test fixture). New files are tracked only while active; tracked
    /// files are re-read only when their mtime changed.
    fn scan_dir(&mut self, store: &mut Store, dir: &Path) {
        for path in transcripts(dir) {
            let mtime = std::fs::metadata(&path)
                .ok()
                .and_then(|m| m.modified().ok());
            if let Some(state) = self.files.get_mut(&path) {
                // Nothing landed since the last pass: no need to reopen.
                if state.last_mtime == mtime {
                    continue;
                }
                state.last_mtime = mtime;
                let replies = read_lines(state);
                if !replies.is_empty() {
                    ingest(store, &path, state, replies);
                }
                continue;
            }
            // A new file: track it only when it was written recently.
            if !is_active(mtime) {
                continue;
            }
            let Some(tail) = Tail::new(path.clone()) else {
                continue;
            };
            let mut state = FileState {
                tail,
                pending: Vec::new(),
                model: None,
                last_mtime: mtime,
            };
            let replies = read_lines(&mut state);
            self.files.insert(path.clone(), state);
            if !replies.is_empty() {
                let state = self.files.get_mut(&path).expect("just inserted");
                ingest(store, &path, state, replies);
            }
        }
    }
}

/// Fold one file's replies into the store, keyed by the session id.
fn ingest(store: &mut Store, path: &Path, state: &FileState, replies: Vec<Reply>) {
    let Some(session_id) = session_id(path) else {
        return;
    };
    store.ingest_transcript(
        &session_id,
        state.model.as_deref().unwrap_or(""),
        "anthropic",
        None,
        Some(path),
        replies,
    );
}

/// True when the file was written within the active window. A missing or
/// unparseable mtime means "not active": skip it rather than guess.
fn is_active(mtime: Option<SystemTime>) -> bool {
    let Some(mtime) = mtime else {
        return false;
    };
    let now = SystemTime::now();
    match now.duration_since(mtime) {
        Ok(age) => age.as_secs() <= ACTIVE_WINDOW_SECS,
        // The clock says the file is from the future; treat it as active.
        Err(_) => true,
    }
}

/// The transcript files under `dir`: names `*.jsonl`, searched recursively.
/// Missing or unreadable directories yield nothing.
fn transcripts(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push(path);
            } else if is_transcript(&path) {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// True for a path that looks like a session transcript file.
fn is_transcript(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.ends_with(".jsonl")
}

/// The session id is the file name without its `.jsonl` suffix.
fn session_id(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    Some(name.strip_suffix(".jsonl")?.to_owned())
}

/// The complete lines appended since the last pass, parsed into replies. A
/// line that is not JSON, or not a known shape, is skipped.
fn read_lines(state: &mut FileState) -> Vec<Reply> {
    let mut replies = Vec::new();
    for line in state.tail.read() {
        let Ok(value) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if let Some(reply) = reply_of(&value, &mut state.pending, &mut state.model)
            && has_content(&reply)
        {
            replies.push(reply);
        }
    }
    replies
}

/// A reply is kept only when it carries something: answer, reasoning, a tool
/// call, or at least one message in its request.
fn has_content(reply: &Reply) -> bool {
    !reply.answer.is_empty()
        || !reply.reasoning.is_empty()
        || !reply.tool_calls.is_empty()
        || reply
            .request
            .get("messages")
            .and_then(Value::as_array)
            .is_some_and(|messages| !messages.is_empty())
}

/// Read one transcript line. User lines wait in `pending` for the reply they
/// belong to; an assistant line becomes one `Reply`. Bookkeeping lines (modes,
/// titles, attachments) and sidechain or meta lines are left out.
fn reply_of(line: &Value, pending: &mut Vec<Value>, model: &mut Option<String>) -> Option<Reply> {
    let sidechain = line
        .get("isSidechain")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let meta = line.get("isMeta").and_then(Value::as_bool).unwrap_or(false);
    if sidechain || meta {
        return None;
    }
    let message = line.get("message")?;
    match str_field(line, "type")? {
        "user" => {
            let content = user_text(message.get("content")?);
            pending.push(json!({ "role": "user", "content": content }));
            None
        }
        "assistant" => {
            let mut reply = Reply::new(str_field(message, "id")?);
            *model = str_field(message, "model").map(str::to_owned);
            reply.model = model.clone();
            reply.request = json!({ "messages": std::mem::take(pending) });
            reply.stop = str_field(message, "stop_reason").map(str::to_owned);
            reply.usage = message.get("usage").cloned();
            render_blocks(message.get("content").and_then(Value::as_array), &mut reply);
            Some(reply)
        }
        _ => None,
    }
}

/// The text of a user message: a prompt is a string, a tool result is a list
/// of blocks. A tool_result block renders as `(result of <id>)` over its
/// content, matching sniff_llms's claudecode addon.
fn user_text(content: &Value) -> String {
    let Some(blocks) = content.as_array() else {
        return content
            .as_str()
            .map_or_else(|| content.to_string(), str::to_owned);
    };
    let mut parts = Vec::new();
    for block in blocks {
        match str_field(block, "type") {
            Some("text") => parts.push(str_field(block, "text").unwrap_or_default().to_owned()),
            Some("tool_result") => parts.push(format!(
                "(result of {})\n{}",
                str_field(block, "tool_use_id").unwrap_or("a tool"),
                block.get("content").map(user_text).unwrap_or_default()
            )),
            _ => parts.push(block.to_string()),
        }
    }
    parts.join("\n")
}

/// Fold the assistant content blocks into the reply: `thinking` joins the
/// reasoning, `text` joins the answer, `tool_use` joins the call list.
fn render_blocks(blocks: Option<&Vec<Value>>, reply: &mut Reply) {
    for block in blocks.into_iter().flatten() {
        match str_field(block, "type") {
            Some("thinking") => {
                let text = str_field(block, "thinking").unwrap_or_default();
                if !text.is_empty() {
                    append_block(&mut reply.reasoning, text);
                }
            }
            Some("text") => {
                let text = str_field(block, "text").unwrap_or_default();
                if !text.is_empty() {
                    append_block(&mut reply.answer, text);
                }
            }
            Some("tool_use") => reply.tool_calls.push(ToolCall {
                id: str_field(block, "id").unwrap_or_default().to_owned(),
                name: str_field(block, "name").unwrap_or_default().to_owned(),
                arguments: block
                    .get("input")
                    .map(|input| serde_json::to_string(input).unwrap_or_default())
                    .unwrap_or_default(),
            }),
            _ => {}
        }
    }
}

/// One more block of text, on its own line.
fn append_block(text: &mut String, block: &str) {
    if !text.is_empty() {
        text.push('\n');
    }
    text.push_str(block);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A unique fixture directory, so tests never touch the real ~/.claude.
    fn fixture_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("los-claude-test-{tag}-{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A transcript file named after its session id.
    fn transcript(dir: &Path, session_id: &str, lines: &[Value]) -> PathBuf {
        let path = dir.join(format!("{session_id}.jsonl"));
        let mut file = std::fs::File::create(&path).unwrap();
        for line in lines {
            writeln!(file, "{line}").unwrap();
        }
        path
    }

    fn user(text: &str) -> Value {
        json!({"type": "user", "message": {"role": "user", "content": text}})
    }

    fn assistant(id: &str, model: &str, blocks: Value, stop: &str) -> Value {
        json!({"type": "assistant", "message": {
            "id": id, "model": model, "content": blocks, "stop_reason": stop,
            "usage": {"input_tokens": 10, "output_tokens": 5}}})
    }

    fn thinking(text: &str) -> Value {
        json!({"type": "thinking", "thinking": text})
    }

    fn text_block(text: &str) -> Value {
        json!({"type": "text", "text": text})
    }

    fn tool_use(id: &str, name: &str, input: Value) -> Value {
        json!({"type": "tool_use", "id": id, "name": name, "input": input})
    }

    #[test]
    fn one_full_response_becomes_one_chat_with_answer_reasoning_and_tool_calls() {
        let dir = fixture_dir("one-response");
        transcript(
            &dir,
            "sess-one",
            &[
                user("clean the repo"),
                assistant(
                    "msg_a",
                    "claude-sonnet-4-5",
                    json!([
                        thinking("I should look around first"),
                        text_block("Done, removed."),
                        tool_use("tu_1", "Bash", json!({"command": "ls"}))
                    ]),
                    "tool_use",
                ),
            ],
        );
        let mut store = Store::default();
        Scanner::new().scan_dir(&mut store, &dir);
        assert_eq!(store.len(), 1);
        let chat = store
            .chat("msg_a")
            .expect("the chat, keyed by its reply id");
        assert_eq!(chat.turns.len(), 1);
        let turn = &chat.turns[0];
        assert_eq!(turn.reasoning, "I should look around first");
        assert_eq!(turn.answer, "Done, removed.");
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].id, "tu_1");
        assert_eq!(turn.tool_calls[0].name, "Bash");
        assert_eq!(turn.tool_calls[0].arguments, r#"{"command":"ls"}"#);
        assert_eq!(turn.finish.as_deref(), Some("tool_use"));
        assert!(turn.usage.is_some());
        assert_eq!(chat.backend.as_deref(), Some("anthropic"));
        assert_eq!(chat.model, "claude-sonnet-4-5");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_second_message_id_adds_a_turn_to_the_same_chat() {
        let dir = fixture_dir("two-responses");
        transcript(
            &dir,
            "sess-two",
            &[
                user("first"),
                assistant(
                    "msg_a",
                    "claude-sonnet-4-5",
                    json!([text_block("one")]),
                    "end_turn",
                ),
                user("second"),
                assistant(
                    "msg_b",
                    "claude-sonnet-4-5",
                    json!([text_block("two")]),
                    "end_turn",
                ),
            ],
        );
        let mut store = Store::default();
        Scanner::new().scan_dir(&mut store, &dir);
        assert_eq!(store.len(), 1, "both responses belong to one session");
        let chat = store.chat("msg_a").expect("the chat");
        assert_eq!(chat.turns.len(), 2);
        assert_eq!(chat.turns[0].answer, "one");
        assert_eq!(chat.turns[1].answer, "two");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_session_id_comes_from_the_filename() {
        let dir = fixture_dir("session-id");
        transcript(
            &dir,
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            &[
                user("hi"),
                assistant(
                    "msg_a",
                    "claude-sonnet-4-5",
                    json!([text_block("hello")]),
                    "end_turn",
                ),
            ],
        );
        let mut store = Store::default();
        Scanner::new().scan_dir(&mut store, &dir);
        let chat = store.chat("msg_a").expect("the chat");
        assert_eq!(
            chat.thread.as_deref(),
            Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")
        );
        assert_eq!(chat.backend.as_deref(), Some("anthropic"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn metadata_and_malformed_lines_are_skipped_without_panicking() {
        let dir = fixture_dir("malformed");
        let path = dir.join("sess-noise.jsonl");
        let mut file = std::fs::File::create(&path).unwrap();
        writeln!(file, "not json at all").unwrap();
        writeln!(file, "{{\"type\": \"mode\"}}").unwrap();
        writeln!(file, "{{\"type\": \"last-prompt\"}}").unwrap();
        writeln!(file, "{{\"type\": \"permission-mode\"}}").unwrap();
        writeln!(
            file,
            r#"{{"type": "assistant", "isSidechain": true, "message": {{"id": "msg_side"}}}}"#
        )
        .unwrap();
        writeln!(
            file,
            r#"{{"type": "user", "isMeta": true, "message": {{"content": "meta"}}}}"#
        )
        .unwrap();
        writeln!(file, r#"{{"type": "user", "message": 42}}"#).unwrap();
        writeln!(
            file,
            r#"{{"type": "assistant", "message": {{"content": []}}}}"#
        )
        .unwrap(); // no id
        writeln!(file, "{}", user("after the noise")).unwrap();
        writeln!(
            file,
            "{}",
            assistant(
                "msg_a",
                "claude-sonnet-4-5",
                json!([text_block("still fine")]),
                "end_turn"
            )
        )
        .unwrap();
        let mut store = Store::default();
        Scanner::new().scan_dir(&mut store, &dir);
        let chat = store.chat("msg_a").expect("the valid response still lands");
        assert_eq!(chat.turns.len(), 1);
        assert_eq!(chat.turns[0].answer, "still fine");
        assert_eq!(store.len(), 1, "the sidechain and meta lines stayed out");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
