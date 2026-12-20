// Display helpers shared by the CLI, the herdr reporter and the TUI: the same
// model id shortening, the same byte figure, the same GPU readout and the same
// slot count, so a tab label, a sidebar row and `los status` never disagree
// about how a name is cut, a size is shown, or a number is labelled.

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

/// The GPU readout in one canonical form: "temp 45C", "gpu 12%", "mem 30%".
/// Each part appears only where the probe has a number (macOS has no GTT, so
/// there it is usually empty or temp-only). The CLI status and the herdr
/// sidebar share this; the TUI header has its own styled layout.
pub fn gpu_bits(gpu: &crate::gpu::Gpu) -> Vec<String> {
    let mut bits: Vec<String> = Vec::new();
    if let Some(t) = gpu.temp_c {
        bits.push(format!("temp {t}C"));
    }
    if let Some(b) = gpu.busy_pct {
        bits.push(format!("gpu {b}%"));
    }
    if let (Some(used), Some(total)) = (gpu.gtt_used, gpu.gtt_total)
        && total > 0
    {
        bits.push(format!("mem {}%", 100 * used / total));
    }
    bits
}

/// Slot occupancy as "busy/total", or an en dash when the model reports no
/// slots: the one figure the CLI rows and the herdr sidebar share.
pub fn slot_count(busy: usize, total: usize) -> String {
    if total > 0 {
        format!("{busy}/{total}")
    } else {
        "\u{2013}".into()
    }
}

#[cfg(test)]
mod tests {
    use super::{gib, gpu_bits, short, slot_count};
    use crate::gpu::Gpu;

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

    #[test]
    fn gpu_bits_show_only_what_the_probe_has() {
        let gpu = Gpu {
            temp_c: Some(45),
            busy_pct: Some(12),
            gtt_used: Some(3 * (1u64 << 30)),
            gtt_total: Some(10 * (1u64 << 30)),
        };
        assert_eq!(gpu_bits(&gpu), ["temp 45C", "gpu 12%", "mem 30%"]);
        // macOS: no GTT, no busy -- temp only.
        assert_eq!(gpu_bits(&Gpu::default()), Vec::<String>::new());
        assert_eq!(
            gpu_bits(&Gpu {
                temp_c: Some(40),
                ..Gpu::default()
            }),
            ["temp 40C"]
        );
        // A zero-size GTT window is not a percentage.
        assert_eq!(
            gpu_bits(&Gpu {
                gtt_used: Some(5),
                gtt_total: Some(0),
                ..Gpu::default()
            }),
            Vec::<String>::new()
        );
    }

    #[test]
    fn slot_count_is_busy_over_total_or_a_dash() {
        assert_eq!(slot_count(2, 4), "2/4");
        assert_eq!(slot_count(0, 0), "\u{2013}");
    }
}
