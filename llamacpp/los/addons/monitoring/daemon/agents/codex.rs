// The codex transcript tailer: scans ~/.codex/sessions, tails the rollout
// files written recently, parses the codex JSONL into Replies, and feeds the
// store keyed by the session uuid. Daemon-side only: std + serde_json, no TUI
// types. (specs/monitoring.md, the agent-transcripts section.)
//
// Codex (the OpenAI coding CLI) talks TLS straight to OpenAI, so los's proxy
// cannot see its chats. But codex writes every session to disk as a rollout
// file: ~/.codex/sessions/YYYY/MM/DD/rollout-<timestamp>-<session-uuid>.jsonl,
// one JSON line per event. This module scans that directory instead of the
// packet route sniff_llms used (no lsof, no capture in los). The parsing is a
// port of sniff_llms's codex addon.

// staged: the daemon wires the Scanner when the consumer loop lands; the
// allow goes away with the first caller (same convention as domain/wire.rs).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::{Value, json};

use crate::addons::monitoring::daemon::agents::{Reply, Tail};
use crate::addons::monitoring::daemon::store::Store;
use crate::addons::monitoring::domain::json::{str_field, str_or};
use crate::addons::monitoring::domain::turn::ToolCall;

/// A rollout is tracked only when its last write is within this window, so
/// old history is not loaded when the daemon starts.
const ACTIVE_WINDOW_SECS: u64 = 600;

/// The length of a UUID in text form: 8-4-4-4-12 hex digits.
const UUID_CHARS: usize = 36;

/// One transcript being followed: the byte tail, plus what the codex JSONL
/// leaves between replies — the user prompts waiting for an answer (`pending`)
/// and the items of the response in progress (`current`).
struct FileState {
    tail: Tail,
    pending: Vec<Value>,
    current: Vec<Value>,
    /// The model, from the latest `thread_settings_applied` line read.
    model: Option<String>,
    /// The mtime when this file was last read, to skip idle files.
    last_mtime: Option<SystemTime>,
}

/// The codex transcript scanner: every tracked rollout, by path.
#[derive(Default)]
pub struct Scanner {
    files: HashMap<PathBuf, FileState>,
}

impl Scanner {
    /// A scanner with nothing tracked yet; the first `scan` fills it.
    pub fn new() -> Self {
        Self::default()
    }

    /// One pass over the real `~/.codex/sessions`.
    pub fn scan(&mut self, store: &mut Store) {
        let Some(home) = std::env::var_os("HOME") else {
            return;
        };
        let dir = PathBuf::from(home).join(".codex").join("sessions");
        self.scan_dir(store, &dir);
    }

    /// One pass over the rollout files under `dir` (the sessions directory,
    /// or a test fixture). New files are tracked only while active; tracked
    /// files are re-read only when their mtime changed.
    fn scan_dir(&mut self, store: &mut Store, dir: &Path) {
        let codex_dir = dir.parent().unwrap_or(dir);
        for path in rollouts(dir) {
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
                    ingest(store, codex_dir, &path, state, replies);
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
                current: Vec::new(),
                model: None,
                last_mtime: mtime,
            };
            let replies = read_lines(&mut state);
            self.files.insert(path.clone(), state);
            if !replies.is_empty() {
                let state = self.files.get_mut(&path).expect("just inserted");
                ingest(store, codex_dir, &path, state, replies);
            }
        }
    }
}

