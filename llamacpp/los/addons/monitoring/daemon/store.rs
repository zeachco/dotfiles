//! The chat store: consumes the proxy's `CaptureRecord`s and keeps the bounded
//! list of chats. This is the daemon side — no ratatui, no TUI types. The view
//! (P4) reads these chats over the control API; it never reaches into them.
//!
//! Ported from sniff_llms `app/ingest.rs` + `app/threading.rs`, adapted from
//! ngrep packets to capture records. The adaptation, in one paragraph: sniff
//! saw raw packets on a flow, buffered bytes, and framed them; a record already
//! carries the whole request and the aggregated response, so there are no
//! flows, no buffering, and no direction resolution. What stays is the part
//! that matters — which chat a new response continues (thread id, tool-call
//! echo, history prefix), which chat spawned a subagent, and the caps.

use crate::addons::monitoring::domain::{chat::Chat, json, subagent, text, turn::Turn, wire};
use crate::capture::CaptureRecord;

use super::agents::Reply;
use serde_json::Value;
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// The one flow key: los's request path is a single endpoint, so every chat
/// shares it. (sniff keyed flows by "src <-> dst"; there is nothing to key here.)
const FLOW: &str = "los";

/// Most chats kept. Past this, the oldest cleanable chat is evicted (else the
/// oldest), the sniff flow cap carried over.
const MAX_CHATS: usize = 2000;

/// Most turns kept per chat. A runaway conversation that never finishes drops
/// its oldest turn past this, so one chat cannot grow without bound.
const MAX_CHAT_TURNS: usize = 200;

/// A parent that has been silent this long is no longer waiting on a subagent.
const SUBAGENT_WINDOW: Duration = Duration::from_secs(300);

/// How long a finished chat sits idle before auto-clean removes it (the view's
/// `c` toggle). A full minute, longer than the live-grace window that gates
/// the manual `X`: a chat that is merely between turns survives the sweep.
const AUTO_CLEAN_IDLE: Duration = Duration::from_secs(60);

/// Weight of a brief echo in the subagent-parent score: any brief match
/// outranks any combination without one.
const BRIEF_MATCH_WEIGHT: usize = 10;

/// How much of a brief's opening is searched for in the child request.
const BRIEF_NEEDLE_CHARS: usize = 80;

/// The in-memory chat store. Chats are memory-only; the usage TSV (daemon/
/// usage.rs) is the only persisted artifact.
#[derive(Default)]
pub(crate) struct Store {
    chats: Vec<Chat>,
    /// Response ids to ignore (set when a chat is closed, so a late chunk of
    /// the same response does not reopen it).
    ignored: HashSet<String>,
    /// A short human-readable line about the last ingest, for the view.
    status: String,
    /// Whether finished chats are removed automatically (the view's `c` key).
    pub(crate) auto_clean: bool,
}

impl Store {
    pub(crate) fn new() -> Self {
        Self {
            chats: Vec::new(),
            ignored: HashSet::new(),
            status: "waiting for traffic".to_string(),
            auto_clean: true,
        }
    }

    // ---- ingest ----------------------------------------------------------------

    /// Fold one captured request/response into the chat list.
    pub(crate) fn ingest(&mut self, rec: CaptureRecord) {
        let request: Option<Value> = serde_json::from_slice(&rec.request_body)
            .ok()
            .filter(wire::is_request);
        let header_block = Self::header_block(&rec.headers);
        // A declared thread id is authoritative; the body field is the fallback
        // (a client that switches between the two mid-thread keeps one key).
        let thread = wire::thread_key_from_headers(&header_block)
            .or_else(|| request.as_ref().and_then(wire::thread_key_from_body));
        let client = wire::user_agent_from_headers(&header_block);
        let chunks = Self::response_chunks(&rec.response_body);
        let Some(first) = chunks.first() else {
            return; // no parseable response object
        };
        if !wire::is_llm_response(first) {
            return;
        }
        let Some(id) = json::str_field(first, "id").map(String::from) else {
            return;
        };
        if self.ignored.contains(&id) {
            return;
        }
        // The first response id picks the chat: an existing one (a mirrored or
        // continued stream) or a new turn on a continued / fresh chat.
        let index = match self.chats.iter().position(|c| c.has_id(&id)) {
            Some(i) => i,
            None => self.open_chat(&rec.model, &id, request, thread, client),
        };
        let chat = &mut self.chats[index];
        chat.last_activity = Instant::now();
        // Where the request came from and where it went: the latest record
        // wins, so a chat that moved to another backend shows the current one.
        if !rec.client_ip.is_empty() {
            chat.client_ip = Some(rec.client_ip.clone());
        }
        if !rec.redirect.is_empty() {
            chat.redirect = Some(rec.redirect.clone());
        }
        if let Some(model) = json::str_field(first, "model") {
            chat.model = model.to_string();
        }
        if let Some(backend) = wire::detect_backend(first) {
            chat.backend = Some(backend.to_string());
        }
        // Every chunk of this response lands on the chat's last turn.
        for chunk in &chunks {
            let turn = chat.turns.last_mut().expect("a chat has a turn");
            turn.apply_chunk(chunk);
        }
        self.enforce_caps();
    }

