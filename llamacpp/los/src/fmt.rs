// Display helpers shared by the CLI and the herdr reporter: the same model id
// shortening, so a tab label, a sidebar row and `los status` never disagree
// about how a name is cut.

/// The model id for a tight line: "-GGUF" and "-it" dropped, then truncated
/// with an ellipsis at `width` chars (counted in chars, not bytes).
pub fn short(model_id: &str, width: usize) -> String {
    let name = model_id.replace("-GGUF", "").replace("-it", "");
    if name.chars().count() <= width {
        name
    } else {
        let cut: String = name.chars().take(width.saturating_sub(1)).collect();
        format!("{cut}\u{2026}")
    }
}

#[cfg(test)]
mod tests {
    use super::short;

    #[test]
    fn drops_suffixes_and_keeps_short_ids() {
        assert_eq!(short("qwen3.8-GGUF", 24), "qwen3.8");
        assert_eq!(short("gemma-4-it", 24), "gemma-4");
        assert_eq!(short("glm-5.2", 24), "glm-5.2");
    }

    #[test]
    fn truncates_with_an_ellipsis_at_the_width() {
        let s = short("very-long-model-identifier-name", 10);
        assert_eq!(s.chars().count(), 10);
        assert!(s.ends_with('\u{2026}'));
    }
}