/// Fold one file's replies into the store, keyed by the session uuid.
fn ingest(
    store: &mut Store,
    codex_dir: &Path,
    path: &Path,
    state: &FileState,
    replies: Vec<Reply>,
) {
    let Some(id) = rollout_uuid(path) else {
        return;
    };
    let name = session_name(&id, codex_dir);
    store.ingest_transcript(
        &id,
        state.model.as_deref().unwrap_or(""),
        "openai",
        name.as_deref(),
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

/// The rollout files under `dir`: names `rollout-*.jsonl`, searched
/// recursively. Missing or unreadable directories yield nothing.
fn rollouts(dir: &Path) -> Vec<PathBuf> {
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
            } else if is_rollout(&path) {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// True for a path that looks like a session rollout file.
fn is_rollout(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.starts_with("rollout-") && name.ends_with(".jsonl")
}

/// The session id is the last 36 characters of the rollout file name:
/// `rollout-<timestamp>-<session uuid>.jsonl`. The dash before the uuid must
/// be there, so a name that merely ends in 36 characters is not a session.
fn rollout_uuid(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let stem = name.strip_prefix("rollout-")?.strip_suffix(".jsonl")?;
    let start = stem.len().checked_sub(UUID_CHARS)?;
    if start == 0 || stem.as_bytes()[start - 1] != b'-' {
        return None;
    }
    Some(stem.get(start..)?.to_owned())
}

/// The session name as codex shows it, from `session_index.jsonl` in the
/// codex directory. None when the index is missing or has no matching line.
fn session_name(id: &str, codex_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(codex_dir.join("session_index.jsonl")).ok()?;
    text.lines().find_map(|line| {
        let value: Value = serde_json::from_str(line).ok()?;
        str_field(&value, "thread_name")
            .filter(|_| str_field(&value, "id") == Some(id))
            .map(str::to_owned)
    })
}

/// The complete lines appended since the last pass, parsed into replies. A
/// line that is not JSON, or not a known shape, is skipped.
fn read_lines(state: &mut FileState) -> Vec<Reply> {
    let mut replies = Vec::new();
    for line in state.tail.read() {
        let Ok(value) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if let Some(reply) = reply_of(
            &value,
            &mut state.pending,
            &mut state.current,
            &mut state.model,
        ) && has_content(&reply)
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

/// The text of a list of `input_text`/`text`/`output_text` blocks, joined.
fn blocks_text(blocks: Option<&Vec<Value>>) -> String {
    blocks
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    item.get("text")
                        .and_then(Value::as_str)
                        .or_else(|| item.as_str())
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// Read one rollout line. Prompts and tool results wait in `pending` for the
/// response that answers them; the items of the response in progress
/// accumulate in `current`; a token usage record closes the response and
/// becomes a `Reply`. Settings lines only update `model`.
///
/// Known gap: the newest codex builds close a response with `task_complete`
/// and `token_count` lines instead of `token_usage_record`; that variant is
/// not parsed yet.
fn reply_of(
    line: &Value,
    pending: &mut Vec<Value>,
    current: &mut Vec<Value>,
    model: &mut Option<String>,
) -> Option<Reply> {
    let payload = line.get("payload")?;
    match (str_field(line, "type"), str_field(payload, "type")) {
        (Some("event_msg"), Some("thread_settings_applied")) => {
            *model = payload
                .pointer("/thread_settings/model")
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        (Some("event_msg"), Some("item_completed")) => {
            if payload.pointer("/item/type").and_then(Value::as_str) == Some("UserMessage") {
                let text = blocks_text(
                    payload
                        .get("item")
                        .and_then(|item| item.get("content"))
                        .and_then(Value::as_array),
                );
                if !text.is_empty() {
                    pending.push(json!({ "role": "user", "content": text }));
                }
            }
        }
        (Some("response_item"), Some("custom_tool_call_output") | Some("function_call_output")) => {
            let output = blocks_text(
                payload
                    .get("output")
                    .or_else(|| payload.get("content"))
                    .and_then(Value::as_array),
            );
            let call = str_field(payload, "call_id").unwrap_or("a tool");
            pending.push(
                json!({ "role": "user", "content": format!("(result of {call})\n{output}") }),
            );
        }
        (Some("response_item"), kind) => collect_streaming(kind, payload, current),
        (Some("token_usage_record"), _) => {
            let mut reply = Reply::new(str_or(payload, "response_id", "codex-response"));
            reply.model = std::mem::take(model);
            reply.request = json!({ "messages": std::mem::take(pending) });
            reply.usage = payload.get("usage").cloned();
            render_current(std::mem::take(current), &mut reply);
            return Some(reply);
        }
        _ => {}
    }
    None
}

/// One item of the model's own output while it streams: the message, its
/// thinking, or a tool call. Each joins the response in progress, which a
/// later token usage line turns into a reply.
fn collect_streaming(kind: Option<&str>, payload: &Value, current: &mut Vec<Value>) {
    match kind {
        Some("message") => {
            if str_field(payload, "role") == Some("assistant") {
                current.push(payload.clone());
            }
        }
        Some("reasoning") => {
            if !payload
                .get("summary")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
            {
                current.push(payload.clone());
            }
        }
        Some("custom_tool_call") | Some("function_call") => {
            current.push(payload.clone());
        }
        _ => {}
    }
}

/// Fold the response's items into the reply: message text joins the answer,
/// reasoning summaries join the reasoning, tool calls join the call list.
fn render_current(current: Vec<Value>, reply: &mut Reply) {
    for block in current {
        match str_field(&block, "type") {
            Some("message") => {
                let text = blocks_text(block.get("content").and_then(Value::as_array));
                if !text.is_empty() {
                    append_block(&mut reply.answer, &text);
                }
            }
            Some("reasoning") => {
                if let Some(summaries) = block.get("summary").and_then(Value::as_array) {
                    for summary in summaries {
                        let text = summary
                            .as_str()
                            .map(str::to_owned)
                            .or_else(|| str_field(summary, "text").map(str::to_owned))
                            .unwrap_or_default();
                        if !text.is_empty() {
                            append_block(&mut reply.reasoning, &text);
                        }
                    }
                }
            }
            Some("custom_tool_call") | Some("function_call") => {
                reply.tool_calls.push(ToolCall {
                    id: str_field(&block, "call_id").unwrap_or_default().to_owned(),
                    name: str_field(&block, "name").unwrap_or_default().to_owned(),
                    arguments: str_field(&block, "input")
                        .or_else(|| str_field(&block, "arguments"))
                        .unwrap_or_default()
                        .to_owned(),
                });
            }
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

    /// A unique fixture directory, so tests never touch the real ~/.codex.
    fn fixture_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("los-codex-test-{tag}-{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A rollout file with a valid session uuid in its name.
    fn rollout(dir: &Path, uuid: &str, lines: &[Value]) -> PathBuf {
        let name = format!("rollout-2026-01-01T00-00-00-{uuid}.jsonl");
        let path = dir.join(name);
        let mut file = std::fs::File::create(&path).unwrap();
        for line in lines {
            writeln!(file, "{line}").unwrap();
        }
        path
    }

    fn settings(model: &str) -> Value {
        json!({"type": "event_msg", "payload": {"type": "thread_settings_applied",
            "thread_settings": {"model": model}}})
    }

    fn user(text: &str) -> Value {
        json!({"type": "event_msg", "payload": {"type": "item_completed",
            "item": {"type": "UserMessage", "content": [{"type": "text", "text": text}]}}})
    }

    fn message(text: &str) -> Value {
        json!({"type": "response_item", "payload": {"type": "message",
            "role": "assistant", "content": [{"type": "output_text", "text": text}]}})
    }

    fn reasoning(text: &str) -> Value {
        json!({"type": "response_item", "payload": {"type": "reasoning",
            "summary": [{"type": "summary_text", "text": text}]}})
    }

    fn tool_call(id: &str, name: &str, input: &str) -> Value {
        json!({"type": "response_item", "payload": {"type": "function_call",
            "call_id": id, "name": name, "arguments": input}})
    }

    fn usage(response_id: &str) -> Value {
        json!({"type": "token_usage_record", "payload": {"type": "token_usage_record",
            "response_id": response_id, "usage": {"input_tokens": 10, "output_tokens": 5}}})
    }

    #[test]
    fn one_full_response_becomes_one_chat_with_answer_reasoning_and_tool_calls() {
        let dir = fixture_dir("one-response");
        rollout(
            &dir,
            "11111111-2222-3333-4444-555555555555",
            &[
                settings("gpt-5-codex"),
                user("clean the repo"),
                reasoning("I should look around first"),
                tool_call("call_1", "shell", "ls"),
                message("Done, removed."),
                usage("resp_a"),
            ],
        );
        let mut store = Store::default();
        Scanner::new().scan_dir(&mut store, &dir);
        assert_eq!(store.len(), 1);
        let chat = store
            .chat("resp_a")
            .expect("the chat, keyed by its reply id");
        assert_eq!(chat.turns.len(), 1);
        let turn = &chat.turns[0];
        assert_eq!(turn.answer, "Done, removed.");
        assert_eq!(turn.reasoning, "I should look around first");
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].name, "shell");
        assert_eq!(turn.tool_calls[0].arguments, "ls");
        assert!(turn.usage.is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_second_response_id_adds_a_turn_to_the_same_chat() {
        let dir = fixture_dir("two-responses");
        rollout(
            &dir,
            "11111111-2222-3333-4444-666666666666",
            &[
                user("first"),
                message("one"),
                usage("resp_a"),
                user("second"),
                message("two"),
                usage("resp_b"),
            ],
        );
        let mut store = Store::default();
        Scanner::new().scan_dir(&mut store, &dir);
        assert_eq!(store.len(), 1, "both responses belong to one session");
        let chat = store.chat("resp_a").expect("the chat");
        assert_eq!(chat.turns.len(), 2);
        assert_eq!(chat.turns[0].answer, "one");
        assert_eq!(chat.turns[1].answer, "two");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_session_id_comes_from_the_rollout_filename() {
        let dir = fixture_dir("session-id");
        rollout(
            &dir,
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            &[user("hi"), message("hello"), usage("resp_a")],
        );
        let mut store = Store::default();
        Scanner::new().scan_dir(&mut store, &dir);
        let chat = store.chat("resp_a").expect("the chat");
        assert_eq!(
            chat.thread.as_deref(),
            Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")
        );
        assert_eq!(chat.backend.as_deref(), Some("openai"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn malformed_lines_are_skipped_without_panicking() {
        let dir = fixture_dir("malformed");
        let path =
            dir.join("rollout-2026-01-01T00-00-00-11111111-2222-3333-4444-777777777777.jsonl");
        let mut file = std::fs::File::create(&path).unwrap();
        writeln!(file, "not json at all").unwrap();
        writeln!(file, "{{\"type\": \"unknown_kind\"}}").unwrap();
        writeln!(file, "{{\"type\": \"event_msg\"}}").unwrap(); // no payload
        writeln!(file, r#"{{"type": "response_item", "payload": 42}}"#).unwrap();
        writeln!(file, "{}", user("after the noise")).unwrap();
        writeln!(file, "{}", message("still fine")).unwrap();
        writeln!(file, "{}", usage("resp_a")).unwrap();
        let mut store = Store::default();
        Scanner::new().scan_dir(&mut store, &dir);
        let chat = store
            .chat("resp_a")
            .expect("the valid response still lands");
        assert_eq!(chat.turns[0].answer, "still fine");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
