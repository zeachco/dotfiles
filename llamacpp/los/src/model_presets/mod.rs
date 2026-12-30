// Model presets: one base struct shared by every preset, the per-model
// defaults (models.rs), the GGUF header reader (gguf.rs), and the
// resources-aware advisor that proposes the configurations a model can run
// with on this box (specs/model-presets.md, specs/huggingface.md).
//
// Everything here is pure logic: the caller passes the live budgets in
// (`Resources`) and does the I/O (the HF byte-range fetch, the local file
// read, writing the preset ini). The plan and the section text are the same
// for the HF download wizard and the TUI's configure-preset action.

pub mod gguf;
pub mod models;

use serde::{Deserialize, Serialize};

pub use gguf::GgufMeta;

/// Every preset -- the base default, a per-model tweak, a wizard option -- is
/// this struct. `None` means "not set here": `section_text` omits the key and
/// the router inherits it from `[*]`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    /// `c`: the context pool across all slots.
    #[serde(default)]
    pub context: Option<u64>,
    /// `np`: the parallel slots.
    #[serde(default)]
    pub slots: Option<u32>,
    /// `kv-unified`: one shared KV pool instead of fixed c/np partitions.
    #[serde(default)]
    pub kv_unified: Option<bool>,
    /// `kv-unified-per-slot`: per-slot ceiling inside the shared pool; this
    /// is the window `llamacpp-sync` and the audit read as the context.
    #[serde(default)]
    pub kv_unified_per_slot: Option<u64>,
    #[serde(default)]
    pub cache_type_k: Option<String>,
    #[serde(default)]
    pub cache_type_v: Option<String>,
    /// `cache-ram`, in MiB.
    #[serde(default)]
    pub cache_ram: Option<u64>,
    #[serde(default)]
    pub sleep_idle_seconds: Option<u64>,
    #[serde(default)]
    pub spec_type: Option<String>,
    #[serde(default)]
    pub ngl: Option<u32>,
    #[serde(default)]
    pub dry_multiplier: Option<f32>,
    #[serde(default)]
    pub dry_allowed_length: Option<u32>,
    #[serde(default)]
    pub dry_penalty_last_n: Option<u32>,
    #[serde(default)]
    pub cache_reuse: Option<u32>,
    #[serde(default)]
    pub ubatch_size: Option<u32>,
    #[serde(default)]
    pub no_warmup: Option<bool>,
}

impl Preset {
    /// The portable base every model starts from. The KV cache defaults to
    /// q8_0 (half the f16 cost, no measurable quality delta in agent use) and
    /// can be overridden per model; `c` is always set by the advisor, never
    /// hardcoded here.
    pub fn base() -> Preset {
        Preset {
            context: None,
            slots: Some(4),
            kv_unified: Some(true),
            kv_unified_per_slot: None,
            cache_type_k: Some("q8_0".into()),
            cache_type_v: Some("q8_0".into()),
            cache_ram: Some(16384),
            sleep_idle_seconds: Some(1800),
            spec_type: None,
            ngl: None,
            dry_multiplier: None,
            dry_allowed_length: None,
            dry_penalty_last_n: None,
            cache_reuse: None,
            ubatch_size: None,
            no_warmup: None,
        }
    }

    /// The context one slot actually gets: `kv-unified-per-slot` when set
    /// (capped by the pool), else the whole pool under `kv-unified`, else the
    /// pool split across the slots -- the same rule `router::per_slot_context`
    /// and the audit use.
    pub fn per_slot(&self) -> u64 {
        let c = self.context.unwrap_or(0);
        let np = self.slots.unwrap_or(1).max(1) as u64;
        if self.kv_unified.unwrap_or(false) {
            match self.kv_unified_per_slot.filter(|v| *v > 0) {
                Some(cap) => cap.min(c),
                None => c,
            }
        } else {
            (c / np).max(1)
        }
    }