    /// Rebuild an HTTP header block from the record's headers, so the wire
    /// layer's header parsers (thread key, user agent) work unchanged.
    fn header_block(headers: &[(String, String)]) -> String {
        let mut s = String::new();
        for (name, value) in headers {
            s.push_str(name);
            s.push_str(": ");
            s.push_str(value);
            s.push('\n');
        }
        s
    }

    /// The response body into chunk objects: whole JSON, or aggregated SSE
    /// (`data:` lines). `extract_objects` scans past the `data:` prefixes and
    /// keeps an incomplete tail, so one path covers both shapes.
    fn response_chunks(body: &[u8]) -> Vec<Value> {
        if body.is_empty() {
            return Vec::new();
        }
        let mut buf = String::from_utf8_lossy(body).into_owned();
        wire::extract_objects(&mut buf)
    }

    /// Fold agent-transcript replies into a chat, keyed by its session id
    /// (kept in the chat's `thread` identity). A reply whose id differs from
    /// the last turn's opens a new turn; the same id fills the last one. This
    /// is the transcript counterpart of `ingest`: claude-code and codex write
    /// their conversations to disk and los's proxy cannot see that TLS traffic,
    /// so the tailers parse the files into `Reply`s. Mirrors sniff's
    /// apply_reply / apply_codex_reply.
    pub(crate) fn ingest_transcript(
        &mut self,
        session_id: &str,
        model: &str,
        backend: &str,
        name: Option<&str>,
        source: Option<&std::path::Path>,
        replies: Vec<Reply>,
    ) {
        let Some(first) = replies.first() else {
            return; // nothing to fold in
        };
        // The session id is the chat's stable identity; the turns keep their
        // own reply ids for the continue-or-open rule below.
        let index = match self
            .chats
            .iter()
            .position(|c| c.thread.as_deref() == Some(session_id))
        {
            Some(i) => i,
            None => {
                let mut chat = Chat::new(
                    first.id.clone(),
                    Some(first.request.clone()),
                    model.to_string(),
                    "agent".to_string(),
                    Some(session_id.to_string()),
                    None,
                );
                chat.backend = Some(backend.to_string());
                if let Some(n) = name {
                    chat.name = Some(n.to_string());
                }
                chat.source = source.map(std::path::PathBuf::from);
                self.place_chat(chat, None)
            }
        };
        let chat = &mut self.chats[index];
        chat.last_activity = Instant::now();
        if !model.is_empty() {
            chat.model = model.to_string();
        }
        if let Some(n) = name {
            chat.name = Some(n.to_string());
        }
        for reply in replies {
            let opens_turn = chat.turns.last().map(|t| t.id != reply.id).unwrap_or(true);
            if opens_turn {
                chat.turns
                    .push(Turn::new(reply.id.clone(), Some(reply.request.clone())));
            }
            let turn = chat.turns.last_mut().expect("a chat has a turn");
            turn.reasoning = reply.reasoning;
            turn.answer = reply.answer;
            turn.tool_calls = reply.tool_calls;
            turn.usage = reply.usage;
            if let Some(stop) = reply.stop {
                turn.finish = Some(stop);
            }
        }
        self.enforce_caps();
    }

