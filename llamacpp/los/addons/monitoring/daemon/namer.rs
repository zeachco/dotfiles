// Naming a chat with a local model, asked over an OpenAI-compatible endpoint.
//
// Port of sniff_llms's namer. The difference: sniff asked its own endpoint
// with a hand-rolled HTTP client; los asks the router through its existing
// std-only HTTP client (`crate::http`). The prompt, the endpoint knobs, and
// the answer parsing are the same. Daemon-side: std + serde_json + los's http.
//
// The endpoint and model come from `LOS_NAMER_URL` (default los's own request
// path, http://127.0.0.1:7080) and `LOS_NAMER` (default `auto`, the router's
// "pick a loaded model" name), read at every call so an edit applies at once.

use std::env;
use std::time::Duration;

use serde_json::{Value, json};

use crate::addons::monitoring::domain::{chat::Chat, json::str_field};
use crate::http;

/// How much of the conversation's two ends the namer gets to read.
const NAME_HEAD_CHARS: usize = 100;
const NAME_TAIL_CHARS: usize = 1000;

/// The endpoint asked when `LOS_NAMER_URL` is not set: los's own request path,
/// which resolves `auto` to a model it holds loaded.
const DEFAULT_URL: &str = "http://127.0.0.1:7080";
/// The model asked when `LOS_NAMER` is not set.
const DEFAULT_MODEL: &str = "auto";
/// Tokens the answer may use. A thinking model spends part of the budget on
/// reasoning before it writes the name, so this is well above 2-6 words.
const MAX_TOKENS: u64 = 256;
/// One timeout for the whole call: connecting to loopback is quick, but the
/// answer may take a while (a router that holds no model loads one first).
const TIMEOUT: Duration = Duration::from_secs(30);

/// The prompt: the first user message's head, then the conversation's tail.
pub(crate) fn name_prompt(c: &Chat) -> String {
    let first_user = c
        .turns
        .first()
        .and_then(|t| t.request.as_ref())
        .and_then(|r| r.get("messages"))
        .and_then(Value::as_array)
        .and_then(|msgs| msgs.iter().find(|m| str_field(m, "role") == Some("user")))
        .and_then(|m| str_field(m, "content"))
        .map(|s| first_chars(s, NAME_HEAD_CHARS))
        .unwrap_or_default();
    let tail = last_chars(&c.last().answer, NAME_TAIL_CHARS);
    format!(
        "Name this chat conversation in 2-6 words. Reply with ONLY the name, no quotes, no trailing punctuation.\n\nFirst user message (first {NAME_HEAD_CHARS} chars):\n{first_user}\n\nEnd of conversation (last {NAME_TAIL_CHARS} chars):\n{tail}"
    )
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
    })
    .to_string();
    let url = completions_url(url);
    let resp =
        http::request("POST", &url, Some(&body), TIMEOUT).map_err(|e| format!("{url}: {e}"))?;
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

/// The last `n` characters of `s` (a char count, not bytes).
fn last_chars(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    let start = chars.len().saturating_sub(n);
    chars[start..].iter().collect()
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
    fn the_prompt_carries_the_first_user_head_and_the_tail() {
        let c = chat_with("the first user message", "the end of the conversation");
        let p = name_prompt(&c);
        assert!(p.contains("the first user message"), "{p}");
        assert!(p.contains("the end of the conversation"), "{p}");
        assert!(p.contains("2-6 words"), "{p}");
    }

    #[test]
    fn the_prompt_trims_long_ends() {
        let long_user = "u".repeat(500);
        let long_tail = "t".repeat(5000);
        let c = chat_with(&long_user, &long_tail);
        let p = name_prompt(&c);
        // The head is capped at NAME_HEAD_CHARS, the tail at NAME_TAIL_CHARS.
        assert!(p.contains(&"u".repeat(NAME_HEAD_CHARS)), "head capped: {p}");
        assert!(!p.contains(&"u".repeat(NAME_HEAD_CHARS + 1)), "head capped");
        assert!(p.contains(&"t".repeat(NAME_TAIL_CHARS)), "tail kept");
        assert!(!p.contains(&"t".repeat(NAME_TAIL_CHARS + 1)), "tail capped");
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
        assert_eq!(last_chars("héllo", 2), "lo");
    }
}