    /// The models.ini section for this preset: the comment header plus the
    /// keys in a stable order, only the set ones, so two runs on the same
    /// input write the same file.
    pub fn section_text(&self, id: &str, comment: &str) -> String {
        let mut out = String::new();
        for line in comment.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let line = line
                .strip_prefix(';')
                .map(|s| s.trim_start())
                .unwrap_or(line);
            out.push_str("; ");
            out.push_str(line);
            out.push('\n');
        }
        out.push_str(&format!("[{id}]\n"));
        let mut kv: Vec<(&str, String)> = Vec::new();
        if let Some(v) = self.context {
            kv.push(("c", v.to_string()));
        }
        if let Some(v) = self.slots {
            kv.push(("np", v.to_string()));
        }
        if let Some(v) = self.kv_unified {
            kv.push(("kv-unified", v.to_string()));
        }
        if let Some(v) = self.kv_unified_per_slot {
            kv.push(("kv-unified-per-slot", v.to_string()));
        }
        if let Some(v) = &self.cache_type_k {
            kv.push(("cache-type-k", v.clone()));
        }
        if let Some(v) = &self.cache_type_v {
            kv.push(("cache-type-v", v.clone()));
        }
        if let Some(v) = self.cache_ram {
            kv.push(("cache-ram", v.to_string()));
        }
        if let Some(v) = self.cache_reuse {
            kv.push(("cache-reuse", v.to_string()));
        }
        if let Some(v) = self.ubatch_size {
            kv.push(("ubatch-size", v.to_string()));
        }
        if let Some(v) = &self.spec_type {
            kv.push(("spec-type", v.clone()));
        }
        if let Some(v) = self.ngl {
            kv.push(("ngl", v.to_string()));
        }
        if let Some(v) = self.dry_multiplier {
            kv.push(("dry-multiplier", v.to_string()));
        }
        if let Some(v) = self.dry_allowed_length {
            kv.push(("dry-allowed-length", v.to_string()));
        }
        if let Some(v) = self.dry_penalty_last_n {
            kv.push(("dry-penalty-last-n", v.to_string()));
        }
        if let Some(v) = self.no_warmup {
            kv.push(("no-warmup", v.to_string()));
        }
        if let Some(v) = self.sleep_idle_seconds {
            kv.push(("sleep-idle-seconds", v.to_string()));
        }
        for (k, v) in kv {
            out.push_str(&format!("{k} = {v}\n"));
        }
        out
    }
}

/// The KV cache element type. q8_0 is the portable default; f16 is the
/// unquantized fallback for a model whose architecture rejects q8_0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheType {
    #[default]
    Q8_0,
    F16,
}

impl CacheType {
    pub fn from_name(name: Option<&str>) -> CacheType {
        match name.map(|s| s.to_ascii_lowercase()) {
            Some(n) if n == "f16" || n == "bf16" => CacheType::F16,
            _ => CacheType::Q8_0,
        }
    }

    /// Bytes per element: q8_0 stores 32 elements in 34 bytes; f16 is 2.
    pub fn bytes_per_elem(self) -> f64 {
        match self {
            CacheType::Q8_0 => 34.0 / 32.0,
            CacheType::F16 => 2.0,
        }
    }
}

/// What the model is on this box: it decides how much memory is kept for
/// everything else (the desktop plus the models it runs beside).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelClass {
    /// Wants most of the box: loaded alone, nothing reserved for companions.
    Solo,
    /// The thinking/primary model: room kept for the small companions.
    Primary,
    /// A companion (fan-out, vision, classifier): room kept for the primary.
    Companion,
}

impl ModelClass {
    pub fn label(self) -> &'static str {
        match self {
            ModelClass::Solo => "solo",
            ModelClass::Primary => "primary",
            ModelClass::Companion => "companion",
        }
    }

    /// The extra memory kept free beyond the desktop reserve, so the models
    /// this class runs beside still fit: nothing for a solo model, the small
    /// companions (~8% of the box) for a primary one, room for a primary
    /// model (~33%) for a companion. One tunable place.
    pub fn sibling_reserve(self, total: u64) -> u64 {
        match self {
            ModelClass::Solo => 0,
            ModelClass::Primary => total / 12,
            ModelClass::Companion => total / 3,
        }
    }

    /// The option the wizard recommends first.
    pub fn preferred(self) -> PresetKind {
        match self {
            ModelClass::Solo => PresetKind::Single,
            ModelClass::Primary | ModelClass::Companion => PresetKind::Parallel,
        }
    }
}

/// The three configurations the advisor proposes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresetKind {
    /// One slot with the whole pool: fastest decode, one long chat.
    Single,
    /// Several slots over one shared pool with a per-slot ceiling.
    Parallel,
    /// Sized to fit the memory free now, beside the resident models.
    Share,
}