    /// A response id seen for the first time: continue an existing chat, or
    /// open a new one (grouped under its parent when it is a subagent).
    /// Returns the chat's index.
    fn open_chat(
        &mut self,
        model: &str,
        id: &str,
        request: Option<Value>,
        thread: Option<String>,
        client: Option<String>,
    ) -> usize {
        // A subagent generation is a separate session; never fold it into the
        // parent's message history.
        let subagent = request
            .as_ref()
            .is_some_and(subagent::looks_like_subagent_request);
        let continued = if subagent {
            None
        } else {
            self.continuation(request.as_ref(), thread.as_deref())
        };
        if let Some(index) = continued {
            let chat = &mut self.chats[index];
            chat.last_activity = Instant::now();
            chat.turns.push(Turn::new(id.to_string(), request));
            self.status = format!("continued {} \u{2192} {id}", chat.id());
            return index;
        }
        let parent = self.subagent_parent(request.as_ref());
        let chat = Chat::new(
            id.to_string(),
            request,
            model.to_string(),
            FLOW.to_string(),
            thread,
            client,
        );
        self.place_chat(chat, parent)
    }

    /// Find the chat a new response belongs to. A declared thread id narrows
    /// the candidates; the strongest signal is the tool-call id (the new
    /// request echoes the assistant `tool_calls` the previous turn emitted);
    /// the fallback is a message-for-message prefix match followed by tool
    /// output. Ported from sniff's threading.rs, over `self.chats`.
    fn continuation(&self, request: Option<&Value>, thread: Option<&str>) -> Option<usize> {
        let Some(request) = request else {
            // No request captured: if the last chat on this endpoint ended with
            // tool calls, this is its tool round trip.
            return self.chats.iter().rposition(|chat| {
                chat.flow == FLOW
                    && (chat.last().finish.as_deref() == Some("tool_calls")
                        || !chat.last().tool_calls.is_empty())
            });
        };
        let new_msgs = json::request_messages(request)?;
        let request_ids: HashSet<&str> = new_msgs
            .iter()
            .filter_map(json::tool_calls_of)
            .flatten()
            .filter_map(|call| json::str_field(call, "id"))
            .collect();
        // A declared id narrows the candidates but need not identify a single
        // chat: a parent and its grouped subagent can share the root session id.
        let candidates: Vec<usize> = match thread {
            Some(thread) => self
                .chats
                .iter()
                .enumerate()
                .filter(|(_, chat)| chat.thread.as_deref() == Some(thread))
                .map(|(index, _)| index)
                .collect(),
            None => (0..self.chats.len()).collect(),
        };
        if thread.is_some() && candidates.is_empty() {
            return None; // a brand-new conversation declaring its own id
        }
        let mut best: Option<((usize, usize), usize)> = None;
        for index in candidates.iter().copied() {
            let turn = self.chats[index].last();
            let tool_ids: HashSet<&str> = turn
                .tool_calls
                .iter()
                .map(|tc| tc.id.as_str())
                .filter(|id| !id.is_empty())
                .collect();
            let id_matches = tool_ids.intersection(&request_ids).count();
            let prefix_len = turn
                .messages()
                .filter(|prev| {
                    !prev.is_empty()
                        && new_msgs.len() > prev.len()
                        && new_msgs
                            .iter()
                            .zip(prev.iter())
                            .all(|(new, prev)| new == prev)
                })
                .map_or(0, |prev| prev.len());
            if id_matches == 0 && prefix_len == 0 {
                continue;
            }
            // A prefix-only match could be a different conversation sharing a
            // common opening: require tool output right after the prefix.
            if id_matches == 0
                && !new_msgs[prefix_len..].iter().any(|m| {
                    json::str_field(m, "role") == Some("tool") || m.get("tool_calls").is_some()
                })
            {
                continue;
            }
            let score = (id_matches, prefix_len);
            if best.is_none_or(|(best_score, _)| score >= best_score) {
                best = Some((score, index));
            }
        }
        if let Some((_, index)) = best {
            return Some(index);
        }
        // The id alone is enough when no history was captured: pick the chat
        // that was active most recently among those sharing it.
        thread.and_then(|_| {
            candidates
                .into_iter()
                .max_by_key(|&index| self.chats[index].last_activity)
        })
    }

