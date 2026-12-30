// Naming a chat with a local model, asked over an OpenAI-compatible endpoint.
//
// Port of sniff_llms's namer. The difference: sniff asked its own endpoint
// with a hand-rolled HTTP client; los asks the router through its existing
// std-only HTTP client (`crate::http`). The prompt, the endpoint knobs, and
// the answer parsing are the same. Daemon-side: std + serde_json + los's http.
//
// The endpoint and model come from `LOS_NAMER_URL` (default los's own request
// path, http://127.0.0.1:7080) and `LOS_NAMER` (default `auto-small`, the
// light tier = gemma-4-E2B), read at every call so an edit applies at once.

use std::env;
use std::time::Duration;

use serde_json::{Value, json};

use crate::addons::monitoring::domain::{
    chat::Chat,
    json::{request_messages, str_field},
};
use crate::http;

/// The whole naming prompt stays under this token budget. The light model's
/// per-slot context is 8192 (gemma-4-E2B); the 4-chars-per-token estimate
/// below undercounts dense content (code runs ~2 chars/token), so 3k tokens
/// of budget is 12k chars, which is ~6k tokens even at that density -- the
/// answer (256) still fits under the slot context.
const NAME_TOKEN_BUDGET: usize = 3000;
/// Token estimate used across the code: about 4 characters per token.
const CHARS_PER_TOKEN: usize = 4;
/// Most other-tab names listed for distinctness, so the list cannot eat the
/// whole budget when many tabs are open.
const MAX_OTHERS: usize = 40;

/// The endpoint asked when `LOS_NAMER_URL` is not set: los's own request path,
/// which resolves `auto` to a model it holds loaded.
const DEFAULT_URL: &str = "http://127.0.0.1:7080";
/// The model asked when `LOS_NAMER` is not set: the light tier (gemma-4-E2B).
/// A tier never cold-loads, so naming only happens while the light model is
/// resident; otherwise the router answers tier_empty and the caller skips.
const DEFAULT_MODEL: &str = "auto-small";
/// Tokens the answer may use. The request asks a reasoning model to answer
/// without thinking (see run_namer), so the name arrives in a handful of
/// tokens; the rest is headroom for a model that thinks anyway.
const MAX_TOKENS: u64 = 256;
/// One timeout for the whole call: connecting to loopback is quick, but the
/// answer may take a while (a router that holds no model loads one first).
const TIMEOUT: Duration = Duration::from_secs(30);

/// The prompt: an instruction (1-5 words, distinct from the other tabs), the
/// other tabs' names, then the first user message cut to the token budget.
pub(crate) fn name_prompt(c: &Chat, others: &[String]) -> String {
    let input = first_user_text(c);
    let fixed = format!(
        "You name coding-session tabs. Reply with ONLY a short name: 1 to 5 \
words, no quotes, no punctuation at the end, in the same language as the \
message. It must be distinct from these existing tab names:\n{}\n\n\
The session's first user message:\n",
        others_block(others)
    );
    let room = (NAME_TOKEN_BUDGET * CHARS_PER_TOKEN).saturating_sub(fixed.chars().count());
    format!("{fixed}{}", first_chars(&input, room))
}

/// The first user message's text, whether the content is a plain string or an
/// array of `{type:text}` parts (pi and other clients send the array shape).
fn first_user_text(c: &Chat) -> String {
    let Some(messages) = c
        .turns
        .first()
        .and_then(|t| t.request.as_ref())
        .and_then(request_messages)
    else {
        return String::new();
    };
    messages
        .iter()
        .find(|m| str_field(m, "role") == Some("user"))
        .and_then(|m| m.get("content"))
        .map(content_text)
        .unwrap_or_default()
}

