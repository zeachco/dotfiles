// Remote los: one model pool across machines. A box lists the other los
// servers it federates with (remotes.json); the daemon polls each one's
// /v1/peers; the request path (:7080) merges every box's models into one pool
// and forwards a request for a remote model to the box that serves it.
//
// Two halves live here:
//   - the config: remotes.json (Remote, Remotes, read, write), the same
//     shape as overrides.rs -- a JSON file under $XDG_CONFIG_HOME, re-read on
//     every heartbeat, atomic write.
//   - the runtime pool: what the polls collected (RemoteState, PeerModel) and
//     the merge that turns "local list + every up remote's list" into one
//     serve-per-id view (resolve_pool). The daemon fills the pool; the proxy
//     reads it. One source of truth, so the TUI, /v1/models and the forward
//     target never disagree about who serves a model.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config;
use crate::http;
use crate::router;

// ---- the config: remotes.json ------------------------------------------------------

/// One federated los server. `url` is its request path (port 7080 by default),
/// `http://` only -- src/http.rs has no TLS. `name` is the label the TUI, the
/// log and a serve-from pin use; it defaults to the host part of the URL.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Remote {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

impl Remote {
    /// The display name: the explicit one, else the host part of the URL
    /// (no port, no scheme).
    pub fn name(&self) -> String {
        match &self.name {
            Some(n) if !n.trim().is_empty() => n.trim().to_string(),
            _ => host_of(&self.url).to_string(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Remotes {
    #[serde(default)]
    pub remotes: Vec<Remote>,
}

/// The host part of an `http://host[:port]/...` URL: no scheme, no port, no
/// path. Brackets around an IPv6 host are stripped.
pub fn host_of(url: &str) -> &str {
    let rest = url.strip_prefix("http://").unwrap_or(url);
    let authority = rest.split('/').next().unwrap_or(rest);
    if let Some(inner) = authority.strip_prefix('[')
        && let Some(end) = inner.find(']')
    {
        return &inner[..end];
    }
    authority.split(':').next().unwrap_or(authority)
}

/// The `LOS_REMOTES` env form: a comma-separated list of URLs, each a remote
/// with no explicit name (the host of the URL) and enabled. Set it and the
/// file is ignored -- the quick path for tests and scripts.
pub fn parse_env(spec: &str) -> Remotes {
    let remotes = spec
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|url| Remote {
            url: url.to_string(),
            name: None,
            enabled: true,
        })
        .collect();
    Remotes { remotes }
}

/// The configured remotes. LOS_REMOTES wins; else remotes.json; else empty.
pub fn read() -> Remotes {
    if let Ok(spec) = std::env::var("LOS_REMOTES") {
        return parse_env(&spec);
    }
    read_file(&config::remotes_file())
}

/// Parse a remotes.json file. A missing or malformed file is empty, never an
/// error: one bad line must not take the pool down.
pub fn read_file(path: &PathBuf) -> Remotes {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Atomic (tmp + rename), the same rule as overrides.rs: the daemon may read
/// at any moment and must never see a half-written intent.
pub fn write(remotes: &Remotes) -> Result<(), String> {
    let path = config::remotes_file();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let body = serde_json::to_string_pretty(remotes).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, body).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    Ok(())
}

/// Validation for `los remote add` and the TUI: an http:// URL with a host,
/// and a name no other remote (or the local box) already uses.
pub fn validate(remotes: &Remotes, local_name: &str) -> Result<(), String> {
    let mut seen: Vec<String> = Vec::new();
    for r in &remotes.remotes {
        if !r.url.starts_with("http://") {
            return Err(format!(
                "{}: url must be http:// (no TLS in los; the servers are on the local network)",
                r.url
            ));
        }
        if host_of(&r.url).is_empty() {
            return Err(format!("{}: no host in the url", r.url));
        }
        let name = r.name();
        if name == local_name {
            return Err(format!("{name}: that is the local box's own name"));
        }
        if seen.contains(&name) {
            return Err(format!("{name}: another remote already uses this name"));
        }
        seen.push(name);
    }
    Ok(())
}

// ---- the runtime pool: what the polls collected -------------------------------------

/// One model as a remote reports it through /v1/peers. Leaner than
/// router::Model: the hub needs the id, the state and the card essentials to
/// merge and serve; it never holds a remote model's weights or slots.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PeerModel {
    pub id: String,
    pub state: String,
    #[serde(default)]
    pub architecture: Option<Value>,
    #[serde(default)]
    pub context_length: Option<i64>,
}

/// One remote's latest poll, as the daemon stores it and the TUI shows it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteState {
    pub name: String,
    pub url: String,
    /// "up" (answered with a model list), "unsupported" (no /v1/peers: an old
    /// los), "down" (unreachable or a bad reply).
    pub status: String,
    pub models: Vec<PeerModel>,
    pub free_gtt: Option<u64>,
    /// Unix seconds of the last poll, for the TUI's "how long ago"; None
    /// until the first poll lands.
    pub last_poll: Option<u64>,
}

/// The whole pool: one entry per configured remote that has been polled at
/// least once. The daemon rebuilds it every heartbeat; the proxy reads it.
#[derive(Clone, Debug, Default)]
pub struct RemotePool {
    pub remotes: Vec<RemoteState>,
}

// ---- the poll: GET /v1/peers on a remote --------------------------------------------

/// The reply a remote's /v1/peers carries. The remote's self-reported name is
/// not part of it: the name this box configured for the peer is the canonical
/// one (the serve-from pins and the logs use it), so the poll does not read it.
#[derive(Deserialize)]
struct PeerReply {
    #[serde(default)]
    models: Vec<PeerModel>,
    #[serde(default)]
    free_gtt: Option<u64>,
}

/// The outcome of polling one remote. The three cases the pool must keep
/// apart: it answered (Up), it runs a los too old to know /v1/peers
/// (Unsupported), or it is not there / answered nonsense (Down).
pub enum PollResult {
    Up {
        models: Vec<PeerModel>,
        free_gtt: Option<u64>,
    },
    Unsupported,
    Down(String),
}

/// Poll one remote's /v1/peers. A 5 s timeout is the shape every router call
/// in the daemon uses; a remote that does not answer in it is Down for this
/// tick and Up again on the next.
pub fn poll(url: &str, timeout: Duration) -> PollResult {
    let peers = format!("{}/v1/peers", url.trim_end_matches('/'));
    match http::request("GET", &peers, None, timeout) {
        Err(e) => PollResult::Down(e.to_string()),
        Ok(resp) if resp.status == 404 => PollResult::Unsupported,
        Ok(resp) if (200..300).contains(&resp.status) => {
            match serde_json::from_str::<PeerReply>(&resp.body) {
                Ok(reply) => PollResult::Up {
                    models: reply.models,
                    free_gtt: reply.free_gtt,
                },
                Err(e) => PollResult::Down(format!("bad /v1/peers reply: {e}")),
            }
        }
        Ok(resp) => PollResult::Down(format!("HTTP {}", resp.status)),
    }
}

// ---- the merge: one serve per id ----------------------------------------------------

/// One entry of the merged pool: a model id and the box that serves it.
/// `peer` is None for the local box, Some(name) for a remote; `url` is the
/// serving server's base URL (the remote's :7080 for a remote model).
#[derive(Clone, Debug)]
pub struct Serve {
    pub id: String,
    pub state: String,
    pub peer: Option<String>,
    pub url: String,
    pub architecture: Option<Value>,
    pub context_length: Option<i64>,
}

impl Serve {
    /// The log/label form: the bare id for local, `name/id` for a remote.
    pub fn label(&self) -> String {
        match &self.peer {
            None => self.id.clone(),
            Some(p) => format!("{p}/{}", self.id),
        }
    }
}

/// The merged pool: every id any UP server lists, once each, with the box
/// that serves it.
///
/// The rule, in order:
///   1. a serve-from pin names the server; when that server lists the id and
///      is up, it serves. A pin to a server that does not list the id (or is
///      down) falls back to the default rather than 404ing.
///   2. no pin: the local box wins when it lists the id (the safe default and
///      the pre-federation behaviour); else the first up remote that lists it,
///      in file order.
///
/// `pins` maps model id -> server name (the overrides file's serve_from). The
/// literal "local" always means the local box, whatever its name is.
pub fn resolve_pool(
    local: &[router::Model],
    local_url: &str,
    local_name: &str,
    pool: &RemotePool,
    pins: &HashMap<String, String>,
) -> Vec<Serve> {
    // The servers in preference order: local first, then the up remotes in
    // file order. Down and unsupported remotes contribute nothing.
    let mut names: Vec<&str> = vec![local_name];
    let mut urls: Vec<&str> = vec![local_url];
    let mut listings: Vec<Vec<(String, PeerModel)>> = vec![
        local
            .iter()
            .map(|m| (m.id.clone(), peer_model_of(m)))
            .collect(),
    ];
    for r in &pool.remotes {
        if r.status == "up" {
            names.push(&r.name);
            urls.push(&r.url);
            listings.push(r.models.iter().map(|m| (m.id.clone(), m.clone())).collect());
        }
    }

    // The union of ids, local first, then each remote's new ids in order: the
    // list the TUI and /v1/models walk stays stable and predictable.
    let mut ids: Vec<String> = Vec::new();
    for listing in &listings {
        for (id, _) in listing {
            if !ids.contains(id) {
                ids.push(id.clone());
            }
        }
    }

    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        // The servers that list this id, in preference order.
        let hosts: Vec<usize> = listings
            .iter()
            .enumerate()
            .filter(|(_, l)| l.iter().any(|(mid, _)| *mid == id))
            .map(|(i, _)| i)
            .collect();
        let Some(&first) = hosts.first() else {
            continue;
        };
        // The default server: local (index 0) when it lists the id, else the
        // first up remote that does.
        let default = if hosts.contains(&0) { 0 } else { first };
        let chosen = match pins.get(&id) {
            Some(p) => {
                let pin = p.as_str();
                let pin_is_local = pin == "local" || pin == local_name;
                // Index 0 is the local box: the pin reaches it when it names
                // "local" or this box's own name. Any other index is a remote:
                // the pin reaches it by its name. A pin that names no up server
                // listing the id falls back to the default, never a 404.
                hosts
                    .iter()
                    .copied()
                    .find(|&i| {
                        if i == 0 {
                            pin_is_local
                        } else {
                            names[i] == pin
                        }
                    })
                    .unwrap_or(default)
            }
            None => default,
        };
        let state = listings[chosen]
            .iter()
            .find(|(mid, _)| *mid == id)
            .map(|(_, m)| m.clone())
            .unwrap_or_default();
        out.push(Serve {
            id,
            state: state.state,
            peer: if chosen == 0 {
                None
            } else {
                Some(names[chosen].to_string())
            },
            url: urls[chosen].to_string(),
            architecture: state.architecture,
            context_length: state.context_length,
        });
    }
    out
}