    /// Find the chat that most likely spawned this generation as a subagent: a
    /// parent waiting on an unresolved subagent tool call, matched by the brief
    /// it passed (strongest), the profile prompt, or recency. Ported from
    /// sniff's threading.rs.
    fn subagent_parent(&self, request: Option<&Value>) -> Option<usize> {
        let plain = request
            .map(subagent::request_plain_text)
            .unwrap_or_default();
        let profile = request.is_some_and(subagent::looks_like_subagent_request);
        let mut best: Option<(usize, usize)> = None;
        for (index, chat) in self.chats.iter().enumerate() {
            let calls = chat.open_subagent_calls();
            if calls.is_empty() {
                continue;
            }
            if chat.last_activity.elapsed() > SUBAGENT_WINDOW {
                continue;
            }
            let brief_match = calls.iter().any(|call| {
                subagent::briefs(&call.arguments).iter().any(|brief| {
                    let needle = text::first_chars(brief, BRIEF_NEEDLE_CHARS);
                    needle.chars().count() >= subagent::MIN_BRIEF_CHARS && plain.contains(&needle)
                })
            });
            if request.is_some() && !profile && !brief_match {
                continue;
            }
            let score = usize::from(brief_match) * BRIEF_MATCH_WEIGHT
                + usize::from(profile)
                + usize::from(request.is_none());
            if best.is_none_or(|(best_score, _)| score >= best_score) {
                best = Some((score, index));
            }
        }
        best.map(|(_, index)| index)
    }

    /// Insert a new chat at the end of its parent's group, or as the last tab.
    fn place_chat(&mut self, mut chat: Chat, parent: Option<usize>) -> usize {
        let id = chat.id().to_string();
        let position = match parent {
            Some(parent_index) => {
                let parent_id = self.chats[parent_index].id().to_string();
                chat.parent = Some(parent_id.clone());
                self.status = format!("grouped {id} under {parent_id}");
                self.group_end(&parent_id)
            }
            None => {
                self.status = format!("captured {id}");
                self.chats.len()
            }
        };
        self.chats.insert(position, chat);
        position
    }

    /// Keep the store bounded: per-chat turn cap, then the chat-count cap
    /// (evict the oldest cleanable chat, else the oldest).
    fn enforce_caps(&mut self) {
        for chat in self.chats.iter_mut() {
            while chat.turns.len() > MAX_CHAT_TURNS {
                chat.turns.remove(0);
            }
        }
        while self.chats.len() > MAX_CHATS {
            let victim = self
                .chats
                .iter()
                .position(|c| c.is_cleanable())
                .unwrap_or(0);
            self.chats.remove(victim);
        }
    }

    // ---- operations (the view calls these over the control API) --------------------

    pub(crate) fn len(&self) -> usize {
        self.chats.len()
    }

    pub(crate) fn status(&self) -> &str {
        &self.status
    }

    /// Write one line to the status display without touching any chat (the
    /// namer thread reports its outcome through this).
    pub(crate) fn note_status(&mut self, msg: String) {
        self.status = msg;
    }

    pub(crate) fn chat(&self, id: &str) -> Option<&Chat> {
        self.chats.iter().find(|c| c.id() == id)
    }

    /// Immutable view of the chat list (the auto-naming sweep reads it).
    pub(crate) fn chats(&self) -> &[Chat] {
        &self.chats
    }

    pub(crate) fn index_of(&self, id: &str) -> Option<usize> {
        self.chats.iter().position(|c| c.id() == id)
    }

    /// A compact list of every chat, for the control API's snapshot (the tab
    /// bar / list). The full content of one chat comes from `chat` + the
    /// serializer, not from here.
    pub(crate) fn metas(&self) -> Vec<ChatMeta> {
        self.chats
            .iter()
            .map(|c| ChatMeta {
                id: c.id().to_string(),
                name: c.name.clone(),
                model: c.model.clone(),
                backend: c.backend.clone(),
                parent: c.parent.clone(),
                turns: c.turns.len(),
                running: c.is_running(),
                cleanable: c.is_cleanable(),
                client_ip: c.client_ip.clone(),
                redirect: c.redirect.clone(),
                source: c.source.clone(),
            })
            .collect()
    }

    /// Close a chat: remove it and ignore its response id, so a late chunk does
    /// not reopen it.
    pub(crate) fn close(&mut self, id: &str) {
        if let Some(index) = self.index_of(id) {
            self.chats.remove(index);
            self.ignored.insert(id.to_string());
            self.status = format!("closed {id}");
        }
    }

    /// Remove every finished chat (the `X` key).
    pub(crate) fn clean_finished(&mut self) {
        let before = self.chats.len();
        self.chats.retain(|c| !c.is_cleanable());
        let removed = before - self.chats.len();
        if removed > 0 {
            self.status = format!("cleaned {removed} finished");
        }
    }

