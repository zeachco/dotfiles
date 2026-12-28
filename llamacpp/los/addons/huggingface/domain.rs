// The pure logic of the huggingface addon: the HuggingFace API JSON parsing,
// the quant + shard + projector selection, the destination id, the provenance
// row, the models.ini section and the fetch-recipe line. No threads, no
// sockets, no process spawn, no filesystem: daemon.rs does all the I/O, so
// every rule here is unit-tested directly (specs/huggingface.md).

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::router::urlencode;

/// The default HuggingFace endpoint; `$HF` overrides it, the same knob
/// `llamacpp/shared/_fetch-lib.sh` reads.
pub const HF_ENDPOINT: &str = "https://huggingface.co";

/// The shortest query the TUI searches with: more than 3 characters.
pub const MIN_QUERY_CHARS: usize = 4;

/// The most search rows the addon returns.
pub const SEARCH_LIMIT: usize = 20;

// ---- the wire types: what the control API carries --------------------------

/// One search result row.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Hit {
    pub repo: String,
    #[serde(default)]
    pub downloads: u64,
    #[serde(default)]
    pub likes: u64,
}

/// One file of a repo: its path inside the repo, its size, and (for LFS
/// objects) its sha256.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub sha256: Option<String>,
}

/// What one repo would download: the plan the confirmation popup shows and
/// the download runs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Selection {
    pub repo: String,
    /// The model id the router will list: the file stem for a top-level file,
    /// the directory name for a subdirectory model.
    pub id: String,
    pub quant: String,
    pub files: Vec<FileEntry>,
    pub total_bytes: u64,
    /// `gguf.context_length` from HuggingFace: the model's recommended
    /// context.
    pub context_length: Option<u64>,
    pub architecture: Option<String>,
    /// The destination directory (absolute).
    pub dest: String,
    /// The same path with `~` for the home directory, for display.
    pub dest_display: String,
    pub already_on_disk: bool,
    /// The models.ini section text fallback (HF's bare recommended context):
    /// used when the GGUF header could not be read and no preset options
    /// were advised. Empty when the repo carries no context.
    pub section: String,
    /// The preset options the wizard offers, from the box's live memory
    /// budget and the model's GGUF header (model_presets::advise). Empty
    /// when the header could not be read: the popup then falls back to the
    /// HF recommended context.
    #[serde(default)]
    pub presets: Vec<crate::model_presets::PresetOption>,
}

/// One download job: the running one or the last settled one.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub repo: String,
    #[serde(default)]
    pub id: String,
    /// downloading | registering | done | failed | cancelled
    pub phase: String,
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default)]
    pub done_bytes: u64,
    #[serde(default)]
    pub files_total: usize,
    #[serde(default)]
    pub files_done: usize,
    /// The failure reason, or the registration warnings on a done job.
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub started: u64,
}

impl Job {
    /// Still running: the TUI keeps polling while this is true.
    pub fn active(&self) -> bool {
        matches!(self.phase.as_str(), "downloading" | "registering")
    }
}

/// The parsed repo details (the addon's internal type; `select` turns it into
/// a Selection).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Details {
    pub repo: String,
    pub architecture: Option<String>,
    pub context_length: Option<u64>,
    pub files: Vec<FileEntry>,
}

// ---- the HuggingFace API URLs ----------------------------------------------

pub fn search_url(endpoint: &str, q: &str) -> String {
    format!(
        "{endpoint}/api/models?search={}&filter=gguf&sort=downloads&direction=-1&limit={SEARCH_LIMIT}",
        urlencode(q)
    )
}

pub fn details_url(endpoint: &str, repo: &str) -> String {
    format!("{endpoint}/api/models/{repo}?blobs=true")
}

/// The resolve URL of one file in a repo: each path segment encoded, the
/// separators kept.
pub fn file_url(endpoint: &str, repo: &str, path: &str) -> String {
    let enc: Vec<String> = path.split('/').map(urlencode).collect();
    format!("{endpoint}/{repo}/resolve/main/{}", enc.join("/"))
}