/// A local router model as the pool carries it (the id, state and card
/// essentials; the hub never needs a remote model's args or slots).
fn peer_model_of(m: &router::Model) -> PeerModel {
    PeerModel {
        id: m.id.clone(),
        state: m.state.clone(),
        architecture: m.architecture.clone(),
        context_length: m.context_length,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(id: &str, state: &str) -> router::Model {
        router::Model {
            id: id.into(),
            state: state.into(),
            ..Default::default()
        }
    }

    fn remote_state(name: &str, url: &str, status: &str, models: Vec<&str>) -> RemoteState {
        RemoteState {
            name: name.into(),
            url: url.into(),
            status: status.into(),
            models: models
                .into_iter()
                .map(|id| PeerModel {
                    id: id.into(),
                    state: "loaded".into(),
                    ..Default::default()
                })
                .collect(),
            free_gtt: None,
            last_poll: None,
        }
    }

    #[test]
    fn host_of_strips_scheme_port_and_path() {
        assert_eq!(host_of("http://smallbox:7080"), "smallbox");
        assert_eq!(host_of("http://1.2.3.4:7080/v1/peers"), "1.2.3.4");
        assert_eq!(host_of("http://[::1]:7080"), "::1");
        assert_eq!(host_of("smallbox"), "smallbox");
    }

    #[test]
    fn remote_name_defaults_to_the_host() {
        let r = Remote {
            url: "http://smallbox:7080".into(),
            name: None,
            enabled: true,
        };
        assert_eq!(r.name(), "smallbox");
        let r = Remote {
            url: "http://1.2.3.4:7080".into(),
            name: Some("  cab ".into()),
            enabled: true,
        };
        assert_eq!(r.name(), "cab");
    }

    #[test]
    fn parse_env_splits_on_commas() {
        let r = parse_env("http://a:7080, http://b:7080 ,,");
        assert_eq!(r.remotes.len(), 2);
        assert_eq!(r.remotes[0].name(), "a");
        assert_eq!(r.remotes[1].url, "http://b:7080");
        assert!(r.remotes[1].enabled);
    }

    #[test]
    fn read_file_roundtrips_and_tolerates_garbage() {
        let dir = std::env::temp_dir().join(format!("los-remotes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("remotes.json");
        std::fs::write(
            &path,
            r#"{"remotes":[{"url":"http://smallbox:7080","enabled":true}]}"#,
        )
        .unwrap();
        let r = read_file(&path);
        assert_eq!(r.remotes.len(), 1);
        assert_eq!(r.remotes[0].name(), "smallbox");
        // A missing file and a malformed file are both empty, never a panic.
        assert!(read_file(&dir.join("nope.json")).remotes.is_empty());
        std::fs::write(&path, "{ not json").unwrap();
        assert!(read_file(&path).remotes.is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn validate_rejects_https_duplicate_and_local_names() {
        let ok = Remotes {
            remotes: vec![Remote {
                url: "http://smallbox:7080".into(),
                name: Some("cab".into()),
                enabled: true,
            }],
        };
        assert!(validate(&ok, "local").is_ok());

        let https = Remotes {
            remotes: vec![Remote {
                url: "https://smallbox:7080".into(),
                name: None,
                enabled: true,
            }],
        };
        assert!(validate(&https, "local").is_err());

        let dup = Remotes {
            remotes: vec![
                Remote {
                    url: "http://a:7080".into(),
                    name: Some("x".into()),
                    enabled: true,
                },
                Remote {
                    url: "http://b:7080".into(),
                    name: Some("x".into()),
                    enabled: true,
                },
            ],
        };
        assert!(validate(&dup, "local").is_err());

        let self_named = Remotes {
            remotes: vec![Remote {
                url: "http://a:7080".into(),
                name: Some("local".into()),
                enabled: true,
            }],
        };
        assert!(validate(&self_named, "local").is_err());
    }

    #[test]
    fn pool_local_only_has_no_peer() {
        let local = vec![local("deepseek", "loaded")];
        let pool = RemotePool::default();
        let pins = HashMap::new();
        let got = resolve_pool(&local, "http://127.0.0.1:7070", "local", &pool, &pins);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, "deepseek");
        assert_eq!(got[0].peer, None);
    }

    #[test]
    fn pool_local_wins_without_a_pin() {
        let local = vec![local("qwen", "loaded"), local("deepseek", "loaded")];
        let pool = RemotePool {
            remotes: vec![remote_state(
                "smallbox",
                "http://smallbox:7080",
                "up",
                vec!["qwen", "gemma"],
            )],
        };
        let pins = HashMap::new();
        let got = resolve_pool(&local, "http://x:7070", "local", &pool, &pins);
        let qwen = got.iter().find(|s| s.id == "qwen").unwrap();
        assert_eq!(qwen.peer, None, "local wins an unpinneed collision");
        let gemma = got.iter().find(|s| s.id == "gemma").unwrap();
        assert_eq!(gemma.peer.as_deref(), Some("smallbox"));
        assert_eq!(gemma.url, "http://smallbox:7080");
        assert_eq!(gemma.label(), "smallbox/gemma");
    }

    #[test]
    fn pool_pin_moves_a_collision_to_the_remote() {
        let local = vec![local("qwen", "loaded")];
        let pool = RemotePool {
            remotes: vec![remote_state(
                "smallbox",
                "http://smallbox:7080",
                "up",
                vec!["qwen"],
            )],
        };
        let mut pins = HashMap::new();
        pins.insert("qwen".to_string(), "smallbox".to_string());
        let got = resolve_pool(&local, "http://x:7070", "local", &pool, &pins);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].peer.as_deref(), Some("smallbox"));
        assert_eq!(got[0].url, "http://smallbox:7080");
    }

    #[test]
    fn pool_pin_to_nowhere_falls_back_to_local() {
        let local = vec![local("qwen", "loaded")];
        let pool = RemotePool::default();
        let mut pins = HashMap::new();
        pins.insert("qwen".to_string(), "ghost".to_string());
        let got = resolve_pool(&local, "http://x:7070", "local", &pool, &pins);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].peer, None, "a dead pin must not 404 a local model");
    }

    #[test]
    fn pool_down_and_unsupported_remotes_contribute_nothing() {
        let local = vec![local("deepseek", "loaded")];
        let pool = RemotePool {
            remotes: vec![
                remote_state("down", "http://down:7080", "down", vec!["gemma"]),
                remote_state("old", "http://old:7080", "unsupported", vec!["llama"]),
            ],
        };
        let pins = HashMap::new();
        let got = resolve_pool(&local, "http://x:7070", "local", &pool, &pins);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, "deepseek");
    }

    #[test]
    fn pool_first_remote_wins_a_remote_to_remote_collision() {
        let local: Vec<router::Model> = vec![];
        let pool = RemotePool {
            remotes: vec![
                remote_state("first", "http://first:7080", "up", vec!["shared"]),
                remote_state("second", "http://second:7080", "up", vec!["shared"]),
            ],
        };
        let pins = HashMap::new();
        let got = resolve_pool(&local, "http://x:7070", "local", &pool, &pins);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].peer.as_deref(), Some("first"));
    }
}