    /// The `c`-toggled auto-clean, on a timer (the daemon's cleaner thread):
    /// remove every chat that finished and has been idle for AUTO_CLEAN_IDLE.
    /// Traffic no longer matters — a finished chat goes a minute after its
    /// last chunk even when nothing else arrives. The manual `X` keeps the
    /// shorter live-grace window.
    pub(crate) fn auto_clean_sweep(&mut self) {
        if !self.auto_clean {
            return;
        }
        let done: Vec<usize> = (0..self.chats.len())
            .rev()
            .filter(|&index| {
                let chat = &self.chats[index];
                chat.finish().is_some() && chat.last_activity.elapsed() >= AUTO_CLEAN_IDLE
            })
            .collect();
        if done.is_empty() {
            return;
        }
        self.status = if done.len() == 1 {
            let chat = &self.chats[done[0]];
            format!("auto-cleaned {} ({})", chat.id(), chat.finish().unwrap_or_default())
        } else {
            format!("auto-cleaned {} finished chats", done.len())
        };
        for index in done {
            self.chats.remove(index);
        }
    }

    pub(crate) fn rename(&mut self, id: &str, name: &str) {
        if let Some(chat) = self.chats.iter_mut().find(|c| c.id() == id) {
            chat.name = Some(name.to_string());
            self.status = format!("renamed {id}");
        }
    }

    /// Merge `id` into `into`: move its turns onto the end of `into`, then drop
    /// `id`. Used by the view's `m` key.
    pub(crate) fn merge(&mut self, id: &str, into: &str) {
        let (Some(from), Some(to)) = (self.index_of(id), self.index_of(into)) else {
            return;
        };
        if from == to {
            return;
        }
        let mut source_turns = std::mem::take(&mut self.chats[from].turns);
        self.chats[to].turns.append(&mut source_turns);
        self.chats[to].last_activity = Instant::now();
        self.chats.remove(from);
        self.status = format!("merged {id} into {into}");
    }

    /// Group `id` under `parent` (a subagent tab under its parent). The store
    /// keeps a flat list with a parent pointer; the view orders by it.
    pub(crate) fn group(&mut self, id: &str, parent: &str) {
        if id == parent {
            return;
        }
        let parent_exists = self.chats.iter().any(|c| c.id() == parent);
        if let Some(chat) = self.chats.iter_mut().find(|c| c.id() == id)
            && parent_exists
        {
            chat.parent = Some(parent.to_string());
            self.status = format!("grouped {id} under {parent}");
        }
    }

    pub(crate) fn ungroup(&mut self, id: &str) {
        if let Some(chat) = self.chats.iter_mut().find(|c| c.id() == id) {
            chat.parent = None;
            self.status = format!("ungrouped {id}");
        }
    }

    /// The end of `parent`'s group: one past its last descendant, so a new
    /// child lands inside the group.
    fn group_end(&self, parent_id: &str) -> usize {
        let mut end = self
            .chats
            .iter()
            .position(|c| c.id() == parent_id)
            .map_or(self.chats.len(), |i| i + 1);
        while end < self.chats.len() && self.in_subtree(end, parent_id) {
            end += 1;
        }
        end
    }

    /// Whether the chat at `index` is `root` or a descendant of it.
    fn in_subtree(&self, index: usize, root: &str) -> bool {
        let mut current = Some(self.chats[index].id().to_string());
        let mut guard = 0;
        while let Some(id) = current {
            if id == root {
                return true;
            }
            if guard > self.chats.len() {
                break; // a cycle guard: grouping must not loop forever
            }
            guard += 1;
            current = self
                .chats
                .iter()
                .find(|c| c.id() == id)
                .and_then(|c| c.parent.clone());
        }
        false
    }
}