// ---- parsing ---------------------------------------------------------------

fn is_gated(m: &Value) -> bool {
    match m.get("gated") {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty() && s != "false",
        _ => false,
    }
}

fn u64_of(m: &Value, key: &str) -> Option<u64> {
    let v = m.get(key)?;
    v.as_u64()
        .or_else(|| v.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64))
}

/// Parse the search endpoint's JSON: a list of models. Gated and private
/// repos are skipped (a download without a token would fail).
pub fn parse_search(body: &str) -> Result<Vec<Hit>, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("bad HF search reply: {e}"))?;
    let arr = v.as_array().ok_or("HF search reply is not a list")?;
    let mut out = Vec::new();
    for m in arr {
        if m.get("private").and_then(|b| b.as_bool()) == Some(true) || is_gated(m) {
            continue;
        }
        let Some(repo) = m.get("id").and_then(|i| i.as_str()) else {
            continue;
        };
        if repo.is_empty() {
            continue;
        }
        out.push(Hit {
            repo: repo.to_string(),
            downloads: u64_of(m, "downloads").unwrap_or(0),
            likes: u64_of(m, "likes").unwrap_or(0),
        });
    }
    Ok(out)
}

/// Parse one repo's details: the GGUF metadata HuggingFace parsed (the
/// recommended context length and architecture) and the GGUF files with their
/// sizes and LFS digests.
pub fn parse_details(repo: &str, body: &str) -> Result<Details, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("bad HF details reply: {e}"))?;
    if !v.is_object() {
        return Err("HF details reply is not an object".into());
    }
    let gguf = v.get("gguf");
    let architecture = gguf
        .and_then(|g| g.get("architecture"))
        .and_then(|a| a.as_str())
        .map(String::from);
    let context_length = gguf.and_then(|g| u64_of(g, "context_length"));
    let mut files = Vec::new();
    if let Some(siblings) = v.get("siblings").and_then(|s| s.as_array()) {
        for s in siblings {
            let Some(path) = s.get("rfilename").and_then(|p| p.as_str()) else {
                continue;
            };
            if !is_gguf(path) {
                continue;
            }
            let sha256 = s
                .get("lfs")
                .and_then(|l| l.get("sha256"))
                .and_then(|x| x.as_str())
                .map(String::from);
            files.push(FileEntry {
                path: path.to_string(),
                size: u64_of(s, "size").unwrap_or(0),
                sha256,
            });
        }
    }
    Ok(Details {
        repo: repo.to_string(),
        architecture,
        context_length,
        files,
    })
}

// ---- file classification ---------------------------------------------------

pub fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

pub fn is_gguf(path: &str) -> bool {
    basename(path).to_ascii_lowercase().ends_with(".gguf")
}

pub fn is_projector(path: &str) -> bool {
    basename(path).to_ascii_lowercase().starts_with("mmproj")
}

/// A draft head or MTP file: never a model's main file, and the addon does
/// not download it (the draft directory is a separate decision).
pub fn is_draft(path: &str) -> bool {
    let b = basename(path).to_ascii_lowercase();
    b.starts_with("mtp-") || b.starts_with("mtp_") || b.contains("eagle") || b.contains("draft")
}

pub fn is_lora(path: &str) -> bool {
    basename(path).to_ascii_lowercase().contains("lora")
}

pub fn is_main(path: &str) -> bool {
    is_gguf(path) && !is_projector(path) && !is_draft(path) && !is_lora(path)
}

/// The 5-digit shard suffix `-NNNNN-of-NNNNN` (before `.gguf`).
pub fn is_shard(path: &str) -> bool {
    let b = basename(path);
    let stem = strip_gguf(b);
    strip_shard(stem).len() != stem.len()
}

