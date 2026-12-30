// The GGUF header reader: the small piece of the file that says how much KV
// cache a model needs per token. llama.cpp's header (magic, version, counts,
// then typed key-value pairs) sits at offset 0 of the first shard; a byte
// range request to HuggingFace (or the first bytes of a local file) holds
// every key read here long before the tokenizer arrays.
//
// The parser tolerates a truncated buffer: it returns the keys it managed to
// read, which is all a prefix fetch can promise.

use std::collections::BTreeMap;

/// The GGUF fields the preset advisor reads. Everything is optional: a model
/// may omit a key, and the estimate then falls back to the values another
/// source knows (HF's `gguf.context_length`, a family default).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GgufMeta {
    pub arch: String,
    pub block_count: u64,
    pub context_length: Option<u64>,
    pub embedding_length: Option<u64>,
    pub head_count: Option<u64>,
    pub head_count_kv: Option<u64>,
    pub key_length: Option<u64>,
    pub value_length: Option<u64>,
    /// MLA (deepseek2): a compressed KV latent instead of per-head K/V.
    pub kv_lora_rank: Option<u64>,
    /// Hybrid models: a full-attention layer every N blocks (qwen4exp,
    /// qwen35: 4), and the recurrent-layer map when the file carries one.
    pub full_attention_interval: Option<u64>,
    /// How many layers the `attention.recurrent_layers` bool array marks
    /// true (those hold a fixed state, not a KV cache).
    pub recurrent_layers: Option<u64>,
    /// Layers that borrow another layer's KV (gemma4).
    pub shared_kv_layers: Option<u64>,
    /// The fixed recurrent state (SSM / DeltaNet) per slot.
    pub ssm_state_size: Option<u64>,
    pub ssm_inner_size: Option<u64>,
    pub expert_count: Option<u64>,
}

impl GgufMeta {
    /// The layers that keep a KV cache. A hybrid model with recurrent layers
    /// (a bool array marking the recurrent ones) keeps attention on the
    /// others; a `full_attention_interval` model attends on every Nth block;
    /// a plain model attends on every block. Shared-KV layers (gemma4) are
    /// subtracted when the file reports them.
    pub fn attention_layers(&self) -> u64 {
        let blocks = self.block_count;
        let mut layers = if let Some(rec) = self.recurrent_layers
            && rec < blocks
        {
            blocks - rec
        } else if let Some(iv) = self.full_attention_interval.filter(|iv| *iv > 1)
            && blocks > 0
        {
            (blocks / iv).max(1)
        } else {
            blocks.max(1)
        };
        if let Some(shared) = self.shared_kv_layers
            && shared > 0
            && shared < layers
        {
            layers -= shared;
        }
        layers.max(1)
    }

    /// KV cache elements per token per slot: every attention layer's K and V
    /// for every KV head, summed. MLA models (deepseek2) store one packed
    /// latent per layer instead (`key_length` is already that size).
    pub fn kv_elems_per_token(&self) -> u64 {
        let layers = self.attention_layers();
        let per_layer = if self.kv_lora_rank.is_some() {
            self.key_length.or(self.kv_lora_rank).unwrap_or(0)
        } else {
            let heads = self.head_count_kv.or(self.head_count).unwrap_or(1);
            let k = self
                .key_length
                .or_else(|| {
                    self.embedding_length
                        .zip(self.head_count)
                        .map(|(e, h)| e / h.max(1))
                })
                .unwrap_or(0);
            let v = self.value_length.unwrap_or(k);
            heads.saturating_mul(k.saturating_add(v))
        };
        layers.saturating_mul(per_layer)
    }

    /// The fixed recurrent state (SSM / DeltaNet) elements per slot: one
    /// state of `state_size` x `inner_size` per recurrent layer. Small beside
    /// the KV pool on a long context, but it does not shrink with `c`.
    pub fn state_elems_per_slot(&self) -> u64 {
        let rec = self
            .recurrent_layers
            .unwrap_or_else(|| self.block_count.saturating_sub(self.attention_layers()));
        if rec == 0 {
            return 0;
        }
        match (self.ssm_state_size, self.ssm_inner_size) {
            (Some(s), Some(i)) => rec.saturating_mul(s).saturating_mul(i),
            _ => 0,
        }
    }
}