impl PresetKind {
    #[cfg_attr(not(feature = "huggingface"), allow(dead_code))]
    pub fn from_name(name: &str) -> Option<PresetKind> {
        match name.to_ascii_lowercase().as_str() {
            "single" => Some(PresetKind::Single),
            "parallel" => Some(PresetKind::Parallel),
            "share" => Some(PresetKind::Share),
            _ => None,
        }
    }

    #[cfg_attr(not(feature = "huggingface"), allow(dead_code))]
    pub fn name(self) -> &'static str {
        match self {
            PresetKind::Single => "single",
            PresetKind::Parallel => "parallel",
            PresetKind::Share => "share",
        }
    }
}

/// The model as the advisor needs it: weights, native context, KV cost per
/// token (from the GGUF header), and its class.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelProfile {
    pub id: String,
    pub arch: String,
    /// Bytes the weights (and projector) occupy on disk.
    pub weights: u64,
    /// The trained context length (GGUF `context_length`).
    pub native_ctx: u64,
    /// KV cache elements per token per slot (all attention layers summed),
    /// before multiplying by the cache type's bytes per element.
    pub kv_elems_per_token: u64,
    /// Fixed recurrent/SSM state elements per slot (hybrid models), scaled
    /// by the cache type like the KV.
    pub state_elems_per_slot: u64,
    pub class: ModelClass,
}

impl ModelProfile {
    /// Build the profile from a GGUF header reader (or from an empty meta:
    /// then only the HF context length is known and the KV is estimated from
    /// the weights).
    pub fn build(
        id: &str,
        weights: u64,
        native_ctx_hint: Option<u64>,
        meta: &GgufMeta,
        class: ModelClass,
    ) -> ModelProfile {
        let native_ctx = meta.context_length.or(native_ctx_hint).unwrap_or(8192);
        let kv_elems = meta.kv_elems_per_token();
        ModelProfile {
            id: id.to_string(),
            arch: meta.arch.clone(),
            weights,
            native_ctx,
            kv_elems_per_token: kv_elems,
            state_elems_per_slot: meta.state_elems_per_slot(),
            class,
        }
    }

    /// KV cache bytes per token per slot for a cache type.
    pub fn kv_bytes_per_token(&self, cache: CacheType) -> u64 {
        (self.kv_elems_per_token as f64 * cache.bytes_per_elem()).round() as u64
    }

    /// Fixed state bytes per slot for a cache type.
    pub fn state_bytes_per_slot(&self, cache: CacheType) -> u64 {
        (self.state_elems_per_slot as f64 * cache.bytes_per_elem()).round() as u64
    }
}

/// The box's memory budget. `total` is the GPU-addressable memory (GTT on
/// Linux, host RAM on the mac where there is no GTT), `free` what is free
/// right now, `desktop_reserve` what is kept for the desktop (headroom).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Resources {
    pub total: u64,
    pub free: u64,
    pub desktop_reserve: u64,
}

impl Resources {
    /// Read the live budget: GTT from sysfs on Linux (`gpu::probe`), host RAM
    /// on the mac. On any other platform, or when the probe fails, the budget
    /// is 0 and the advisor says the estimates are unknown rather than
    /// guessing.
    pub fn live() -> Resources {
        let g = crate::gpu::probe();
        let desktop_reserve = (crate::config::headroom_gib().max(0.0) * (1u64 << 30) as f64) as u64;
        if let (Some(total), Some(free)) = (g.gtt_total, crate::gpu::free_gtt(&g)) {
            return Resources {
                total,
                free,
                desktop_reserve,
            };
        }
        // No GTT window (macOS): host RAM is the model memory.
        if let Some(total) = host_ram_bytes() {
            return Resources {
                total,
                free: total,
                desktop_reserve,
            };
        }
        Resources::default()
    }

    /// Whether the memory numbers are known at all.
    pub fn known(&self) -> bool {
        self.total > 0
    }
}

fn host_ram_bytes() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("sysctl")
            .args(["-n", "hw.memsize"])
            .output()
            .ok()?;
        String::from_utf8_lossy(&out.stdout).trim().parse().ok()
    }
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("MemTotal:") {
                let kib: u64 = v.split_whitespace().next()?.parse().ok()?;
                return Some(kib * 1024);
            }
        }
        None
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