fn strip_gguf(name: &str) -> &str {
    if name.to_ascii_lowercase().ends_with(".gguf") {
        &name[..name.len() - 5]
    } else {
        name
    }
}

/// Strip a trailing `-NNNNN-of-NNNNN` shard marker. Returns the input
/// unchanged when there is none.
fn strip_shard(stem: &str) -> &str {
    let Some(pos) = stem.rfind("-of-") else {
        return stem;
    };
    let after = &stem[pos + 4..];
    if after.len() != 5 || !after.bytes().all(|b| b.is_ascii_digit()) {
        return stem;
    }
    let before = &stem[..pos];
    let Some(p2) = before.rfind('-') else {
        return stem;
    };
    let n = &before[p2 + 1..];
    if n.len() != 5 || !n.bytes().all(|b| b.is_ascii_digit()) {
        return stem;
    }
    &before[..p2]
}

/// The file's stem: the basename without its `.gguf` suffix (case-insensitive).
pub fn file_stem(path: &str) -> String {
    strip_gguf(basename(path)).to_string()
}

// ---- the quant rule --------------------------------------------------------

/// Every quant tag the selection recognizes, for detection (the longest
/// match in a filename wins, so `UD-Q4_K_M` beats `Q4_K_M`).
const QUANT_TOKENS: &[&str] = &[
    "UD-Q4_K_XL",
    "UD-Q4_K_M",
    "UD-Q5_K_M",
    "UD-Q5_K_XL",
    "UD-Q6_K",
    "UD-Q8_0",
    "UD-Q2_K_XL",
    "UD-Q3_K_XL",
    "UD-IQ4_XS",
    "UD-IQ3_XXS",
    "UD-IQ2_XXS",
    "UD-IQ1_S",
    "Q4_K_XL",
    "Q8_K_XL",
    "Q4_K_M",
    "Q4_K_S",
    "Q5_K_M",
    "Q5_K_S",
    "Q6_K",
    "Q8_0",
    "Q4_K",
    "Q3_K_M",
    "Q3_K_S",
    "Q2_K",
    "Q4_0",
    "Q5_0",
    "BF16",
    "F16",
    "MXFP4",
    "IQ4_XS",
    "IQ4_NL",
    "IQ3_XS",
    "IQ3_M",
    "IQ3_XXS",
    "IQ2_XS",
    "IQ2_XXS",
    "IQ2_S",
    "IQ1_S",
    "IQ1_M",
];

/// The quant preference, best first. The first group the repo offers wins;
/// when it offers none of them, `select` takes the smallest group.
pub const PREFERRED_QUANTS: &[&str] = &[
    "UD-Q4_K_M",
    "Q4_K_M",
    "UD-Q4_K_XL",
    "UD-IQ4_XS",
    "IQ4_XS",
    "UD-Q5_K_M",
    "Q5_K_M",
    "Q5_K_S",
    "Q6_K",
    "Q8_0",
    "Q4_K",
    "Q4_K_S",
    "Q3_K_M",
    "IQ3_XS",
    "Q3_K_S",
    "Q2_K",
    "UD-Q2_K_XL",
    "IQ2_XS",
    "IQ2_XXS",
    "IQ1_S",
    "BF16",
    "F16",
    "MXFP4",
    "Q4_0",
];

/// Whether `needle` (lowercase) sits in `hay` (lowercase) with a non-alnum
/// boundary on both sides: `-q4_k_m` in `x-q4_k_m-00001` matches; a
/// mid-token run does not.
fn contains_token(hay: &str, needle: &str) -> bool {
    let bytes = hay.as_bytes();
    let mut start = 0usize;
    while let Some(pos) = hay[start..].find(needle) {
        let at = start + pos;
        let before_ok = at == 0 || !bytes[at - 1].is_ascii_alphanumeric();
        let end = at + needle.len();
        let after_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        start = at + 1;
        if start >= hay.len() {
            break;
        }
    }
    false
}