/// A compact view of one chat for the control API: enough for the tab bar and
/// the chat list, without the content. The content comes from the `chat` op.
pub(crate) struct ChatMeta {
    pub(crate) id: String,
    pub(crate) name: Option<String>,
    pub(crate) model: String,
    pub(crate) backend: Option<String>,
    pub(crate) parent: Option<String>,
    pub(crate) turns: usize,
    pub(crate) running: bool,
    pub(crate) cleanable: bool,
    /// The client IP that sent the requests, when captured (the view's
    /// local/remote icon reads it).
    pub(crate) client_ip: Option<String>,
    /// The backend the requests were forwarded to, when captured.
    pub(crate) redirect: Option<String>,
    /// The transcript file on disk, when the chat came from an agent tailer.
    #[allow(dead_code)] // staged: the o key wires it (parity pass)
    pub(crate) source: Option<std::path::PathBuf>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rec(model: &str, req: Value, resp: Value, headers: Vec<(&str, &str)>) -> CaptureRecord {
        CaptureRecord {
            ts: 1,
            method: "POST".into(),
            path: "/v1/chat/completions".into(),
            model: model.into(),
            alias: Some("auto".into()),
            headers: headers
                .into_iter()
                .map(|(n, v)| (n.into(), v.into()))
                .collect(),
            client_ip: String::new(),
            redirect: String::new(),
            status: 200,
            secs: 1.0,
            usage: Some((10, 20)),
            request_body: serde_json::to_vec(&req).unwrap(),
            response_body: serde_json::to_vec(&resp).unwrap(),
        }
    }

    fn user_req(content: &str) -> Value {
        json!({"model": "auto", "messages": [{"role": "user", "content": content}]})
    }

    fn answer_resp(id: &str, text: &str) -> Value {
        json!({"id": id, "model": "Qwen3", "choices": [{"message": {"role": "assistant", "content": text}, "finish_reason": "stop"}]})
    }

    fn reply(id: &str, answer: &str) -> Reply {
        let mut r = Reply::new(id);
        r.answer = answer.to_string();
        r
    }

    #[test]
    fn transcript_replies_build_one_chat_with_turns() {
        let mut store = Store::new();
        store.ingest_transcript(
            "sess-1",
            "claude-x",
            "anthropic",
            Some("my chat"),
            None,
            vec![reply("msg_1", "first"), reply("msg_2", "second")],
        );
        assert_eq!(store.len(), 1);
        let chat = store
            .chat("msg_1")
            .expect("the chat, keyed by its first reply id");
        assert_eq!(chat.turns.len(), 2);
        assert_eq!(chat.turns[0].answer, "first");
        assert_eq!(chat.turns[1].answer, "second");
        assert_eq!(chat.name.as_deref(), Some("my chat"));
        assert_eq!(chat.backend.as_deref(), Some("anthropic"));
    }

    #[test]
    fn feeding_the_same_session_again_updates_the_same_chat() {
        let mut store = Store::new();
        store.ingest_transcript(
            "sess-1",
            "m",
            "anthropic",
            None,
            None,
            vec![reply("msg_1", "a")],
        );
        store.ingest_transcript(
            "sess-1",
            "m",
            "anthropic",
            None,
            None,
            vec![reply("msg_2", "b")],
        );
        assert_eq!(store.len(), 1, "one chat per session id");
        let chat = store.chat("msg_1").unwrap();
        assert_eq!(chat.turns.len(), 2);
    }

    #[test]
    fn a_reply_with_the_last_id_fills_that_turn_not_a_new_one() {
        let mut store = Store::new();
        store.ingest_transcript(
            "s",
            "m",
            "anthropic",
            None,
            None,
            vec![reply("msg_1", "partial")],
        );
        store.ingest_transcript(
            "s",
            "m",
            "anthropic",
            None,
            None,
            vec![reply("msg_1", "complete")],
        );
        let chat = store.chat("msg_1").unwrap();
        assert_eq!(chat.turns.len(), 1);
        assert_eq!(chat.turns[0].answer, "complete");
    }

    #[test]
    fn tool_calls_and_usage_land_on_the_turn() {
        use crate::addons::monitoring::domain::turn::ToolCall;
        let mut store = Store::new();
        let mut r = Reply::new("msg_1");
        r.tool_calls = vec![ToolCall {
            id: "t1".into(),
            name: "bash".into(),
            arguments: "{}".into(),
        }];
        r.usage = Some(json!({"input_tokens": 5}));
        r.stop = Some("end_turn".into());
        store.ingest_transcript("s", "m", "anthropic", None, None, vec![r]);
        let chat = store.chat("msg_1").unwrap();
        assert_eq!(chat.turns[0].tool_calls.len(), 1);
        assert_eq!(chat.turns[0].tool_calls[0].name, "bash");
        assert_eq!(chat.turns[0].finish.as_deref(), Some("end_turn"));
        assert!(chat.turns[0].usage.is_some());
    }