/// The estimate's tunable constants: the compute/graph buffer is a simple
/// percentage of the KV pool, bigger for a shared unified pool (one long
/// graph over the whole context) than for a partitioned one, plus a nudge per
/// extra parallel slot, plus a fixed base. The existing models.ini notes are
/// the source for these shapes; they are estimates, labelled as such.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Overhead {
    pub shared_pct: f64,
    pub split_pct: f64,
    pub slot_pct: f64,
    pub base_bytes: u64,
    pub cache: CacheType,
}

impl Default for Overhead {
    fn default() -> Overhead {
        Overhead {
            shared_pct: 0.25,
            split_pct: 0.15,
            slot_pct: 0.01,
            base_bytes: 1 << 30, // 1 GiB
            cache: CacheType::Q8_0,
        }
    }
}

impl Overhead {
    /// The percentage of the KV pool the compute buffer is estimated to add.
    pub fn pct(&self, preset: &Preset) -> f64 {
        let mut pct = if preset.kv_unified.unwrap_or(true) {
            self.shared_pct
        } else {
            self.split_pct
        };
        let extra_slots = preset.slots.unwrap_or(1).saturating_sub(1);
        pct += extra_slots as f64 * self.slot_pct;
        pct.min(0.6)
    }

    /// The cache type the preset asks for, else the default (q8_0).
    pub fn cache_of(&self, preset: &Preset) -> CacheType {
        match &preset.cache_type_k {
            Some(name) => CacheType::from_name(Some(name)),
            None => self.cache,
        }
    }
}

/// One configuration the wizard offers for a model: the preset itself plus
/// the numbers it is judged on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PresetOption {
    pub kind: PresetKind,
    pub title: String,
    /// What this option optimizes, in plain words.
    pub note: String,
    pub preset: Preset,
    /// Resolved `c`, `np` and the per-slot window.
    pub context: u64,
    pub slots: u32,
    pub per_slot: u64,
    pub kv_bytes: u64,
    /// Weights + KV + state + compute estimate.
    pub est_bytes: u64,
    /// Fits the box's budget (total minus desktop and class reserves).
    pub fits_total: bool,
    /// Fits the memory free right now (total - used, minus the reserves).
    pub fits_free: bool,
    /// Bytes over the free budget (0 when it fits free now).
    pub needs_unload: u64,
    /// Bytes past the whole-box budget (0 when it fits the box).
    pub short_bytes: u64,
    pub recommended: bool,
}

/// The estimate of what one preset needs: weights + KV pool + state + the
/// compute percentage + the fixed base.
pub fn estimate(profile: &ModelProfile, preset: &Preset, overhead: &Overhead) -> (u64, u64) {
    let cache = overhead.cache_of(preset);
    let ctx = preset.context.unwrap_or(0);
    let slots = preset.slots.unwrap_or(1).max(1) as u64;
    let kv = ctx.saturating_mul(profile.kv_bytes_per_token(cache));
    let state = slots.saturating_mul(profile.state_bytes_per_slot(cache));
    let compute = (kv as f64 * overhead.pct(preset)) as u64;
    let total = profile
        .weights
        .saturating_add(kv)
        .saturating_add(state)
        .saturating_add(compute)
        .saturating_add(overhead.base_bytes);
    (total, kv)
}

/// The biggest context pool that fits `budget` for `slots` parallel slots:
/// the fixed costs come out first (weights, base, state), what is left buys
/// KV tokens at the pool's per-token cost including the compute percentage.
/// Capped at the native context and rounded down to a 4096 multiple.
fn fit_context(
    profile: &ModelProfile,
    defaults: &Preset,
    overhead: &Overhead,
    budget: u64,
    slots: u32,
) -> u64 {
    let cache = overhead.cache_of(defaults);
    let kv_per_token = profile.kv_bytes_per_token(cache) as f64;
    if kv_per_token <= 0.0 {
        return profile.native_ctx;
    }
    let mut probe = defaults.clone();
    probe.slots = Some(slots);
    probe.kv_unified = Some(true);
    probe.kv_unified_per_slot = None;
    let pct = overhead.pct(&probe);
    let state = slots as u64 * profile.state_bytes_per_slot(cache);
    let fixed = profile
        .weights
        .saturating_add(state)
        .saturating_add(overhead.base_bytes);
    let remaining = budget.saturating_sub(fixed);
    let per_token = kv_per_token * (1.0 + pct);
    let raw = ((remaining as f64) / per_token).floor() as u64;
    round_ctx(raw.min(profile.native_ctx))
}