/// The quant tag of a GGUF filename, or None when no known tag appears.
pub fn quant_of(filename: &str) -> Option<String> {
    let base = basename(filename).to_ascii_lowercase();
    let stem = strip_shard(strip_gguf(&base));
    let mut best: Option<&str> = None;
    for tok in QUANT_TOKENS {
        let t = tok.to_ascii_lowercase();
        if contains_token(stem, &t) && best.map(|b| t.len() > b.len()).unwrap_or(true) {
            best = Some(tok);
        }
    }
    best.map(String::from)
}

// ---- destination naming ----------------------------------------------------

/// The repo's name (the part after the owner), minus a trailing `-GGUF`,
/// sanitized for a directory name.
pub fn repo_base(repo: &str) -> String {
    let name = repo.rsplit('/').next().unwrap_or(repo);
    let base = if name.to_ascii_lowercase().ends_with("-gguf") {
        &name[..name.len() - 5]
    } else {
        name
    };
    base.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The projector to take from a repo: `mmproj-F16.gguf` first, then
/// `mmproj-BF16.gguf`, else the first by name.
fn choose_projector(files: &[FileEntry]) -> Option<FileEntry> {
    let mut projs: Vec<&FileEntry> = files.iter().filter(|f| is_projector(&f.path)).collect();
    if projs.is_empty() {
        return None;
    }
    let rank = |p: &str| -> u8 {
        match basename(p).to_ascii_lowercase().as_str() {
            "mmproj-f16.gguf" => 0,
            "mmproj-bf16.gguf" => 1,
            _ => 2,
        }
    };
    projs.sort_by(|a, b| {
        rank(&a.path)
            .cmp(&rank(&b.path))
            .then_with(|| a.path.cmp(&b.path))
    });
    Some(projs[0].clone())
}

/// `~/...` for a path under home; the plain path otherwise.
pub fn tilde_path(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rel) => format!("~/{}", rel.display()),
        Err(_) => path.display().to_string(),
    }
}

/// The models.ini section for a downloaded model, from HuggingFace's GGUF
/// metadata: the recommended context as `c`. Empty when the repo carries no
/// context length (an empty section adds nothing).
pub fn section_text(repo: &str, id: &str, architecture: Option<&str>, context_length: Option<u64>) -> String {
    let Some(ctx) = context_length.filter(|c| *c > 0) else {
        return String::new();
    };
    let arch = architecture.unwrap_or("unknown");
    format!(
        "; los huggingface: downloaded from {repo}\n; architecture {arch}, HF recommended context {ctx}\n[{id}]\nc = {ctx}\n"
    )
}