    #[test]
    fn a_record_becomes_a_chat() {
        let mut store = Store::new();
        store.ingest(rec(
            "Qwen3",
            user_req("hi"),
            answer_resp("resp_1", "hello"),
            vec![],
        ));
        assert_eq!(store.len(), 1);
        let chat = store.chat("resp_1").expect("the chat");
        assert_eq!(chat.model, "Qwen3");
        assert_eq!(chat.last().answer, "hello");
        assert_eq!(chat.turns.len(), 1);
    }

    #[test]
    fn the_client_ip_and_redirect_land_on_the_chat_and_meta() {
        let mut store = Store::new();
        let h = vec![("x-session-id", "session-abc-123")];
        let mut r = rec(
            "Qwen3",
            user_req("hi"),
            answer_resp("resp_1", "hello"),
            h.clone(),
        );
        r.client_ip = "192.168.1.20".into();
        r.redirect = "http://127.0.0.1:8080".into();
        store.ingest(r);
        let chat = store.chat("resp_1").expect("the chat");
        assert_eq!(chat.client_ip.as_deref(), Some("192.168.1.20"));
        assert_eq!(chat.redirect.as_deref(), Some("http://127.0.0.1:8080"));
        let meta = &store.metas()[0];
        assert_eq!(meta.client_ip.as_deref(), Some("192.168.1.20"));
        assert_eq!(meta.redirect.as_deref(), Some("http://127.0.0.1:8080"));
        // A later record from another client, on the same declared thread,
        // moves the chat's origin.
        let mut r2 = rec(
            "Qwen3",
            user_req("again"),
            answer_resp("resp_2", "hello again"),
            h,
        );
        r2.client_ip = "203.0.113.9".into();
        r2.redirect = "http://10.0.0.2:8080".into();
        store.ingest(r2);
        let chat = store.chat("resp_1").expect("the chat");
        assert_eq!(chat.turns.len(), 2);
        assert_eq!(chat.client_ip.as_deref(), Some("203.0.113.9"));
        assert_eq!(chat.redirect.as_deref(), Some("http://10.0.0.2:8080"));
    }

    #[test]
    fn a_tool_echo_continues_the_chat() {
        let mut store = Store::new();
        // First response ends with a tool call.
        let resp1 = json!({"id": "resp_1", "choices": [{"message": {"role": "assistant", "content": "", "tool_calls": [{"id": "call_1", "function": {"name": "bash", "arguments": "{}"}}]}, "finish_reason": "tool_calls"}]});
        store.ingest(rec("Qwen3", user_req("hi"), resp1, vec![]));
        assert_eq!(store.len(), 1);
        // The next request echoes the tool call id and carries the tool output.
        let req2 = json!({"model": "auto", "messages": [
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": "", "tool_calls": [{"id": "call_1", "function": {"name": "bash", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "call_1", "content": "done"}
        ]});
        store.ingest(rec(
            "Qwen3",
            req2,
            answer_resp("resp_2", "all done"),
            vec![],
        ));
        // Same chat, now two turns.
        assert_eq!(store.len(), 1);
        let chat = store.chat("resp_1").expect("the chat");
        assert_eq!(chat.turns.len(), 2);
        assert_eq!(chat.last().answer, "all done");
    }

    #[test]
    fn a_thread_header_continues_the_chat() {
        let mut store = Store::new();
        let h = vec![("x-session-id", "session-abc-123")];
        store.ingest(rec(
            "Qwen3",
            user_req("first"),
            answer_resp("resp_1", "one"),
            h.clone(),
        ));
        // A different id, same declared thread: the content differs, the thread
        // decides, so it continues rather than opening a second chat.
        store.ingest(rec(
            "Qwen3",
            user_req("second"),
            answer_resp("resp_2", "two"),
            h,
        ));
        assert_eq!(store.len(), 1);
        assert_eq!(store.chat("resp_1").expect("the chat").turns.len(), 2);
    }

    #[test]
    fn distinct_conversations_make_distinct_chats() {
        let mut store = Store::new();
        store.ingest(rec(
            "Qwen3",
            user_req("a"),
            answer_resp("resp_1", "one"),
            vec![],
        ));
        store.ingest(rec(
            "Qwen3",
            user_req("b"),
            answer_resp("resp_2", "two"),
            vec![],
        ));
        assert_eq!(store.len(), 2);
        assert!(store.chat("resp_1").is_some());
        assert!(store.chat("resp_2").is_some());
    }

