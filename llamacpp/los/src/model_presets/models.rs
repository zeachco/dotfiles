// The per-model side of the presets: the classification (does this model run
// alone, is it the primary one, or a companion?) and the normalized defaults
// for each family. Everything that used to live as hand-tuned numbers in
// models.ini is expressed here as portable tweaks on the base Preset: cache
// type, DRY settings, slot count, sleep, ubatch. The absolute context and
// pool sizes are never hardcoded -- the advisor computes them from the
// machine's memory and the GGUF header.

use super::{ModelClass, Preset};

/// The model class from its weight size against the box: a model that takes
/// two thirds of the memory or more runs alone; a tiny one (a tenth or less,
/// or the gemma4 vision/fan-out family) is a companion; the rest is a
/// primary model.
pub fn classify(arch: &str, weights: u64, total: u64) -> ModelClass {
    if total > 0 && weights.saturating_mul(3) >= total.saturating_mul(2) {
        return ModelClass::Solo;
    }
    if arch == "gemma4" {
        return ModelClass::Companion;
    }
    if total > 0 && weights.saturating_mul(10) <= total {
        return ModelClass::Companion;
    }
    ModelClass::Primary
}

/// How many parallel slots the machine should plan for: the model's
/// preference, capped by the total memory on a small box (fewer concurrent
/// streams are worth planning when the whole machine is small).
pub fn scale_slots(want: u32, total: u64) -> u32 {
    let gib = total >> 30;
    let cap = if gib == 0 {
        want
    } else if gib < 24 {
        2
    } else if gib < 64 {
        4
    } else {
        16
    };
    want.clamp(1, cap.max(1))
}

/// The default tweaks for a model family, layered on the base preset:
///
/// - qwen4exp (Qwen4-35B-A3B, Qwen3.8-Flash-Next): 6 slots, DRY sampling to
///   break the "/////" thinking loop the family hit;
/// - qwen35 (Qwen3.8-27B): 6 slots (the daily driver with parallel agents);
/// - deepseek2 (GLM-4.7-Flash, the fan-out model): 8 slots, cache-reuse 256,
///   ubatch 512 so one slot's ingest shortens the shared decode step;
/// - gemma4 (vision, fan-out, OCR): 4 slots, a shorter idle sleep;
/// - deepseek4 (DeepSeek-V4-Flash): 2 slots, small cache-ram, no warmup.
///
/// A solo model always gets no-warmup (large models hit allocator failures
/// during graph warmup) and at most 4 slots. Everything is a default the
/// user can override in the written section.
pub fn defaults_for(arch: &str, _id: &str, class: ModelClass, total: u64) -> Preset {
    let mut p = Preset::base();
    match arch {
        "qwen4exp" => {
            p.slots = Some(6);
            p.dry_multiplier = Some(0.8);
            p.dry_allowed_length = Some(24);
            p.dry_penalty_last_n = Some(1024);
        }
        "qwen35" => {
            p.slots = Some(6);
        }
        "deepseek2" => {
            p.slots = Some(8);
            p.cache_reuse = Some(256);
            p.ubatch_size = Some(512);
        }
        "gemma4" => {
            p.slots = Some(4);
            p.sleep_idle_seconds = Some(600);
        }
        "deepseek4" => {
            p.slots = Some(2);
            p.cache_ram = Some(4096);
        }
        _ => {}
    }
    if class == ModelClass::Solo {
        p.no_warmup = Some(true);
        p.slots = Some(p.slots.unwrap_or(4).min(4));
    }
    p.slots = Some(scale_slots(p.slots.unwrap_or(4), total));
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gb() -> u64 {
        1u64 << 30
    }

    #[test]
    fn the_class_follows_the_weight_size_and_the_known_families() {
        let total = 126 * gb();
        assert_eq!(classify("deepseek4", 91 * gb(), total), ModelClass::Solo);
        assert_eq!(classify("qwen4exp", 31 * gb(), total), ModelClass::Primary);
        assert_eq!(classify("qwen35", 15 * gb(), total), ModelClass::Primary);
        assert_eq!(classify("gemma4", 3 * gb(), total), ModelClass::Companion);
        assert_eq!(classify("llama", 6 * gb(), total), ModelClass::Companion);
        // Unknown memory (0): never Solo or Companion by ratio.
        assert_eq!(classify("llama", 6 * gb(), 0), ModelClass::Primary);
    }

    #[test]
    fn the_tweaks_are_the_normalized_ones_from_models_ini() {
        let total = 126 * gb();
        let q4 = defaults_for(
            "qwen4exp",
            "Qwen4-35B-A3B-Q4_K_M",
            ModelClass::Primary,
            total,
        );
        assert_eq!(q4.slots, Some(6));
        assert_eq!(q4.dry_multiplier, Some(0.8));
        assert_eq!(q4.dry_allowed_length, Some(24));
        assert_eq!(q4.dry_penalty_last_n, Some(1024));
        assert_eq!(q4.cache_type_k.as_deref(), Some("q8_0"));
        assert_eq!(q4.sleep_idle_seconds, Some(1800));
        assert_eq!(q4.context, None, "context stays advisor-computed");

        let glm = defaults_for("deepseek2", "GLM-4.7-Flash", ModelClass::Companion, total);
        assert_eq!(glm.slots, Some(8));
        assert_eq!(glm.ubatch_size, Some(512));
        assert_eq!(glm.cache_reuse, Some(256));

        let gemma = defaults_for("gemma4", "gemma-4-E2B-it", ModelClass::Companion, total);
        assert_eq!(gemma.slots, Some(4));
        assert_eq!(gemma.sleep_idle_seconds, Some(600));

        // A solo model of the qwen4exp family drops to 4 slots and no-warmup.
        let flash = defaults_for("qwen4exp", "Qwen3.8-Flash-Next", ModelClass::Solo, total);
        assert_eq!(flash.slots, Some(4));
        assert_eq!(flash.no_warmup, Some(true));
        // ... but the portable tweaks stay.
        assert_eq!(flash.dry_multiplier, Some(0.8));
    }

    #[test]
    fn a_small_box_plans_fewer_slots() {
        let total = 16 * gb();
        let p = defaults_for("qwen35", "Qwen3.8-27B", ModelClass::Primary, total);
        assert_eq!(p.slots, Some(2), "16 GiB: at most 2 slots");
        let p = defaults_for("qwen35", "Qwen3.8-27B", ModelClass::Primary, 48 * gb());
        assert_eq!(p.slots, Some(4), "48 GiB: at most 4 slots");
        let p = defaults_for("qwen35", "Qwen3.8-27B", ModelClass::Primary, 126 * gb());
        assert_eq!(p.slots, Some(6));
        // Unknown total: keep the family preference.
        let p = defaults_for("qwen35", "Qwen3.8-27B", ModelClass::Primary, 0);
        assert_eq!(p.slots, Some(6));
    }
}