fn round_ctx(ctx: u64) -> u64 {
    ctx / 4096 * 4096
}

/// Turn a profile and the live budgets into the preset options the wizard
/// offers.
///
/// `defaults` is the per-model base (models::defaults_for): its cache type,
/// tweaks and preferred slot count are kept; the advisor only resolves the
/// context, the slot count and the shared-pool ceiling to fit the machine.
pub fn advise(
    profile: &ModelProfile,
    defaults: &Preset,
    res: &Resources,
    overhead: &Overhead,
) -> Vec<PresetOption> {
    let reserve = res
        .desktop_reserve
        .saturating_add(profile.class.sibling_reserve(res.total));
    let usable_total = res.total.saturating_sub(reserve);
    let usable_free = res.free.saturating_sub(reserve);
    let known = res.known();
    // The floor is never above the model's own trained context.
    let floor = 4096u64.min(profile.native_ctx).max(1);

    let mut out: Vec<PresetOption> = Vec::new();
    let mut push_option =
        |kind: PresetKind, slots: u32, context: u64, title: String, note: String| {
            let mut preset = defaults.clone();
            preset.slots = Some(slots);
            preset.kv_unified = Some(true);
            preset.kv_unified_per_slot = None;
            preset.context = Some(context);
            if kind == PresetKind::Parallel {
                let cap = ((context / slots.max(1) as u64) / 4096 * 4096).max(floor);
                preset.kv_unified_per_slot = Some(cap);
                preset.context = Some(cap * slots.max(1) as u64);
            }
            let (est_bytes, kv_bytes) = estimate(profile, &preset, overhead);
            let context = preset.context.unwrap_or(context);
            let per_slot = preset.per_slot();
            let fits_total = !known || est_bytes <= usable_total;
            let fits_free = !known || est_bytes <= usable_free;
            let needs_unload = if fits_free {
                0
            } else {
                est_bytes.saturating_sub(usable_free)
            };
            let short_bytes = if fits_total {
                0
            } else {
                est_bytes.saturating_sub(usable_total)
            };
            let recommended = kind == profile.class.preferred();
            out.push(PresetOption {
                kind,
                title,
                note,
                preset,
                context,
                slots,
                per_slot,
                kv_bytes,
                est_bytes,
                fits_total,
                fits_free,
                needs_unload,
                short_bytes,
                recommended,
            });
        };

    let native = profile.native_ctx;
    let capped = |c: u64| -> String {
        if c < native && c > 0 {
            format!(" (capped from the native {native})")
        } else {
            String::new()
        }
    };

    // 1. Single fast slot: the whole box budget for one conversation.
    let single_ctx = fit_context(profile, defaults, overhead, usable_total, 1).max(floor);
    push_option(
        PresetKind::Single,
        1,
        single_ctx,
        "single fast slot".to_string(),
        format!(
            "1 slot, one long chat up to {} tokens{}. Fastest decode and the biggest window for one conversation; no parallel chats.",
            single_ctx,
            capped(single_ctx)
        ),
    );

    // 2. Parallel agents: several slots sharing the pool, each with a ceiling.
    let want_slots = models::scale_slots(defaults.slots.unwrap_or(4), res.total);
    let pool = fit_context(profile, defaults, overhead, usable_total, want_slots).max(floor);
    let cap = ((pool / want_slots.max(1) as u64) / 4096 * 4096).max(floor);
    push_option(
        PresetKind::Parallel,
        want_slots,
        cap * want_slots as u64,
        format!("parallel slots ({want_slots})"),
        format!(
            "{want_slots} slots over one shared {} token pool, {} each{}. Several agents at once without evicting each other; per-stream speed drops as slots fill.",
            cap * want_slots as u64,
            cap,
            capped(cap * want_slots as u64)
        ),
    );

    // 3. Share the box: sized to fit the memory free now, beside the resident
    // models. A solo model runs alone, so the option would be noise.
    if profile.class != ModelClass::Solo {
        let share_slots = 2u32.min(want_slots.max(1));
        let share_ctx =
            fit_context(profile, defaults, overhead, usable_free, share_slots).max(floor);
        let (est, _) = {
            let mut p = defaults.clone();
            p.slots = Some(share_slots);
            p.kv_unified = Some(true);
            p.kv_unified_per_slot = None;
            p.context = Some(share_ctx);
            estimate(profile, &p, overhead)
        };
        let note = if known && est <= usable_free {
            format!(
                "fits the memory free now (beside whatever is resident): {share_slots} slots up to {share_ctx} tokens{}. Leaves the rest for another model.",
                capped(share_ctx)
            )
        } else if known {
            format!(
                "fits once {} is unloaded: {share_slots} slots up to {share_ctx} tokens{}.",
                crate::fmt::gib(est.saturating_sub(usable_free)),
                capped(share_ctx)
            )
        } else {
            format!(
                "{share_slots} slots up to {share_ctx} tokens{}; the memory budget is unknown on this box.",
                capped(share_ctx)
            )
        };
        push_option(
            PresetKind::Share,
            share_slots,
            share_ctx,
            format!("share the box ({share_slots} slots)"),
            note,
        );
    }

    // When nothing was marked recommended (an unexpected class), the first
    // option stands.
    if !out.iter().any(|o| o.recommended)
        && let Some(first) = out.first_mut()
    {
        first.recommended = true;
    }
    out
}

