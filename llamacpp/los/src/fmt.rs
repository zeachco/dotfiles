// Display helpers shared by the CLI, the herdr reporter and the TUI: the same
// model id shortening and the same byte figure, so a tab label, a sidebar row,
// `los status` and the TUI never disagree about how a name is cut or a size
// is shown.

/// The model id for a tight line: a trailing "-GGUF" and "-it" dropped, then
/// truncated with an ellipsis at `width` chars (counted in chars, not bytes).
/// The suffixes are stripped from the END of the id only: "-it" or "-GGUF"
/// sitting mid-id is part of the name, not a suffix.
pub fn short(model_id: &str, width: usize) -> String {
    let mut name = model_id;
    if let Some(s) = name.strip_suffix("-GGUF") {
        name = s;
    }
    if let Some(s) = name.strip_suffix("-it") {
        name = s;
    }
    if name.chars().count() <= width {
        name.to_string()
    } else {
        let cut: String = name.chars().take(width.saturating_sub(1)).collect();
        format!("{cut}\u{2026}")
    }
}

/// Bytes as "N.N GiB", or "?" for zero (an unknown size): the one figure the
/// TUI rows, the preview and the swap warning share.
pub fn gib(b: u64) -> String {
    if b == 0 {
        "?".into()
    } else {
        format!("{:.1} GiB", b as f64 / (1u64 << 30) as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::{gib, short};

    #[test]
    fn drops_suffixes_and_keeps_short_ids() {
        assert_eq!(short("qwen3.8-GGUF", 24), "qwen3.8");
        assert_eq!(short("gemma-4-it", 24), "gemma-4");
        assert_eq!(short("gemma-4-E2B-it-GGUF", 24), "gemma-4-E2B");
        assert_eq!(short("glm-5.2", 24), "glm-5.2");
    }

    #[test]
    fn keeps_mid_id_substrings_intact() {
        // "-it" mid-id is part of the name, not a suffix to drop.
        assert_eq!(short("qwen3-4B-it-chat", 24), "qwen3-4B-it-chat");
        assert_eq!(short("unit-test-model", 24), "unit-test-model");
    }

    #[test]
    fn truncates_with_an_ellipsis_at_the_width() {
        let s = short("very-long-model-identifier-name", 10);
        assert_eq!(s.chars().count(), 10);
        assert!(s.ends_with('\u{2026}'));
    }

    #[test]
    fn gib_shows_one_decimal_and_a_question_for_zero() {
        assert_eq!(gib(0), "?");
        assert_eq!(gib(1 << 30), "1.0 GiB");
        assert_eq!(gib(3 * (1u64 << 30) + (1u64 << 29)), "3.5 GiB");
    }
}