/// Pick the files to download for one repo and build the plan. `models_dir`
/// is the router's directory; the caller checks `already_on_disk` on disk.
pub fn select(details: &Details, models_dir: &Path, home: &Path) -> Result<Selection, String> {
    let mut groups: BTreeMap<String, Vec<FileEntry>> = BTreeMap::new();
    for f in &details.files {
        if !is_main(&f.path) {
            continue;
        }
        let key = quant_of(&f.path).unwrap_or_else(|| "default".to_string());
        groups.entry(key).or_default().push(f.clone());
    }
    if groups.is_empty() {
        return Err(format!(
            "{} has no GGUF model file to download",
            details.repo
        ));
    }
    // The preferred quant the repo offers; else the smallest main-file group.
    let mut quant = String::new();
    for want in PREFERRED_QUANTS {
        if let Some((key, _)) = groups.iter().find(|(k, _)| k.eq_ignore_ascii_case(want)) {
            quant = key.clone();
            break;
        }
    }
    if quant.is_empty() {
        let smallest = groups
            .iter()
            .min_by(|a, b| {
                let sa: u64 = a.1.iter().map(|f| f.size).sum();
                let sb: u64 = b.1.iter().map(|f| f.size).sum();
                sa.cmp(&sb).then_with(|| a.0.cmp(b.0))
            })
            .map(|(k, _)| k.clone())
            .unwrap_or_default();
        quant = smallest;
    }
    let mut chosen = groups.remove(&quant).unwrap_or_default();
    chosen.sort_by(|a, b| a.path.cmp(&b.path));
    let mut files = chosen.clone();
    if let Some(proj) = choose_projector(&details.files) {
        files.push(proj);
    }
    let subdir = files.len() > 1;
    let id = if subdir {
        if quant.is_empty() || quant == "default" {
            repo_base(&details.repo)
        } else {
            format!("{}-{}", repo_base(&details.repo), quant)
        }
    } else {
        file_stem(&files[0].path)
    };
    let dest = if subdir {
        models_dir.join(&id)
    } else {
        models_dir.to_path_buf()
    };
    let total_bytes = files.iter().map(|f| f.size).sum();
    let section = section_text(
        &details.repo,
        &id,
        details.architecture.as_deref(),
        details.context_length,
    );
    Ok(Selection {
        repo: details.repo.clone(),
        id,
        quant: if quant == "default" {
            String::new()
        } else {
            quant
        },
        files,
        total_bytes,
        context_length: details.context_length,
        architecture: details.architecture.clone(),
        dest: dest.display().to_string(),
        dest_display: tilde_path(&dest, home),
        already_on_disk: false,
        section,
        presets: Vec::new(),
    })
}

// ---- registration texts ----------------------------------------------------

/// One `.provenance` TSV row, the format `_fetch-lib.sh` writes and
/// `verify-models.sh` checks: basename, repo, remote path, sha256, size.
pub fn prov_row(base: &str, repo: &str, remote: &str, sha256: &str, size: u64) -> String {
    format!("{base}\t{repo}\t{remote}\t{sha256}\t{size}")
}