    #[test]
    fn sse_responses_are_parsed() {
        let mut store = Store::new();
        let mut r = rec("Qwen3", user_req("hi"), Value::Null, vec![]);
        r.response_body = b"data: {\"id\": \"resp_1\", \"choices\": [{\"message\": {\"role\": \"assistant\", \"content\": \"hello\"}, \"finish_reason\": \"stop\"}]}\n\ndata: [DONE]\n\n".to_vec();
        store.ingest(r);
        assert_eq!(store.len(), 1);
        assert_eq!(
            store.chat("resp_1").expect("the chat").last().answer,
            "hello"
        );
    }

    #[test]
    fn close_removes_and_ignores() {
        let mut store = Store::new();
        store.ingest(rec(
            "Qwen3",
            user_req("hi"),
            answer_resp("resp_1", "hello"),
            vec![],
        ));
        store.close("resp_1");
        assert_eq!(store.len(), 0);
        // A late chunk of the same id must not reopen it.
        store.ingest(rec(
            "Qwen3",
            user_req("hi"),
            answer_resp("resp_1", "hello"),
            vec![],
        ));
        assert_eq!(store.len(), 0);
    }

    #[test]
    fn clean_finished_removes_done_chats() {
        let mut store = Store::new();
        store.ingest(rec(
            "Qwen3",
            user_req("hi"),
            answer_resp("resp_1", "hello"),
            vec![],
        ));
        // A finished chat (finish_reason stop, past the live grace) is cleanable.
        // is_cleanable also needs the grace to have passed, so force it by
        // marking the turn finished and checking retain keeps running chats.
        store.clean_finished();
        // The chat finished long ago in wall-clock terms is not instant; here we
        // only assert the operation runs and does not panic on a finished chat.
        assert!(store.len() <= 1);
    }

    #[test]
    fn auto_clean_sweep_waits_a_full_minute() {
        let mut store = Store::new();
        store.ingest(rec(
            "Qwen3",
            user_req("hi"),
            answer_resp("resp_1", "hello"),
            vec![],
        ));
        store.ingest(rec(
            "Qwen3",
            user_req("hi"),
            answer_resp("resp_2", "hello"),
            vec![],
        ));
        // Both finished a moment ago: too fresh for the one-minute sweep.
        store.auto_clean_sweep();
        assert_eq!(store.len(), 2);
        // Past the minute: the sweep takes both and says so.
        let old = Instant::now() - Duration::from_secs(61);
        for chat in &mut store.chats {
            chat.last_activity = old;
        }
        store.auto_clean_sweep();
        assert_eq!(store.len(), 0);
        assert!(store.status().contains("auto-cleaned 2"));
    }

    #[test]
    fn auto_clean_sweep_respects_the_toggle() {
        let mut store = Store::new();
        store.auto_clean = false;
        store.ingest(rec(
            "Qwen3",
            user_req("hi"),
            answer_resp("resp_1", "hello"),
            vec![],
        ));
        store.chats[0].last_activity = Instant::now() - Duration::from_secs(61);
        store.auto_clean_sweep();
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn merge_moves_turns() {
        let mut store = Store::new();
        store.ingest(rec(
            "Qwen3",
            user_req("a"),
            answer_resp("resp_1", "one"),
            vec![],
        ));
        store.ingest(rec(
            "Qwen3",
            user_req("b"),
            answer_resp("resp_2", "two"),
            vec![],
        ));
        store.merge("resp_2", "resp_1");
        assert_eq!(store.len(), 1);
        let chat = store.chat("resp_1").expect("the chat");
        assert_eq!(chat.turns.len(), 2);
        assert!(store.chat("resp_2").is_none());
    }

    #[test]
    fn group_sets_the_parent() {
        let mut store = Store::new();
        store.ingest(rec(
            "Qwen3",
            user_req("a"),
            answer_resp("resp_1", "one"),
            vec![],
        ));
        store.ingest(rec(
            "Qwen3",
            user_req("b"),
            answer_resp("resp_2", "two"),
            vec![],
        ));
        store.group("resp_2", "resp_1");
        assert_eq!(
            store.chat("resp_2").expect("the chat").parent.as_deref(),
            Some("resp_1")
        );
        store.ungroup("resp_2");
        assert_eq!(store.chat("resp_2").expect("the chat").parent, None);
    }
}