/// Find the option for one kind in an advised list; the recommended one when
/// the kind is absent or unknown (the default when the user did not pick).
#[cfg_attr(not(feature = "huggingface"), allow(dead_code))]
pub fn pick(options: &[PresetOption], kind: Option<PresetKind>) -> Option<&PresetOption> {
    if let Some(k) = kind
        && let Some(o) = options.iter().find(|o| o.kind == k)
    {
        return Some(o);
    }
    options
        .iter()
        .find(|o| o.recommended)
        .or_else(|| options.first())
}

/// The comment header written above a preset section: the model, the class,
/// the estimate and what the option optimizes.
pub fn comment(profile: &ModelProfile, option: &PresetOption, overhead: &Overhead) -> String {
    let (est, kv) = estimate(profile, &option.preset, overhead);
    format!(
        "los preset: {} ({}) -- {}\nweights {} + kv {} + overhead, est. {} ({}% of the KV pool)\n{}",
        profile.id,
        profile.class.label(),
        option.title,
        crate::fmt::gib(profile.weights),
        crate::fmt::gib(kv),
        crate::fmt::gib(est),
        (overhead.pct(&option.preset) * 100.0).round() as u64,
        option.note,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_presets::gguf::GgufMeta;

    fn qwen4_profile() -> ModelProfile {
        // The real header numbers (block 40, full attention every 4th = 10
        // layers of 2 KV heads x 256 K + 256 V).
        let meta = GgufMeta {
            arch: "qwen4exp".into(),
            block_count: 40,
            context_length: Some(1048576),
            head_count_kv: Some(2),
            key_length: Some(256),
            value_length: Some(256),
            full_attention_interval: Some(4),
            ..GgufMeta::default()
        };
        ModelProfile::build(
            "Qwen4-35B-A3B-Q4_K_M",
            31u64 << 30,
            Some(1048576),
            &meta,
            ModelClass::Primary,
        )
    }

    fn gb() -> u64 {
        1u64 << 30
    }

    #[test]
    fn the_kv_formula_matches_the_measured_qwen4_notes() {
        // 10 attention layers * 2 KV heads * (256 + 256) = 10240 elems/token.
        let p = qwen4_profile();
        assert_eq!(p.kv_elems_per_token, 10240);
        assert_eq!(
            p.kv_bytes_per_token(CacheType::F16),
            20480,
            "20 KiB/token at f16"
        );
        assert_eq!(
            p.kv_bytes_per_token(CacheType::Q8_0),
            10880,
            "~10.6 KiB/token at q8_0"
        );
    }

    #[test]
    fn the_base_preset_defaults_q8_without_forcing_a_context() {
        let base = Preset::base();
        assert_eq!(base.cache_type_k.as_deref(), Some("q8_0"));
        assert_eq!(base.cache_type_v.as_deref(), Some("q8_0"));
        assert_eq!(base.context, None, "c is always resolved from the budget");
        assert_eq!(base.kv_unified, Some(true));
        // Overridable: a model or user can switch to f16.
        let mut p = base;
        p.cache_type_k = Some("f16".into());
        assert_eq!(
            CacheType::from_name(p.cache_type_k.as_deref()),
            CacheType::F16
        );
    }

    #[test]
    fn the_per_slot_rule_matches_the_router() {
        let p = Preset {
            context: Some(131072),
            slots: Some(4),
            kv_unified: Some(false),
            ..Preset::default()
        };
        assert_eq!(p.per_slot(), 32768);
        let unified = Preset {
            context: Some(131072),
            slots: Some(4),
            kv_unified: Some(true),
            kv_unified_per_slot: Some(65536),
            ..Preset::default()
        };
        assert_eq!(unified.per_slot(), 65536);
        let no_cap = Preset {
            kv_unified_per_slot: None,
            ..unified
        };
        assert_eq!(no_cap.per_slot(), 131072);
    }

    #[test]
    fn the_compute_overhead_grows_with_a_shared_pool_and_more_slots() {
        let o = Overhead::default();
        let split = Preset {
            kv_unified: Some(false),
            slots: Some(1),
            ..Preset::base()
        };
        let shared = Preset {
            kv_unified: Some(true),
            slots: Some(1),
            ..Preset::base()
        };
        assert!(o.pct(&shared) > o.pct(&split));
        let six = Preset {
            slots: Some(6),
            ..shared.clone()
        };
        assert!(o.pct(&six) > o.pct(&shared));
        assert_eq!(o.cache_of(&shared), CacheType::Q8_0);
    }

    #[test]
    fn the_advisor_offers_single_parallel_and_share_with_grounded_numbers() {
        let profile = qwen4_profile();
        let defaults = models::defaults_for("qwen4exp", &profile.id, profile.class, 126 * gb());
        let res = Resources {
            total: 126 * gb(),
            free: 70 * gb(),
            desktop_reserve: 16 * gb(),
        };
        let options = advise(&profile, &defaults, &res, &Overhead::default());
        let kinds: Vec<PresetKind> = options.iter().map(|o| o.kind).collect();
        assert_eq!(
            kinds,
            [PresetKind::Single, PresetKind::Parallel, PresetKind::Share]
        );

        // Primary recommends the parallel option.
        let rec = options.iter().find(|o| o.recommended).unwrap();
        assert_eq!(rec.kind, PresetKind::Parallel);
        assert_eq!(rec.slots, 6, "the model's normalized slot count");

        // Every context fits the whole-box budget: reserve = 16 + 126/12 =
        // 26.5 GiB, 99.5 GiB usable; weights 31 GiB + 1 GiB base leaves ~67.5
        // GiB for KV and compute -- well beyond what the native 1M needs at
        // 10.6 KiB/token, so it lands on the native context.
        assert!(options.iter().all(|o| o.fits_total), "{options:?}");
        assert!(options.iter().all(|o| o.context <= profile.native_ctx));
        // KV at 1M tokens q8_0 is ~10.6 GiB; the estimate is above weights.
        assert!(options[0].est_bytes > profile.weights);
        assert_eq!(options[0].per_slot, options[0].context);
        // The parallel option caps each slot at a 4096 multiple and its pool
        // is cap * slots.
        let par = &options[1];
        assert_eq!(par.preset.kv_unified_per_slot, Some(par.per_slot));
        assert_eq!(par.context, par.per_slot * par.slots as u64);
        assert_eq!(par.per_slot % 4096, 0);
    }

    #[test]
    fn a_model_that_fits_the_box_but_not_the_free_memory_reports_the_unload() {
        let profile = qwen4_profile();
        let defaults = models::defaults_for("qwen4exp", &profile.id, profile.class, 126 * gb());
        // 10 GiB free: 16 GiB desktop reserve eats it all, nothing fits free.
        let res = Resources {
            total: 126 * gb(),
            free: 10 * gb(),
            desktop_reserve: 16 * gb(),
        };
        let options = advise(&profile, &defaults, &res, &Overhead::default());
        let share = options
            .iter()
            .find(|o| o.kind == PresetKind::Share)
            .unwrap();
        assert!(!share.fits_free);
        assert!(share.needs_unload > 0, "must name how much to unload");
        assert!(options.iter().any(|o| o.fits_total));
    }

    #[test]
    fn a_solo_model_gets_no_share_option_and_recommends_single() {
        let meta = GgufMeta {
            arch: "deepseek4".into(),
            block_count: 60,
            context_length: Some(131072),
            head_count_kv: Some(4),
            key_length: Some(256),
            value_length: Some(256),
            ..GgufMeta::default()
        };
        let profile = ModelProfile::build(
            "DeepSeek-V4",
            91 * gb(),
            None,
            &meta,
            models::classify("deepseek4", 91 * gb(), 126 * gb()),
        );
        assert_eq!(profile.class, ModelClass::Solo);
        let defaults = models::defaults_for("deepseek4", &profile.id, profile.class, 126 * gb());
        let res = Resources {
            total: 126 * gb(),
            free: 100 * gb(),
            desktop_reserve: 16 * gb(),
        };
        let options = advise(&profile, &defaults, &res, &Overhead::default());
        assert!(options.iter().all(|o| o.kind != PresetKind::Share));
        assert!(options.iter().find(|o| o.recommended).unwrap().kind == PresetKind::Single);
    }

    #[test]
    fn a_model_too_big_for_the_box_says_the_shortfall() {
        let profile = qwen4_profile();
        let defaults = models::defaults_for("qwen4exp", &profile.id, profile.class, 32 * gb());
        let res = Resources {
            total: 32 * gb(),
            free: 32 * gb(),
            desktop_reserve: 8 * gb(),
        };
        let options = advise(&profile, &defaults, &res, &Overhead::default());
        assert!(
            options.iter().all(|o| !o.fits_total),
            "31 GiB weights cannot fit 24 GiB usable"
        );
        assert!(options[0].short_bytes > 0);
    }

    #[test]
    fn pick_falls_back_to_the_recommended_option() {
        let profile = qwen4_profile();
        let defaults = models::defaults_for("qwen4exp", &profile.id, profile.class, 126 * gb());
        let res = Resources {
            total: 126 * gb(),
            free: 100 * gb(),
            desktop_reserve: 16 * gb(),
        };
        let options = advise(&profile, &defaults, &res, &Overhead::default());
        assert_eq!(
            pick(&options, Some(PresetKind::Single)).unwrap().kind,
            PresetKind::Single
        );
        assert_eq!(pick(&options, None).unwrap().kind, PresetKind::Parallel);
        assert_eq!(
            pick(&options, Some(PresetKind::Share)).unwrap().kind,
            PresetKind::Share
        );
    }

    #[test]
    fn the_section_text_is_stable_and_honours_the_defaults() {
        let preset = Preset {
            context: Some(262144),
            slots: Some(4),
            kv_unified: Some(true),
            kv_unified_per_slot: Some(65536),
            dry_multiplier: Some(0.8),
            dry_allowed_length: Some(24),
            dry_penalty_last_n: Some(1024),
            cache_type_k: Some("q8_0".into()),
            cache_type_v: Some("q8_0".into()),
            sleep_idle_seconds: Some(1800),
            ..Preset::default()
        };
        let text = preset.section_text("my-model", "los preset: my-model\nline two");
        assert!(text.starts_with("; los preset: my-model\n; line two\n[my-model]\n"));
        assert!(text.contains("c = 262144\n"));
        assert!(text.contains("np = 4\n"));
        assert!(text.contains("kv-unified = true\n"));
        assert!(text.contains("kv-unified-per-slot = 65536\n"));
        assert!(text.contains("dry-multiplier = 0.8\n"));
        assert!(text.contains("sleep-idle-seconds = 1800\n"));
        assert!(
            !text.contains("cache-ram"),
            "unset keys are omitted (they inherit [*])"
        );
        // Two runs on the same input write the same text.
        assert_eq!(
            text,
            preset.section_text("my-model", "los preset: my-model\nline two")
        );
    }

    #[test]
    fn unknown_resources_still_produce_options_without_fake_fit_claims() {
        let profile = qwen4_profile();
        let defaults = models::defaults_for("qwen4exp", &profile.id, profile.class, 0);
        let options = advise(
            &profile,
            &defaults,
            &Resources::default(),
            &Overhead::default(),
        );
        assert!(!options.is_empty());
        assert!(options.iter().all(|o| o.fits_total && o.fits_free));
    }
}