/// One typed key-value the parser keeps: the scalars the advisor reads and
/// the bool arrays it counts. Strings and other arrays are skipped.
#[derive(Clone, Debug, PartialEq)]
enum Val {
    Num(u64),
    Str(String),
    Bools { len: u64, trues: u64 },
}

struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        if end > self.b.len() {
            return None;
        }
        let s = &self.b[self.pos..end];
        self.pos = end;
        Some(s)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn string(&mut self) -> Option<String> {
        let len = self.u64()?;
        let len = usize::try_from(len).ok()?;
        let bytes = self.take(len)?;
        Some(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// Size in bytes of a fixed-width GGUF scalar type, or None for string/array.
fn scalar_size(ty: u32) -> Option<usize> {
    match ty {
        0..=1 | 7 => Some(1), // u8, i8, bool
        2 | 3 => Some(2),     // u16, i16
        4..=6 => Some(4),     // u32, i32, f32
        10..=12 => Some(8),   // u64, i64, f64
        _ => None,
    }
}

/// What reading one value did: kept it, skipped it (a scalar or array the
/// advisor does not read), or ran out of buffer mid-value.
enum Read {
    Val(Val),
    Skip,
    Truncated,
}

/// Read one value of type `ty`, keeping only what the advisor needs.
fn read_value(r: &mut Reader, ty: u32) -> Read {
    match ty {
        0 => r
            .u8()
            .map(|v| Read::Val(Val::Num(v as u64)))
            .unwrap_or(Read::Truncated),
        2 => r
            .u16()
            .map(|v| Read::Val(Val::Num(v as u64)))
            .unwrap_or(Read::Truncated),
        4 => r
            .u32()
            .map(|v| Read::Val(Val::Num(v as u64)))
            .unwrap_or(Read::Truncated),
        10 => r
            .u64()
            .map(|v| Read::Val(Val::Num(v)))
            .unwrap_or(Read::Truncated),
        1 => r
            .u8()
            .map(|v| Read::Val(Val::Num((v as i8).max(0) as u64)))
            .unwrap_or(Read::Truncated),
        3 => r
            .u16()
            .map(|v| Read::Val(Val::Num((v as i16).max(0) as u64)))
            .unwrap_or(Read::Truncated),
        5 => r
            .u32()
            .map(|v| Read::Val(Val::Num((v as i32).max(0) as u64)))
            .unwrap_or(Read::Truncated),
        11 => r
            .u64()
            .map(|v| Read::Val(Val::Num((v as i64).max(0) as u64)))
            .unwrap_or(Read::Truncated),
        6 | 12 => {
            if r.take(scalar_size(ty).unwrap_or(0)).is_some() {
                Read::Skip
            } else {
                Read::Truncated
            }
        }
        7 => r
            .u8()
            .map(|v| Read::Val(Val::Num(v as u64)))
            .unwrap_or(Read::Truncated),
        8 => r
            .string()
            .map(|s| Read::Val(Val::Str(s)))
            .unwrap_or(Read::Truncated),
        9 => {
            let Some(at) = r.u32() else {
                return Read::Truncated;
            };
            let Some(len) = r.u64() else {
                return Read::Truncated;
            };
            if at == 8 {
                // String array: skip every string (the biggest arrays live
                // here: the tokenizer). A truncated buffer ends the parse.
                for _ in 0..len {
                    if r.string().is_none() {
                        return Read::Truncated;
                    }
                }
                Read::Skip
            } else if at == 7 {
                // Bool array (attention.recurrent_layers): count the trues.
                let mut trues = 0u64;
                for _ in 0..len {
                    match r.u8() {
                        Some(v) => {
                            if v != 0 {
                                trues += 1;
                            }
                        }
                        None => return Read::Truncated,
                    }
                }
                Read::Val(Val::Bools { len, trues })
            } else if let Some(sz) = scalar_size(at) {
                let bytes = usize::try_from(len).ok().and_then(|n| n.checked_mul(sz));
                match bytes {
                    Some(n) if r.take(n).is_some() => Read::Skip,
                    _ => Read::Truncated,
                }
            } else {
                // Nested arrays do not appear in llama.cpp headers; stop.
                Read::Truncated
            }
        }
        _ => Read::Truncated,
    }
}

/// Parse the GGUF metadata from a prefix of the file. A buffer cut in the
/// middle of a key-value returns what was read so far: the caller only needs
/// the numeric keys, which sit before the tokenizer arrays.
pub fn parse_gguf(bytes: &[u8]) -> GgufMeta {
    let mut r = Reader { b: bytes, pos: 0 };
    if r.take(4).map(|m| m != b"GGUF").unwrap_or(true) {
        return GgufMeta::default();
    }
    let version = r.u32().unwrap_or(0);
    if version == 0 {
        return GgufMeta::default();
    }
    let _tensors = match r.u64() {
        Some(v) => v,
        None => return GgufMeta::default(),
    };
    let kv_count = match r.u64() {
        Some(v) => v,
        None => return GgufMeta::default(),
    };

    let mut vals: BTreeMap<String, Val> = BTreeMap::new();
    // Bound the loop by the count the file claims; a corrupt count cannot
    // spin, because the reader returns None at the buffer's end.
    for _ in 0..kv_count.min(1_000_000) {
        let key = match r.string() {
            Some(k) => k,
            None => break,
        };
        let ty = match r.u32() {
            Some(t) => t,
            None => break,
        };
        // A value we do not keep is still skipped properly; running out of
        // buffer ends the parse with the keys read so far.
        match read_value(&mut r, ty) {
            Read::Val(v) => {
                vals.insert(key, v);
            }
            Read::Skip => {}
            Read::Truncated => break,
        }
    }

    meta_from_vals(&vals)
}

fn meta_from_vals(vals: &BTreeMap<String, Val>) -> GgufMeta {
    let arch = match vals.get("general.architecture") {
        Some(Val::Str(s)) => s.clone(),
        _ => String::new(),
    };
    let num = |key: String| -> Option<u64> {
        match vals.get(&key) {
            Some(Val::Num(v)) => Some(*v),
            _ => None,
        }
    };
    let k = |suffix: &str| -> Option<u64> {
        if arch.is_empty() {
            return None;
        }
        num(format!("{arch}.{suffix}"))
    };
    let recurrent_layers = if arch.is_empty() {
        None
    } else {
        match vals.get(&format!("{arch}.attention.recurrent_layers")) {
            Some(Val::Bools { trues, .. }) => Some(*trues),
            Some(Val::Num(v)) => Some(*v),
            _ => None,
        }
    };
    GgufMeta {
        arch: arch.clone(),
        block_count: k("block_count").unwrap_or(0),
        context_length: k("context_length"),
        embedding_length: k("embedding_length"),
        head_count: k("attention.head_count"),
        head_count_kv: k("attention.head_count_kv"),
        key_length: k("attention.key_length"),
        value_length: k("attention.value_length"),
        kv_lora_rank: k("attention.kv_lora_rank"),
        full_attention_interval: k("full_attention_interval"),
        recurrent_layers,
        shared_kv_layers: k("attention.shared_kv_layers"),
        ssm_state_size: k("ssm.state_size"),
        ssm_inner_size: k("ssm.inner_size"),
        expert_count: k("expert_count"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a minimal GGUF header with the given string/number/bool-array
    /// keys, so the parser is tested on real bytes, not a struct literal.
    fn fixture(entries: &[(&str, Val)]) -> Vec<u8> {
        let mut out: Vec<u8> = Vec::new();
        out.extend_from_slice(b"GGUF");
        out.extend_from_slice(&3u32.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes()); // tensor count
        out.extend_from_slice(&(entries.len() as u64).to_le_bytes());
        for (k, v) in entries {
            out.extend_from_slice(&(k.len() as u64).to_le_bytes());
            out.extend_from_slice(k.as_bytes());
            match v {
                Val::Num(n) => {
                    out.extend_from_slice(&4u32.to_le_bytes()); // u32
                    out.extend_from_slice(&(*n as u32).to_le_bytes());
                }
                Val::Str(s) => {
                    out.extend_from_slice(&8u32.to_le_bytes());
                    out.extend_from_slice(&(s.len() as u64).to_le_bytes());
                    out.extend_from_slice(s.as_bytes());
                }
                Val::Bools { len, trues } => {
                    out.extend_from_slice(&9u32.to_le_bytes()); // array
                    out.extend_from_slice(&7u32.to_le_bytes()); // of bool
                    out.extend_from_slice(&len.to_le_bytes());
                    for i in 0..*len {
                        out.push(if i < *trues { 1 } else { 0 });
                    }
                }
            }
        }
        out
    }

    fn meta(entries: &[(&str, Val)]) -> GgufMeta {
        parse_gguf(&fixture(entries))
    }

    #[test]
    fn a_dense_attention_model_uses_every_layer() {
        let m = meta(&[
            ("general.architecture", Val::Str("llama".into())),
            ("llama.block_count", Val::Num(32)),
            ("llama.context_length", Val::Num(131072)),
            ("llama.attention.head_count_kv", Val::Num(8)),
            ("llama.attention.key_length", Val::Num(128)),
            ("llama.attention.value_length", Val::Num(128)),
        ]);
        assert_eq!(m.arch, "llama");
        assert_eq!(m.attention_layers(), 32);
        assert_eq!(m.kv_elems_per_token(), 32 * 8 * (128 + 128));
        assert_eq!(m.state_elems_per_slot(), 0);
    }

    #[test]
    fn a_hybrid_model_counts_only_its_attention_and_full_attention_blocks() {
        // Qwen4-35B-A3B: 40 blocks, every 4th is full attention (10 layers),
        // 2 KV heads, 256 key and value length.
        let m = meta(&[
            ("general.architecture", Val::Str("qwen4exp".into())),
            ("qwen4exp.block_count", Val::Num(40)),
            ("qwen4exp.full_attention_interval", Val::Num(4)),
            ("qwen4exp.attention.head_count_kv", Val::Num(2)),
            ("qwen4exp.attention.key_length", Val::Num(256)),
            ("qwen4exp.attention.value_length", Val::Num(256)),
            ("qwen4exp.ssm.state_size", Val::Num(128)),
            ("qwen4exp.ssm.inner_size", Val::Num(4096)),
        ]);
        assert_eq!(m.attention_layers(), 10);
        assert_eq!(m.kv_elems_per_token(), 10 * 2 * 512);
        assert_eq!(m.state_elems_per_slot(), 30 * 128 * 4096);

        // The recurrent_layers bool array wins over the interval when present.
        let m2 = meta(&[
            ("general.architecture", Val::Str("qwen4exp".into())),
            ("qwen4exp.block_count", Val::Num(40)),
            ("qwen4exp.full_attention_interval", Val::Num(4)),
            (
                "qwen4exp.attention.recurrent_layers",
                Val::Bools { len: 40, trues: 30 },
            ),
        ]);
        assert_eq!(m2.attention_layers(), 10);
        assert_eq!(m2.recurrent_layers, Some(30));
    }

    #[test]
    fn an_mla_model_uses_the_packed_latent_size_per_layer() {
        // GLM-4.7 (deepseek2): 47 blocks, kv_lora_rank 512, key_length 576.
        let m = meta(&[
            ("general.architecture", Val::Str("deepseek2".into())),
            ("deepseek2.block_count", Val::Num(47)),
            ("deepseek2.attention.kv_lora_rank", Val::Num(512)),
            ("deepseek2.attention.key_length", Val::Num(576)),
            ("deepseek2.attention.value_length", Val::Num(512)),
            ("deepseek2.attention.head_count_kv", Val::Num(1)),
        ]);
        assert_eq!(m.attention_layers(), 47);
        assert_eq!(m.kv_elems_per_token(), 47 * 576);
    }

    #[test]
    fn a_truncated_header_keeps_the_keys_read_so_far() {
        let full = fixture(&[
            ("general.architecture", Val::Str("llama".into())),
            ("llama.block_count", Val::Num(32)),
            ("llama.attention.head_count_kv", Val::Num(8)),
            ("tokenizer.ggml.tokens", Val::Str("a".repeat(2000))),
        ]);
        let cut = &full[..full.len() - 200];
        let m = parse_gguf(cut);
        assert_eq!(m.arch, "llama");
        assert_eq!(m.block_count, 32);
        // The cut lands before or inside the huge string; the key either
        // arrived or was skipped, and the parse never panics or loops.
        let _ = m.head_count_kv;
    }

    #[test]
    fn garbage_is_an_empty_meta_not_a_panic() {
        assert_eq!(parse_gguf(b""), GgufMeta::default());
        assert_eq!(parse_gguf(b"NOPE"), GgufMeta::default());
        assert_eq!(parse_gguf(b"GGUF"), GgufMeta::default());
    }
}