/// A message's content as text: a string, or the joined `text` of an array.
fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The other tabs' names as a bullet list, capped so it cannot eat the budget.
fn others_block(others: &[String]) -> String {
    if others.is_empty() {
        return "(none yet)".to_string();
    }
    others
        .iter()
        .take(MAX_OTHERS)
        .map(|n| format!("- {}", first_chars(n, 40)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The endpoint and the model the namer asks, read at every call.
pub(crate) fn namer_config() -> (String, String) {
    (
        env::var("LOS_NAMER_URL").unwrap_or_else(|_| DEFAULT_URL.to_owned()),
        env::var("LOS_NAMER").unwrap_or_else(|_| DEFAULT_MODEL.to_owned()),
    )
}

/// The chat-completion URL: the base with a trailing `/` or `/v1` trimmed,
/// then `/v1/chat/completions`.
fn completions_url(base: &str) -> String {
    let base = base.trim_end_matches('/');
    let base = base.strip_suffix("/v1").unwrap_or(base);
    format!("{base}/v1/chat/completions")
}

/// The name in a chat-completion answer: the first non-empty line of
/// `choices[0].message.content`, trimmed. A thinking model may put its
/// reasoning in a sibling field; only the content names the chat.
pub(crate) fn name_from_answer(answer: &Value) -> Result<String, String> {
    let content = answer
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    content
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "the namer model returned no text".to_owned())
}

/// Ask the namer endpoint for a short name of the prompt. It runs on the
/// naming thread; the error is a sentence for the status line.
pub(crate) fn run_namer(url: &str, model: &str, prompt: &str) -> Result<String, String> {
    let body = json!({
        "model": model,
        "messages": [{ "role": "user", "content": prompt }],
        "max_tokens": MAX_TOKENS,
        "temperature": 0,
        // Ask a reasoning model (gemma-4-E2B, Qwen3, R1 distills) to answer
        // directly. Left to think it spends the whole token budget on
        // reasoning_content and returns an empty content, so the name never
        // arrives. Templates that do not use the flag ignore it, so this is
        // safe for every endpoint.
        "chat_template_kwargs": { "enable_thinking": false },
    })
    .to_string();
    let url = completions_url(url);
    // The marker keeps the proxy from capturing this request as a chat: the
    // call is internal housekeeping, not a session, and without the marker
    // every naming request would add an unnamed auto-small tab to the view.
    let resp = http::request_with_headers(
        "POST",
        &url,
        Some(&body),
        TIMEOUT,
        &[("X-Los-Namer", "1")],
    )
    .map_err(|e| format!("{url}: {e}"))?;
    if !resp.ok() {
        return Err(format!("{url}: HTTP {}", resp.status));
    }
    let answer: Value =
        serde_json::from_str(&resp.body).map_err(|_| format!("{url}: the answer is not JSON"))?;
    name_from_answer(&answer)
}

/// The first `n` characters of `s` (a char count, not bytes).
fn first_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::addons::monitoring::domain::turn::Turn;

    fn chat_with(first_user: &str, tail: &str) -> Chat {
        let mut c = Chat::new(
            "t1".into(),
            Some(json!({"messages": [{"role": "user", "content": first_user}]})),
            "m".into(),
            "los".into(),
            None,
            None,
        );
        c.turns.push(Turn::new("t2".into(), None));
        c.turns[1].answer = tail.to_string();
        c
    }

    #[test]
    fn the_prompt_asks_one_to_five_words_and_lists_other_tabs() {
        let c = chat_with("the first user message", "tail");
        let p = name_prompt(&c, &["existing tab".to_string(), "other".to_string()]);
        assert!(p.contains("1 to 5 words"), "{p}");
        assert!(p.contains("existing tab"), "{p}");
        assert!(p.contains("the first user message"), "{p}");
    }

    #[test]
    fn the_prompt_reads_array_content() {
        let request = json!({"messages": [
            {"role": "user", "content": [{"type": "text", "text": "array content here"}]}
        ]});
        let mut c = Chat::new(
            "t1".into(),
            Some(request),
            "m".into(),
            "los".into(),
            None,
            None,
        );
        c.turns.push(Turn::new("t2".into(), None));
        let p = name_prompt(&c, &[]);
        assert!(p.contains("array content here"), "{p}");
    }

    #[test]
    fn the_prompt_stays_under_the_token_budget() {
        let long = "u".repeat(100_000);
        let c = chat_with(&long, "t");
        let p = name_prompt(&c, &["x".repeat(200)]);
        assert!(
            p.chars().count() <= NAME_TOKEN_BUDGET * CHARS_PER_TOKEN,
            "over budget: {}",
            p.chars().count()
        );
    }

    #[test]
    fn the_name_is_the_first_non_empty_line_of_the_content() {
        let a = json!({"choices": [{"message": {"content": "\n  My Great Name  \nsecond"}}]});
        assert_eq!(name_from_answer(&a).unwrap(), "My Great Name");
        let empty = json!({"choices": []});
        assert!(name_from_answer(&empty).is_err(), "no content is an error");
    }

    #[test]
    fn the_url_takes_a_base_with_or_without_v1() {
        assert_eq!(
            completions_url("http://x:7080"),
            "http://x:7080/v1/chat/completions"
        );
        assert_eq!(
            completions_url("http://x:7080/v1"),
            "http://x:7080/v1/chat/completions"
        );
        assert_eq!(
            completions_url("http://x:7080/"),
            "http://x:7080/v1/chat/completions"
        );
    }

    #[test]
    fn char_slices_count_chars_not_bytes() {
        assert_eq!(first_chars("héllo", 3), "hél");
    }
}