/// Upsert provenance rows into a `.provenance` text: a new row replaces the
/// old row for the same basename, the way `record_provenance` does.
pub fn upsert_provenance(content: &str, rows: &[String]) -> String {
    let names: Vec<&str> = rows
        .iter()
        .filter_map(|r| r.split('\t').next())
        .collect();
    let mut out = String::new();
    for line in content.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let first = line.split('\t').next().unwrap_or("");
        if names.contains(&first) {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    for r in rows {
        out.push_str(r);
        out.push('\n');
    }
    out
}

/// Add a `[id]` section to the preset ini text. Returns None when the section
/// already exists (the user's tuned section stays) or the section is empty.
pub fn ini_add_section(content: &str, id: &str, section: &str) -> Option<String> {
    if section.trim().is_empty() {
        return None;
    }
    let header = format!("[{id}]");
    if content.lines().any(|l| l.trim() == header) {
        return None;
    }
    let mut out = content.to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.ends_with("\n\n") {
        out.push('\n');
    }
    out.push_str(section);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    Some(out)
}

/// A `fetch <repo> <file> <dest>` line for the box's fetch script.
pub fn fetch_line(repo: &str, remote_path: &str, dest_expr: &str) -> String {
    format!("fetch {repo} {remote_path} \"{dest_expr}\"")
}

/// Insert the fetch lines a download needs into the fetch script's text,
/// before its final `fetch_verify` call, so a re-run of the fetch reproduces
/// the model and `llamacpp-audit` sees the recipe. Returns None when every
/// line is already there.
pub fn fetch_recipe_add(content: &str, repo: &str, lines: &[String]) -> Option<String> {
    let missing: Vec<&String> = lines
        .iter()
        .filter(|l| !content.lines().any(|c| c.trim() == l.trim()))
        .collect();
    if missing.is_empty() {
        return None;
    }
    let block = |out: &mut String| {
        out.push_str(&format!("# --- los huggingface: {repo}\n"));
        for l in &missing {
            out.push_str(l);
            out.push('\n');
        }
    };
    let mut out = String::new();
    let mut inserted = false;
    for line in content.lines() {
        if !inserted && line.trim_start().starts_with("fetch_verify") {
            out.push('\n');
            block(&mut out);
            out.push('\n');
            inserted = true;
        }
        out.push_str(line);
        out.push('\n');
    }
    if !inserted {
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        block(&mut out);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn search_keeps_public_repos_and_drops_gated_and_private_ones() {
        let body = r#"[
            {"id":"ggml-org/Qwen4-35B-A3B-GGUF","downloads":2357848,"likes":184,"gated":false,"private":false},
            {"id":"someone/closed-GGUF","downloads":10,"likes":1,"gated":true},
            {"id":"someone/auto-GGUF","downloads":9,"likes":1,"gated":"auto"},
            {"id":"someone/secret-GGUF","downloads":9,"likes":1,"private":true},
            {"id":"unsloth/Qwen3.8-27B-GGUF","downloads":46486217,"likes":5100}
        ]"#;
        let hits = parse_search(body).unwrap();
        assert_eq!(
            hits.iter().map(|h| h.repo.as_str()).collect::<Vec<_>>(),
            ["ggml-org/Qwen4-35B-A3B-GGUF", "unsloth/Qwen3.8-27B-GGUF"]
        );
        assert_eq!(hits[0].downloads, 2357848);
        assert_eq!(hits[1].likes, 5100);
    }

    #[test]
    fn details_read_the_hf_gguf_context_and_the_gguf_files() {
        let body = r#"{
            "id":"ggml-org/Qwen4-35B-A3B-GGUF",
            "gguf":{"architecture":"qwen4exp","context_length":1048576,"total":55518065792},
            "siblings":[
                {"rfilename":"README.md","size":100},
                {"rfilename":"Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf","size":10948032,"lfs":{"sha256":"aa"}},
                {"rfilename":"Qwen4-35B-A3B-Q4_K_M-00002-of-00003.gguf","size":27989660224,"lfs":{"sha256":"bb"}},
                {"rfilename":"mmproj-Qwen4-35B-A3B-Q8_0.gguf","size":614194208,"lfs":{"sha256":"cc"}},
                {"rfilename":"mtp-Qwen4-35B-A3B-BF16.gguf","size":3763560128}
            ]
        }"#;
        let d = parse_details("ggml-org/Qwen4-35B-A3B-GGUF", body).unwrap();
        assert_eq!(d.architecture.as_deref(), Some("qwen4exp"));
        assert_eq!(d.context_length, Some(1048576));
        assert_eq!(d.files.len(), 4, "only the .gguf files: {:?}", d.files);
        assert_eq!(d.files[0].sha256.as_deref(), Some("aa"));
        assert_eq!(d.files[1].size, 27989660224);
    }

    #[test]
    fn the_quant_is_the_longest_known_token() {
        assert_eq!(
            quant_of("Qwen4-35B-A3B-Q4_K_M-00002-of-00003.gguf").as_deref(),
            Some("Q4_K_M")
        );
        assert_eq!(
            quant_of("GLM-4.7-Flash-UD-Q4_K_XL.gguf").as_deref(),
            Some("UD-Q4_K_XL")
        );
        assert_eq!(
            quant_of("Qwen3.8-27B-UD-IQ4_XS.gguf").as_deref(),
            Some("UD-IQ4_XS")
        );
        assert_eq!(quant_of("gemma-4-E2B-it-Q4_K_M.gguf").as_deref(), Some("Q4_K_M"));
        assert_eq!(quant_of("model-Q4_K_S.gguf").as_deref(), Some("Q4_K_S"));
        assert_eq!(quant_of("no-quant-here.gguf"), None);
    }

    #[test]
    fn shards_and_projectors_are_classified() {
        assert!(is_shard("Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf"));
        assert!(!is_shard("GLM-4.7-Flash-UD-Q4_K_XL.gguf"));
        assert!(is_projector("mmproj-F16.gguf"));
        assert!(is_projector("sub/mmproj-Qwen4-35B-A3B-Q8_0.gguf"));
        assert!(is_draft("mtp-Qwen4-35B-A3B-BF16.gguf"));
        assert!(is_lora("Qwen4-35B-A3B-Repair-LoRA.gguf"));
        assert!(is_main("Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf"));
        assert!(!is_main("mmproj-Qwen4-35B-A3B-Q8_0.gguf"));
    }

    fn details(repo: &str, files: &[(&str, u64)], ctx: Option<u64>) -> Details {
        Details {
            repo: repo.into(),
            architecture: Some("qwen4exp".into()),
            context_length: ctx,
            files: files
                .iter()
                .map(|(p, s)| FileEntry {
                    path: (*p).into(),
                    size: *s,
                    sha256: None,
                })
                .collect(),
        }
    }

    #[test]
    fn a_sharded_repo_selects_the_preferred_quant_with_its_projector_in_a_subdir() {
        let d = details(
            "ggml-org/Qwen4-35B-A3B-GGUF",
            &[
                ("Qwen4-35B-A3B-Q2_K-00001-of-00003.gguf", 10),
                ("Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf", 100),
                ("Qwen4-35B-A3B-Q4_K_M-00002-of-00003.gguf", 200),
                ("Qwen4-35B-A3B-Q4_K_M-00003-of-00003.gguf", 300),
                ("Qwen4-35B-A3B-Q8_0-00001-of-00003.gguf", 900),
                ("mmproj-Qwen4-35B-A3B-Q8_0.gguf", 614),
                ("mtp-Qwen4-35B-A3B-BF16.gguf", 376),
            ],
            Some(1048576),
        );
        let models = PathBuf::from("/home/u/models/llama");
        let home = PathBuf::from("/home/u");
        let s = select(&d, &models, &home).unwrap();
        assert_eq!(s.quant, "Q4_K_M");
        assert_eq!(s.id, "Qwen4-35B-A3B-Q4_K_M");
        assert_eq!(s.dest, "/home/u/models/llama/Qwen4-35B-A3B-Q4_K_M");
        assert_eq!(s.dest_display, "~/models/llama/Qwen4-35B-A3B-Q4_K_M");
        assert_eq!(s.files.len(), 4, "3 shards + projector: {:?}", s.files);
        assert_eq!(s.total_bytes, 100 + 200 + 300 + 614);
        assert_eq!(s.context_length, Some(1048576));
        assert!(
            s.section.contains("[Qwen4-35B-A3B-Q4_K_M]") && s.section.contains("c = 1048576"),
            "{}",
            s.section
        );
    }

    #[test]
    fn a_single_text_only_file_lands_at_the_top_level_with_the_stem_as_id() {
        let d = details(
            "unsloth/GLM-4.7-Flash-GGUF",
            &[("GLM-4.7-Flash-UD-Q4_K_XL.gguf", 100)],
            Some(202752),
        );
        let models = PathBuf::from("/m");
        let home = PathBuf::from("/home/u");
        let s = select(&d, &models, &home).unwrap();
        assert_eq!(s.id, "GLM-4.7-Flash-UD-Q4_K_XL");
        assert_eq!(s.dest, "/m");
        assert_eq!(s.files.len(), 1);
        // A single file next to a projector needs a subdirectory.
        let d2 = details(
            "unsloth/gemma-4-E2B-it-GGUF",
            &[
                ("gemma-4-E2B-it-Q4_K_M.gguf", 100),
                ("mmproj-F16.gguf", 9),
            ],
            Some(131072),
        );
        let s2 = select(&d2, &models, &home).unwrap();
        assert_eq!(s2.id, "gemma-4-E2B-it-Q4_K_M");
        assert_eq!(s2.dest, "/m/gemma-4-E2B-it-Q4_K_M");
        assert_eq!(s2.files.len(), 2);
    }

    #[test]
    fn a_repo_with_no_known_quant_still_selects_the_file() {
        let d = details(
            "someone/Tiny-GGUF-GGUF",
            &[("Tiny-odd.gguf", 50)],
            None,
        );
        let s = select(&d, &PathBuf::from("/m"), &PathBuf::from("/h")).unwrap();
        assert_eq!(s.quant, "", "the unknown group: {:?}", s.quant);
        assert_eq!(s.id, "Tiny-odd");
        assert_eq!(s.section, "", "no recommended context -> no section");
    }

    #[test]
    fn provenance_upserts_by_basename() {
        let old = "a.gguf\trepo\tp\toldsha\t5\nb.gguf\trepo\tp\tsha\t6\n";
        let row = prov_row("a.gguf", "repo", "p", "newsha", 5);
        let out = upsert_provenance(old, &[row]);
        assert!(out.contains("newsha") && !out.contains("oldsha"));
        assert!(out.contains("b.gguf"));
        assert_eq!(out.lines().count(), 2);
    }

    #[test]
    fn the_ini_section_is_added_only_when_missing() {
        let ini = "; header\n[*]\nc = 65536\n";
        let section = "[new-id]\nc = 1048576\n";
        let out = ini_add_section(ini, "new-id", section).unwrap();
        assert!(out.ends_with("\n\n[new-id]\nc = 1048576\n"), "{out:?}");
        assert!(ini_add_section(&out, "new-id", section).is_none());
        assert!(ini_add_section(ini, "x", "").is_none());
    }

    #[test]
    fn the_fetch_recipe_lines_go_before_fetch_verify_and_do_not_repeat() {
        let script = "#!/usr/bin/env bash\nfetch a/b c.gguf \"$HOME/models/llama\"\n\nfetch_verify \"$HOME/models/llama\"\necho done\n";
        let line = fetch_line("ggml-org/Qwen4-35B-A3B-GGUF", "Q4/x.gguf", "$HOME/models/llama/Qwen4");
        let out = fetch_recipe_add(script, "ggml-org/Qwen4-35B-A3B-GGUF", &[line.clone()]).unwrap();
        let idx_fetch = out.find(&line).unwrap();
        let idx_verify = out.find("fetch_verify").unwrap();
        assert!(idx_fetch < idx_verify, "{out}");
        assert!(out.contains("# --- los huggingface: ggml-org/Qwen4-35B-A3B-GGUF"));
        assert!(fetch_recipe_add(&out, "ggml-org/Qwen4-35B-A3B-GGUF", &[line]).is_none());
    }

    #[test]
    fn the_api_urls_carry_the_query_and_the_blobs_flag() {
        assert_eq!(
            search_url(HF_ENDPOINT, "qwen 4"),
            "https://huggingface.co/api/models?search=qwen%204&filter=gguf&sort=downloads&direction=-1&limit=20"
        );
        assert_eq!(
            details_url(HF_ENDPOINT, "ggml-org/Qwen4-35B-A3B-GGUF"),
            "https://huggingface.co/api/models/ggml-org/Qwen4-35B-A3B-GGUF?blobs=true"
        );
        assert_eq!(
            file_url(HF_ENDPOINT, "unsloth/Qwen3.8-27B-GGUF", "UD-Q4_K_M/a b.gguf"),
            "https://huggingface.co/unsloth/Qwen3.8-27B-GGUF/resolve/main/UD-Q4_K_M/a%20b.gguf"
        );
    }

    #[test]
    fn repo_base_strips_the_gguf_suffix_and_sanitizes() {
        assert_eq!(repo_base("unsloth/Qwen3.8-27B-GGUF"), "Qwen3.8-27B");
        assert_eq!(repo_base("ggml-org/Qwen4-35B-A3B-GGUF"), "Qwen4-35B-A3B");
        assert_eq!(repo_base("someone/Model gguf"), "Model_gguf");
    }
}
