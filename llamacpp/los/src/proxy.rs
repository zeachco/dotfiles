// The request path: the HTTP front on :7080 -- the old node autorouter, now
// inside the daemon. Every request a harness client sends goes through here:
// `auto` and the auto-* tiers resolve to a model that is ENABLED (auto-load
// on, per the overrides file the los TUI writes) AND resident (loaded or
// sleeping), every request is logged to the daemon's journal, and the slot
// leases that gate the box's agents live here too.
//
// Shape for shape it follows the node autorouter it replaces (specs/los.md,
// "The request path"): the same endpoints, the same response bodies, the same
// routing policy and the same lease contract, so llamacpp-sync, pi's
// llamacpp-discover and slot-gate, opencode, claude-llamacpp and bin/subslots
// keep working unchanged. The contract is pinned by tests/autorouter/ inside
// this crate (llamacpp/los/tests/autorouter/), which spawns this binary against
// a fake upstream.
//
// One thread per connection, std::net only: the binary keeps its dependency
// list (serde + serde_json + ratatui + libc). Responses stream: a generation
// is copied chunk by chunk, never buffered whole.

use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::remotes::{self, RemotePool};
use crate::util::log;
use crate::{capture, config, gpu, http, overrides, router, util};

/// How long the router's model list is reused (the node autorouter's
/// MODELS_CACHE_MS): routing decisions and slot views read it per request.
const MODELS_CACHE: Duration = Duration::from_secs(3);
/// route() polls the loaded state this often while a default load runs, and
/// gives up after LOAD_WAIT (the node autorouter's LOAD_POLL_MS / LOAD_WAIT_MS).
const LOAD_POLL: Duration = Duration::from_secs(2);
const LOAD_WAIT: Duration = Duration::from_secs(120);
/// The request body ceiling (the node autorouter's 256 MiB).
const MAX_BODY: usize = 256 * 1024 * 1024;
/// The cap on every line the request parser reads -- the request line, the
/// header lines, and each chunk size line: a client that never sends a
/// newline would otherwise grow the read buffer without bound (the node
/// autorouter's parser capped headers too). The 64 KiB head total matches
/// http.rs's cap on response headers.
const MAX_LINE: usize = 16 * 1024;
const MAX_HEAD_TOTAL: usize = 64 * 1024;
/// A lease token is shown by its first 8 characters in the view and gone lists.
const TOKEN_DISPLAY_LEN: usize = 8;
/// The arbiter's ceiling on outstanding leases.
const MAX_LEASES: usize = 32;
/// The wait queue's poll and default deadline (the node autorouter's
/// SLOTS_POLL_MS and 300 s default).
const WAIT_POLL: Duration = Duration::from_millis(500);
const WAIT_DEFAULT_MS: u64 = 300_000;
const WAIT_MIN_MS: u64 = 1_000;
const WAIT_MAX_MS: u64 = 15 * 60_000;
/// The upstream request ceiling: the router's own -to is 3600 s.
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(35 * 60);
/// The session affinity map's entry ceiling (session-affinity): past it the
/// least-recently-used session forgets its box.
const AFFINITY_CAP: usize = 1024;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ---- the overrides file ------------------------------------------------------------
//
// The file's shape lives in overrides.rs -- one definition for every reader
// and writer (the TUI's menu, the delete op's forget, this proxy). The proxy
// reads it fresh on every decision: the file is tiny, and a TUI edit must
// land on the very next request.

// ---- the routing policy --------------------------------------------------------------

/// The decision WITHOUT side effects: what is resident and which model `auto`
/// would use right now. Never loads anything (the node autorouter's observe()).
struct Decision {
    target: Option<String>,
    card: Option<router::Model>,
    reason: String,
    candidates: Vec<Value>,
    free_gib: Option<f64>,
}

/// One tier's decision: the first member (preference order) the router reports
/// resident. `members` is the tier minus the unlisted overrides, in preference
/// order; `missing` lists the members the router knows but has not loaded,
/// `unknown` the ones it lacks (the node autorouter's observeTier()).
struct TierDecision {
    alias: String,
    target: Option<String>,
    card: Option<router::Model>,
    /// The box that serves the target (remote-los-federation): None when no
    /// member is resident, otherwise the merged-pool entry -- a remote member
    /// carries its box's url, a local one the local router. The chat tier
    /// branch forwards to it.
    target_serve: Option<remotes::Serve>,
    members: Vec<String>,
    resident: Vec<String>,
    missing: Vec<String>,
    unknown: Vec<String>,
    reason: String,
}

/// The session affinity map (session-affinity): session key -> the base URL
/// of the box that session last landed on, so its next turn asks for that box
/// first and the KV cache stays warm on one machine. A VecDeque LRU: get()
/// moves an entry to the back (most recently used); put() appends and evicts
/// from the front past the cap. In-memory only -- losing entries costs one
/// recompute, nothing more.
struct AffinityMap {
    cap: usize,
    entries: VecDeque<(String, String)>,
}

impl AffinityMap {
    fn new(cap: usize) -> AffinityMap {
        AffinityMap {
            cap,
            entries: VecDeque::new(),
        }
    }

    /// The box a session last landed on. A hit moves the entry to the back.
    fn get(&mut self, key: &str) -> Option<&str> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let entry = self.entries.remove(pos)?;
        self.entries.push_back(entry);
        let (_, url) = self.entries.back()?;
        Some(url.as_str())
    }

    /// Record where a session landed; past the cap the oldest entry goes.
    fn put(&mut self, key: &str, url: &str) {
        self.entries.retain(|(k, _)| k != key);
        self.entries.push_back((key.to_string(), url.to_string()));
        while self.entries.len() > self.cap {
            self.entries.pop_front();
        }
    }
}

/// The session key for affinity: `x-session-affinity` first (pi's provider
/// sends a hash of the system prompt there), else `x-session-id`. None = no
/// affinity -- the request routes exactly as it does without the map.
fn session_key(req: &Request) -> Option<String> {
    req.header("x-session-affinity")
        .or_else(|| req.header("x-session-id"))
        .map(str::to_string)
}

struct Proxy {
    upstream: String,
    cache: Mutex<(Instant, Vec<router::Model>)>,
    leases: LeaseState,
    /// The federated pool (remote-los-federation): the daemon's last poll of
    /// every remote los, read per request to merge the pool and pick a forward
    /// target. Shared with the daemon through an Arc, so it is always fresh.
    #[allow(dead_code)]
    pool: Arc<Mutex<RemotePool>>,
    /// Session affinity (session-affinity): which box each session last
    /// landed on. One thread per connection, so a plain lock is enough.
    affinity: Mutex<AffinityMap>,
}

impl Proxy {
    fn new(upstream: String, pool: Arc<Mutex<RemotePool>>) -> Proxy {
        Proxy {
            upstream,
            cache: Mutex::new((Instant::now() - MODELS_CACHE, Vec::new())),
            leases: LeaseState::new(),
            pool,
            affinity: Mutex::new(AffinityMap::new(AFFINITY_CAP)),
        }
    }

    /// The router's model list, cached for MODELS_CACHE. force=true re-reads
    /// (route()'s load-wait polls must not see a stale list). An empty answer
    /// (the router down) is NOT cached: the next request tries again.
    fn models(&self, force: bool) -> Vec<router::Model> {
        let mut cache = self.cache.lock().unwrap();
        if !force && !cache.1.is_empty() && cache.0.elapsed() < MODELS_CACHE {
            return cache.1.clone();
        }
        let models = router::models(&self.upstream, Duration::from_secs(5)).unwrap_or_default();
        if !models.is_empty() {
            *cache = (Instant::now(), models.clone());
        }
        models
    }

    /// The merged pool (remote-los-federation): every model id any UP server
    /// lists -- the local router plus every remote that answered -- once each,
    /// with the box that serves it. The serve-from pins (the overrides file)
    /// name the box for an id more than one lists; with no pin, or a pin to a
    /// box that does not list the id, the local box wins.
    fn merged_pool(&self, models: &[router::Model]) -> Vec<remotes::Serve> {
        let pool = self.pool.lock().unwrap().clone();
        let pins: HashMap<String, String> = overrides::read().serve_from.into_iter().collect();
        remotes::resolve_pool(models, &self.upstream, &config::local_name(), &pool, &pins)
    }

    fn decide(&self, models: &[router::Model]) -> Decision {
        let ov = overrides::read();
        let by_id = |id: &str| models.iter().find(|m| m.id == id).cloned();
        let excluded = |id: &str| ov.excluded.iter().any(|x| x == id);
        let candidates: Vec<router::Model> = models
            .iter()
            .filter(|m| {
                router::is_chat_card(m)
                    && !m.id.to_lowercase().starts_with("gemma-4-")
                    && !excluded(&m.id)
                    && router::is_routable(&m.state)
            })
            .cloned()
            .collect();
        // Resident AND not auto-load-off: an excluded model is never picked,
        // even when it is the resident main.
        let resident = |id: &str| {
            by_id(id)
                .map(|m| router::is_routable(&m.state) && !excluded(id))
                .unwrap_or(false)
        };
        let main = ov.default.clone().unwrap_or_else(config::auto_main);
        let fast = config::auto_fast();
        let free_gib = gpu::free_gtt(&gpu::probe()).map(|b| b as f64 / (1u64 << 30) as f64);
        let cand_json: Vec<Value> = candidates
            .iter()
            .map(|m| {
                json!({
                    "id": m.id,
                    "status": m.state,
                    "ctx": router::per_slot_context(&m.args).or(m.context_length).unwrap_or(0),
                })
            })
            .collect();
        let out = |target: Option<String>, card: Option<router::Model>, reason: String| Decision {
            target,
            card,
            reason,
            candidates: cand_json.clone(),
            free_gib,
        };

        if resident(&main) && resident(&fast) {
            let use_main = free_gib.is_none_or(|f| f >= config::switch_gib());
            let target = if use_main { main } else { fast };
            let card = by_id(&target);
            let free = free_gib.map_or("?".to_string(), |f| format!("{f:.0}"));
            return out(
                Some(target.clone()),
                card,
                format!(
                    "both mains resident; free GTT {free} GiB {} {} GiB -> {target}",
                    if use_main { ">=" } else { "<" },
                    config::switch_gib()
                ),
            );
        }
        if resident(&main) {
            return out(Some(main.clone()), by_id(&main), format!("{main} resident"));
        }
        if resident(&fast) {
            return out(Some(fast.clone()), by_id(&fast), format!("{fast} resident"));
        }
        if !candidates.is_empty() {
            // Largest context among the residents; on a tie the later candidate
            // wins (the same reduce rule as the node autorouter).
            let best = candidates
                .iter()
                .reduce(|a, b| if ctx_of(b) >= ctx_of(a) { b } else { a })
                .cloned()
                .unwrap();
            return out(
                Some(best.id.clone()),
                Some(best),
                format!(
                    "no main resident; largest context among {} resident",
                    candidates.len()
                ),
            );
        }
        let def = ov.default.clone().unwrap_or_else(config::auto_default);
        out(
            Some(def.clone()),
            by_id(&def),
            format!("nothing resident; next request loads {def}"),
        )
    }

    /// The decision WITH the last-resort side effect: when nothing is resident,
    /// load the effective default (the overrides file wins over the env) and
    /// wait for it. Err(message) is the 503 the client gets.
    fn route(&self) -> Result<Decision, String> {
        let def = overrides::read()
            .default
            .unwrap_or_else(config::auto_default);
        let obs = self.decide(&self.models(false));
        if !obs.candidates.is_empty() {
            return Ok(obs);
        }
        // Ask the router to load the default: a non-2xx is NOT an error (an
        // already-loading or already-resident model still ends up loaded).
        let body = json!({"model": def}).to_string();
        let _ = http::request(
            "POST",
            &format!("{}/models/load", self.upstream),
            Some(&body),
            Duration::from_secs(10),
        );
        let deadline = Instant::now() + LOAD_WAIT;
        while Instant::now() < deadline {
            std::thread::sleep(LOAD_POLL);
            let models = self.models(true);
            let card = models.iter().find(|m| m.id == def).cloned();
            let state = card.as_ref().map(|m| m.state.as_str()).unwrap_or("");
            if router::is_routable(state) {
                let mut d = self.decide(&models);
                d.target = Some(def.clone());
                d.card = card;
                d.reason = format!("nothing resident; loaded {def}");
                return Ok(d);
            }
            if state == "failed" {
                return Err(format!(
                    "{def} failed to load on the router; check: los load {def}"
                ));
            }
        }
        Err(format!(
            "timed out waiting for {def} to load; check: los load {def}"
        ))
    }

    /// One tier's decision: members = the tier minus the unlisted overrides;
    /// the first resident member wins. A member's state is read from the merged
    /// pool, so a member may live on a remote box and the tier spans the whole
    /// pool (remote-los-federation). Tiers never load: a member that is not
    /// loaded on its box is `missing`, the user loads it (or names another).
    ///
    /// `session_box` is the box the session affinity map last routed the
    /// session to (chat's tier branch only; display-only callers pass None):
    /// when it still serves a resident member, that member wins instead of
    /// preference order. Affinity never overrides a serve-from pin -- the
    /// resident list comes from the merged pool, which already resolved the
    /// pins -- and a mapped box that no longer serves a resident member falls
    /// through to today's pick.
    fn decide_tier(
        &self,
        alias: &str,
        models: &[router::Model],
        session_box: Option<&str>,
    ) -> TierDecision {
        let ov = overrides::read();
        let members: Vec<String> = config::tiers()
            .into_iter()
            .find(|(a, _)| a == alias)
            .map(|(_, ids)| ids)
            .unwrap_or_default()
            .into_iter()
            .filter(|id| !ov.unlisted.iter().any(|x| x == id))
            .collect();
        // The merged pool: each member's state is the state on the box that
        // serves it, local or remote. With no remotes this is the local list,
        // so a single-box tier behaves exactly as before.
        let pool = self.merged_pool(models);
        let serve_of = |id: &str| pool.iter().find(|s| s.id == id);
        let resident: Vec<String> = members
            .iter()
            .filter(|id| serve_of(id).is_some_and(|s| router::is_routable(&s.state)))
            .cloned()
            .collect();
        // Preference order picks the first resident member; session affinity
        // picks the resident member the mapped box serves instead, when it
        // serves one.
        let preferred = resident.first().cloned();
        let target = session_box
            .and_then(|url| {
                resident
                    .iter()
                    .find(|id| serve_of(id).is_some_and(|s| s.url == url))
                    .cloned()
            })
            .or(preferred);
        // The reason names the affinity pick, so the log and /v1/routing show
        // why the tier left preference order.
        let deviated = target.as_deref() != resident.first().map(String::as_str);
        let via_affinity = session_box.is_some() && deviated;
        let target_serve = target.as_ref().and_then(|id| serve_of(id).cloned());
        // The card: the real local card when the target is local (it carries
        // the argv and slots); a Serve-built card for a remote target.
        let card = target_serve.as_ref().map(|serve| {
            if serve.peer.is_none() {
                models
                    .iter()
                    .find(|m| m.id == serve.id)
                    .cloned()
                    .unwrap_or_else(|| serve_model(serve))
            } else {
                serve_model(serve)
            }
        });
        TierDecision {
            alias: alias.to_string(),
            target: target.clone(),
            card,
            target_serve,
            members: members.clone(),
            missing: members
                .iter()
                .filter(|id| serve_of(id).is_some() && !resident.contains(id))
                .cloned()
                .collect(),
            unknown: members
                .iter()
                .filter(|id| serve_of(id).is_none())
                .cloned()
                .collect(),
            resident,
            reason: match &target {
                Some(t) if via_affinity => format!("{alias}: {t} resident (session affinity)"),
                Some(t) => format!("{alias}: {t} resident"),
                None => format!("{alias}: no member resident"),
            },
        }
    }
}

fn ctx_of(m: &router::Model) -> i64 {
    router::per_slot_context(&m.args)
        .or(m.context_length)
        .unwrap_or(0)
}

/// A card built from a remote peer's Serve: the fields /v1/peers carries
/// (state, architecture, context). argv and preset stay empty -- a remote does
/// not expose them -- so a tier card for a remote target shows what is known.
fn serve_model(serve: &remotes::Serve) -> router::Model {
    router::Model {
        id: serve.id.clone(),
        state: serve.state.clone(),
        args: Vec::new(),
        preset: String::new(),
        n_ctx: None,
        meta_size: None,
        slots: None,
        gtt: 0,
        bytes: 0,
        architecture: serve.architecture.clone(),
        context_length: serve.context_length,
    }
}

/// The router-shaped card GET /v1/models serves for `auto` and the tiers,
/// mirroring the target's own card shape so llamacpp-sync and llamacpp-discover
/// consume it unchanged.
fn alias_card(decision: &Decision, id: &str, upstream: &str, config_value: &Value) -> Value {
    let card = decision.card.as_ref();
    let status = card
        .map(|c| c.state.clone())
        .unwrap_or_else(|| "unloaded".into());
    let name = if id == "auto" {
        format!("Auto Router ({upstream})")
    } else {
        format!("Auto Router {} tier", id.trim_start_matches("auto-"))
    };
    let architecture = card
        .and_then(|c| c.architecture.clone())
        .unwrap_or_else(|| json!({"input_modalities": ["text"], "output_modalities": ["text"]}));
    json!({
        "id": id,
        "name": name,
        "aliases": [],
        "tags": ["autorouter"],
        "object": "model",
        "owned_by": "autorouter",
        "created": now_ms() / 1000,
        "status": {
            "value": status,
            "args": card.map(|c| c.args.clone()).unwrap_or_default(),
            "preset": card.map(|c| c.preset.clone()).unwrap_or_default(),
        },
        "architecture": architecture,
        "context_length": card.and_then(|c| router::per_slot_context(&c.args)).or_else(|| card.and_then(|c| c.context_length)),
        "routing": {
            "target": decision.target,
            "reason": decision.reason,
            "free_gib": decision.free_gib,
            "loadavg": loadavg(),
            "candidates": decision.candidates,
            "config": config_value,
        },
    })
}

/// Load a model on a remote box and wait for it (remote-los-federation): the
/// hub forwards the load to the serving box's :7080 -- its los applies its own
/// gate and GTT rules -- then polls that box's /v1/peers until the model is
/// routable. Same shape as the local default load: LOAD_WAIT deadline, LOAD_POLL
/// cadence. Err is the 503 the client gets.
fn load_remote_wait(serve: &remotes::Serve) -> Result<(), String> {
    let body = json!({"model": serve.id}).to_string();
    // A non-2xx is NOT an error: an already-loading or already-resident model
    // still ends up loaded. A 403 IS: the serving box's load gate refused the
    // load (not resident there, not a favorite), and waiting cannot change
    // that -- fail at once instead of polling to the deadline.
    if let Ok(resp) = http::request(
        "POST",
        &format!("{}/models/load", serve.url),
        Some(&body),
        Duration::from_secs(10),
    ) && resp.status == 403
    {
        let refused = serde_json::from_str::<Value>(&resp.body)
            .ok()
            .and_then(|v| v["error"]["message"].as_str().map(String::from))
            .unwrap_or_else(|| format!("{}: load refused on {}", serve.id, serve.label()));
        return Err(refused);
    }
    let deadline = Instant::now() + LOAD_WAIT;
    while Instant::now() < deadline {
        std::thread::sleep(LOAD_POLL);
        let state = remote_state(&serve.url, &serve.id).unwrap_or_default();
        if router::is_routable(&state) {
            return Ok(());
        }
        if state == "failed" {
            return Err(format!(
                "{} failed to load on {}; check: los load {}",
                serve.id,
                serve.label(),
                serve.id
            ));
        }
    }
    Err(format!(
        "timed out waiting for {} to load on {}",
        serve.id,
        serve.label()
    ))
}

/// The state of `id` on a remote box, read fresh from its /v1/peers. None when
/// the box does not answer: the caller treats it as "not yet routable".
fn remote_state(url: &str, id: &str) -> Option<String> {
    let resp = http::request(
        "GET",
        &format!("{url}/v1/peers"),
        None,
        Duration::from_secs(5),
    )
    .ok()?;
    let v: Value = serde_json::from_str(&resp.body).ok()?;
    v["models"]
        .as_array()?
        .iter()
        .find(|m| m["id"] == json!(id))?
        .get("state")?
        .as_str()
        .map(|s| s.to_string())
}

/// A concrete model card for the merged pool (remote-los-federation): the
/// router-shaped card -- status + architecture, the shape llamacpp-sync
/// requires of every card it reads -- plus the `peer` field naming the box
/// that serves it (null for local). GET /v1/models appends these after the
/// alias cards, so a harness pointing its base URL at :7080 sees one list,
/// local and remote together.
fn concrete_card(serve: &remotes::Serve) -> Value {
    let architecture = serve
        .architecture
        .clone()
        .unwrap_or_else(|| json!({"input_modalities": ["text"], "output_modalities": ["text"]}));
    json!({
        "id": serve.id.clone(),
        "name": serve.id.clone(),
        "aliases": [],
        "tags": ["autorouter"],
        "object": "model",
        "owned_by": "autorouter",
        "created": now_ms() / 1000,
        "peer": serve.peer.clone(),
        "status": {"value": serve.state.clone()},
        "architecture": architecture,
        "context_length": serve.context_length,
    })
}

/// The /proc/loadavg triplet, or null (macOS has no /proc).
fn loadavg() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/loadavg")
            .ok()
            .map(|s| s.split_whitespace().take(3).collect::<Vec<_>>().join(" "))
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

// ---- the slot arbiter ------------------------------------------------------------------

/// One lease: the arbiter's promise that at most (total - headroom) AGENTS are
/// alive against the served model at once. A dead client stops renewing, and
/// its slot is back within one TTL.
#[derive(Clone)]
struct Lease {
    token: String,
    client: String,
    pane: Option<String>,
    kind: String,
    model: String,
    at: u64,
    expires: u64,
}

struct LeaseState {
    inner: Mutex<HashMap<String, Lease>>,
    waiters: AtomicUsize,
}

impl LeaseState {
    fn new() -> LeaseState {
        LeaseState {
            inner: Mutex::new(HashMap::new()),
            waiters: AtomicUsize::new(0),
        }
    }
}

fn public_lease(l: &Lease) -> Value {
    json!({
        "token": l.token,
        "model": l.model,
        "client": l.client,
        "kind": l.kind,
        "pane": l.pane,
        "acquired_at": iso8601(l.at),
        "expires_at": iso8601(l.expires),
        "ttl_left_s": ttl_left(l.expires),
    })
}

fn ttl_left(expires: u64) -> u64 {
    expires.saturating_sub(now_ms()) / 1000
}

/// Drop expired leases, and leases taken against a model that no longer
/// serves: a lease belongs to the model it was taken against, never to the
/// next one. `model` None (nothing resident) prunes by expiry only.
fn live_leases(leases: &mut HashMap<String, Lease>, model: Option<&str>) -> Vec<Lease> {
    let now = now_ms();
    leases.retain(|_, l| l.expires > now && model.is_none_or(|m| l.model == m));
    let mut held: Vec<Lease> = leases.values().cloned().collect();
    held.sort_by_key(|a| a.at);
    held
}

/// A UUID v4 from /dev/urandom (no dependency; the lease tokens are opaque to
/// everyone but their holder).
fn uuid_v4() -> String {
    let mut b = [0u8; 16];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .is_err()
    {
        // Never happens on a box with a kernel; the fallback only has to be
        // unique enough for a loopback arbiter.
        let seed = now_ms() ^ (std::process::id() as u64) << 32;
        for (i, byte) in b.iter_mut().enumerate() {
            *byte = (seed.rotate_left(i as u32 * 7 + 13) ^ (seed >> i)) as u8;
        }
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: Vec<String> = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        hex[0..4].concat(),
        hex[4..6].concat(),
        hex[6..8].concat(),
        hex[8..10].concat(),
        hex[10..16].concat()
    )
}

/// Unix ms as "YYYY-MM-DDTHH:MM:SS.mmmZ" -- the lease timestamps' shape, so
/// clients parse them with the same code they used against the node arbiter.
fn iso8601(ms: u64) -> String {
    let secs = ms / 1000;
    let millis = ms % 1000;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        y,
        m,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60,
        millis
    )
}

/// Days since the unix epoch to a civil date (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u64, u64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // day of era [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // year of era [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // day of year [0, 365]
    let mp = (5 * doy + 2) / 153; // month index, March-based [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // day [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // month [1, 12]
    (y + i64::from(m <= 2), m, d)
}

// ---- the HTTP server -------------------------------------------------------------------

/// The daemon's request path: bind, then one thread per connection. Returns
/// only when the port could not be bound (the daemon keeps watching the
/// router; the request path is off).
pub fn run(upstream: &str, pool: Arc<Mutex<RemotePool>>) {
    let host = config::proxy_host();
    let port = config::proxy_port();
    if port == 0 {
        log("request path: disabled (AUTOROUTER_PORT=0)");
        return;
    }
    // A bare IPv6 host (`::`) needs brackets before the port.
    let addr = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let listener = match TcpListener::bind(&addr) {
        Ok(l) => l,
        Err(e) => {
            log(&format!(
                "request path: cannot bind {addr}: {e} -- the request path is off (another process holds the port; the daemon keeps watching the router)"
            ));
            return;
        }
    };
    log(&format!(
        "request path: listening on http://{addr} (upstream {upstream}; default={} main={} fast={} switch={} GiB; overrides: {})",
        config::auto_default(),
        config::auto_main(),
        config::auto_fast(),
        config::switch_gib(),
        config::autorouter_overrides().display()
    ));
    let proxy = Arc::new(Proxy::new(upstream.to_string(), pool));
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let proxy = proxy.clone();
                std::thread::spawn(move || {
                    let _ = handle_conn(stream, &proxy);
                });
            }
            Err(_) => continue,
        }
    }
}

/// One parsed request.
struct Request {
    method: String,
    /// The routing path, without the query.
    path: String,
    /// The full target (path + query), what the upstream gets on pass-through.
    target: String,
    headers: Vec<(String, String)>,
    /// The client's IP (the connection's peer address), empty when unknown.
    /// Rides into the capture record for the monitoring view's origin icon.
    client_ip: String,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        http::header(&self.headers, name)
    }
}

fn handle_conn(stream: TcpStream, proxy: &Proxy) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(60)))?;
    stream.set_write_timeout(Some(Duration::from_secs(60)))?;
    stream.set_nodelay(true).ok();
    let mut reader = BufReader::new(stream);

    let mut req_line = String::new();
    // The cap binds DURING the read: read_line alone would grow the buffer
    // without bound for a line that never ends. Take stops at the cap, and the
    // over-cap line is refused below.
    if (&mut reader)
        .take(MAX_LINE as u64 + 1)
        .read_line(&mut req_line)?
        == 0
    {
        return Ok(());
    }
    if req_line.len() > MAX_LINE {
        return reject_head(&mut reader, "request line too large");
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let path = target.split('?').next().unwrap_or("/").to_string();

    let mut headers: Vec<(String, String)> = Vec::new();
    let mut head_len = 0usize;
    loop {
        let mut line = String::new();
        let n = (&mut reader)
            .take(MAX_LINE as u64 + 1)
            .read_line(&mut line)?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        head_len += n;
        if line.len() > MAX_LINE || head_len > MAX_HEAD_TOTAL {
            return reject_head(&mut reader, "request head too large");
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let body = match read_body(&mut reader, &headers) {
        Ok(b) => b,
        // The body is over the ceiling, or a chunk size is not hex: the client
        // gets the HTTP answer, not a dropped connection -- a reset reads as a
        // dead router. (A connection that broke mid-body maps here too; the
        // answer write simply fails on a socket that is already gone.)
        Err((status, message)) => {
            log(&format!("req: {method} {path} {status} {message}"));
            let _ = write_json(
                reader.get_mut(),
                status,
                &json!({"error": {"message": message, "type": "invalid_request_error"}}),
            );
            reader
                .get_mut()
                .set_read_timeout(Some(util::DRAIN_TIMEOUT))
                .ok();
            util::drain_rest(&mut reader);
            return Ok(());
        }
    };
    let req = Request {
        method,
        path,
        target,
        headers,
        client_ip: reader
            .get_ref()
            .peer_addr()
            .map(|a| a.ip().to_string())
            .unwrap_or_default(),
        body,
    };

    let started = Instant::now();
    let mut stream = reader.into_inner();
    let outcome = dispatch(&mut stream, proxy, &req);
    let secs = started.elapsed().as_secs_f64();
    match outcome {
        Ok(what) => log(&format!(
            "req: {} {} {} {:.1}s",
            req.method, req.path, what, secs
        )),
        Err(what) => log(&format!(
            "req: {} {} {} ({})",
            req.method, req.path, what.status, what.note
        )),
    }
    let _ = stream.flush();
    Ok(())
}

struct Failed {
    status: u16,
    note: String,
}

/// Read the request body: Content-Length, or chunked (de-chunked to memory;
/// the 256 MiB ceiling applies to both). Err is the HTTP answer a refused
/// body deserves: (413, over the ceiling) or (400, a chunk size that is not
/// hex, or a size line past the per-line cap) -- dropping the connection
/// instead reads as a dead router.
fn read_body(
    reader: &mut BufReader<TcpStream>,
    headers: &[(String, String)],
) -> Result<Vec<u8>, (u16, &'static str)> {
    let broken = || (400u16, "could not read the request body");
    if http::is_chunked(headers) {
        let mut out = Vec::new();
        loop {
            let mut size_line = String::new();
            // The size line is a line the parser reads too: the cap binds
            // DURING the read, the same rule as the request head. A flood
            // with no newline would otherwise grow the buffer without bound.
            let n = (&mut *reader)
                .take(MAX_LINE as u64 + 1)
                .read_line(&mut size_line)
                .map_err(|_| broken())?;
            if n == 0 {
                break;
            }
            if size_line.len() > MAX_LINE {
                return Err((400, "chunk size line too large"));
            }
            let size =
                usize::from_str_radix(size_line.trim().split(';').next().unwrap_or("").trim(), 16)
                    .map_err(|_| (400, "bad chunk size"))?;
            if size == 0 {
                break;
            }
            // saturating: a chunk size near usize::MAX must not wrap the
            // ceiling check into a pass (debug: overflow panic, release: the
            // check passes and the allocation below dies on the spot).
            if size > MAX_BODY.saturating_sub(out.len()) {
                return Err((413, "request body too large"));
            }
            let mut data = vec![0u8; size];
            reader.read_exact(&mut data).map_err(|_| broken())?;
            let mut crlf = [0u8; 2];
            let _ = reader.read_exact(&mut crlf);
            out.extend_from_slice(&data);
        }
        return Ok(out);
    }
    let len = http::content_length(headers).unwrap_or(0);
    if len == 0 {
        return Ok(Vec::new());
    }
    if len > MAX_BODY {
        return Err((413, "request body too large"));
    }
    let mut data = vec![0u8; len];
    reader.read_exact(&mut data).map_err(|_| broken())?;
    Ok(data)
}

fn bad_request(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_string())
}

/// The head went past its cap: answer 431 and drop the connection.
fn reject_head(reader: &mut BufReader<TcpStream>, note: &str) -> io::Result<()> {
    log(&format!("req: 431 {note}"));
    let _ = write_json(
        reader.get_mut(),
        431,
        &json!({"error": {"message": note, "type": "invalid_request_error", "code": "head_too_large"}}),
    );
    reader
        .get_mut()
        .set_read_timeout(Some(util::DRAIN_TIMEOUT))
        .ok();
    util::drain_rest(reader);
    Ok(())
}

/// Route one request to its handler. The Ok value is the log's "what" column
/// ("auto->X 200", "lease claim ..."); the Err is a failure the log notes.
fn dispatch(stream: &mut TcpStream, proxy: &Proxy, req: &Request) -> Result<String, Failed> {
    let (method, path) = (req.method.as_str(), req.path.as_str());
    match (method, path) {
        ("GET", "/v1/models") | ("GET", "/models") => {
            let models = proxy.models(false);
            let decision = proxy.decide(&models);
            let ov = overrides::read();
            let config_value = json!({
                "default": ov.default.clone().unwrap_or_else(config::auto_default),
                "main": ov.default.clone().unwrap_or_else(config::auto_main),
                "fast": config::auto_fast(),
                "switch_gib": config::switch_gib(),
            });
            let mut data = vec![alias_card(
                &decision,
                "auto",
                &proxy.upstream,
                &config_value,
            )];
            for (alias, _) in config::tiers() {
                let t = proxy.decide_tier(&alias, &models, None);
                let mut card = alias_card(
                    &Decision {
                        target: t.target.clone(),
                        card: t.card.clone(),
                        reason: t.reason.clone(),
                        candidates: Vec::new(),
                        free_gib: None,
                    },
                    &alias,
                    &proxy.upstream,
                    &config_value,
                );
                card["routing"] = json!({
                    "target": t.target,
                    "reason": t.reason,
                    "members": t.members,
                    "resident": t.resident,
                    "missing": t.missing,
                });
                data.push(card);
            }
            // The merged pool's concrete cards (remote-los-federation): every
            // pooled id, local and remote, each with its `peer` (null for
            // local). The alias cards stay first -- the pinned contract.
            for serve in proxy.merged_pool(&models) {
                data.push(concrete_card(&serve));
            }
            let what = format!("200 target={}", decision.target.as_deref().unwrap_or("?"));
            write_json(stream, 200, &json!({"object": "list", "data": data})).map_err(io_fail)?;
            Ok(what)
        }
        ("GET", "/v1/routing") | ("GET", "/routing") => {
            let models = proxy.models(false);
            let decision = proxy.decide(&models);
            let ov = overrides::read();
            let mut tiers = serde_json::Map::new();
            for (alias, _) in config::tiers() {
                let t = proxy.decide_tier(&alias, &models, None);
                tiers.insert(
                    alias.clone(),
                    json!({"target": t.target, "reason": t.reason, "resident": t.resident, "missing": t.missing, "unknown": t.unknown}),
                );
            }
            let what = format!("200 target={}", decision.target.as_deref().unwrap_or("?"));
            write_json(
                stream,
                200,
                &json!({
                    "upstream": proxy.upstream,
                    "candidates": decision.candidates,
                    "free_gib": decision.free_gib,
                    "loadavg": loadavg(),
                    "target": decision.target,
                    "card": decision.card.as_ref().map(card_json),
                    "reason": decision.reason,
                    "tiers": tiers,
                    "config": {
                        "default": ov.default.clone().unwrap_or_else(config::auto_default),
                        "main": ov.default.clone().unwrap_or_else(config::auto_main),
                        "fast": config::auto_fast(),
                        "switch_gib": config::switch_gib(),
                        "tiers": config::tiers().into_iter().collect::<HashMap<_, _>>(),
                        "overrides": {
                            "default": ov.default,
                            "excluded": ov.excluded,
                            "unlisted": ov.unlisted,
                        },
                        "overrides_file": config::autorouter_overrides().display().to_string(),
                    },
                }),
            )
            .map_err(io_fail)?;
            Ok(what)
        }
        // The federated-pool endpoint (remote-los-federation): what this box
        // offers to the other los servers it federates with. The concrete model
        // list -- the cards the router's :7070 /v1/models serves -- plus this
        // box's name and free GTT, which is what lets a hub's `auto` make a
        // memory-aware choice across boxes. This is the peer-to-peer endpoint:
        // /v1/models on :7080 (llamacpp-sync consumes it) keeps the alias cards
        // first, then appends these same concrete cards with a peer field.
        ("GET", "/v1/peers") | ("GET", "/peers") => {
            let models = proxy.models(false);
            let cards: Vec<Value> = models
                .iter()
                .map(|m| {
                    json!({
                        "id": m.id,
                        "state": m.state,
                        "architecture": m.architecture,
                        "context_length": m.context_length,
                    })
                })
                .collect();
            let free_gtt = gpu::free_gtt(&gpu::probe());
            write_json(
                stream,
                200,
                &json!({
                    "name": config::local_name(),
                    "up": true,
                    "models": cards,
                    "free_gtt": free_gtt,
                }),
            )
            .map_err(io_fail)?;
            Ok(format!("peers {}", cards.len()))
        }
        ("GET", "/health") => {
            let up = http::request(
                "GET",
                &format!("{}/health", proxy.upstream),
                None,
                Duration::from_secs(2),
            )
            .map(|r| r.ok())
            .unwrap_or(false);
            let status = if up { 200 } else { 503 };
            write_json(
                stream,
                status,
                &json!({"status": if up { "ok" } else { "degraded" }, "upstream": proxy.upstream, "upstream_healthy": up}),
            )
            .map_err(io_fail)?;
            Ok(format!("{status}"))
        }
        ("POST", "/v1/chat/completions") | ("POST", "/v1/completions") => chat(stream, proxy, req),
        ("POST", "/models/load") => model_load(stream, proxy, req),
        ("GET", "/v1/slots") | ("GET", "/slots") => {
            let view = proxy.slots_view_now();
            write_json(stream, 200, &view).map_err(io_fail)?;
            Ok(format!(
                "slots model={} free={}",
                view.get("model").and_then(|v| v.as_str()).unwrap_or("?"),
                view.get("free").and_then(|v| v.as_u64()).unwrap_or(0)
            ))
        }
        ("POST", p)
            if p.ends_with("/slots/claim")
                || p.ends_with("/slots/renew")
                || p.ends_with("/slots/release")
                || p.ends_with("/slots/wait") =>
        {
            lease_op(stream, proxy, req, p)
        }
        _ => {
            // Everything else: raw pass-through (the node autorouter's catch-all).
            let mut up = forward(proxy, req, &req.target, &req.body)?;
            let what = format!("{} passthrough", up.status);
            let note = up.status.to_string();
            raw_response(stream, &mut up, None, None).map_err(io_fail)?;
            if !(200..300).contains(&up.status) {
                return Err(Failed {
                    status: up.status,
                    note,
                });
            }
            Ok(what)
        }
    }
}

/// The target card as the routing endpoint reports it (the node observe()'s
/// `card`: the raw router entry shape is not carried, so the essentials are).
fn card_json(m: &router::Model) -> Value {
    json!({
        "id": m.id,
        "status": {"value": m.state, "args": m.args, "preset": m.preset},
        "architecture": m.architecture,
        "context_length": m.context_length,
    })
}

// ---- the chat / completions handler ----------------------------------------------------

/// What a generation cost, from the response's usage object (the node
/// autorouter did not log tokens; the daemon's request log adds them).
#[derive(Default, Clone, Copy)]
struct Usage {
    completion: u64,
    prompt: u64,
}

fn usage_of(v: &Value) -> Option<Usage> {
    let u = v.get("usage")?;
    Some(Usage {
        completion: u
            .get("completion_tokens")
            .and_then(|x| x.as_u64())
            .unwrap_or(0),
        prompt: u.get("prompt_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
    })
}

fn io_fail(e: io::Error) -> Failed {
    Failed {
        status: 502,
        note: e.to_string(),
    }
}

fn error_body(message: &str, code: Option<&str>) -> Value {
    let mut err = json!({"message": message, "type": "auto_router_error"});
    if let Some(code) = code {
        err["code"] = json!(code);
    }
    json!({"error": err})
}

/// The 503 for a tier with nothing resident: names what to load by hand (the
/// node autorouter's tierEmptyError).
fn tier_empty_error(t: &TierDecision) -> Failed {
    let load = t
        .missing
        .iter()
        .map(|id| format!("los load {id}"))
        .collect::<Vec<_>>()
        .join("  |  ");
    let mut parts = vec![format!("{}: no model of this tier is loaded.", t.alias)];
    if !t.missing.is_empty() {
        parts.push(format!(
            "Available but not loaded: {}. Load one: {}",
            t.missing.join(", "),
            load
        ));
    } else {
        parts.push("None of its models exist on the router.".into());
    }
    if !t.unknown.is_empty() {
        parts.push(format!("Not on the router: {}.", t.unknown.join(", ")));
    }
    Failed {
        status: 503,
        note: format!("tier_empty {}", parts.join(" ")),
    }
}

fn chat(stream: &mut TcpStream, proxy: &Proxy, req: &Request) -> Result<String, Failed> {
    let started = Instant::now();
    // The capture tee: built only when the monitoring addon is subscribed
    // (specs/monitoring.md). The response paths append into it; the record is
    // published after the answer is written, so the hot path never waits on
    // the monitor. With no subscriber this is one atomic load. The namer marks
    // its own requests (X-Los-Namer): they are internal housekeeping, not a
    // session, so the monitor does not capture them.
    let mut tee =
        if capture::should_capture(&req.method, &req.path) && req.header("x-los-namer").is_none() {
            Some(capture::Tee::new())
        } else {
            None
        };
    let parsed: Value = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(_) => {
            write_json(stream, 400, &json!({"error": {"message": "request body is not JSON", "type": "invalid_request_error"}}))
                .map_err(io_fail)?;
            return Ok("400 invalid body".into());
        }
    };
    let alias = parsed
        .get("model")
        .and_then(|v| v.as_str())
        .map(String::from);
    let models = proxy.models(false);

    // Resolve the alias: the body to forward, the model field to write back
    // into the response (None = concrete pass-through), the log label, and the
    // target for the x-autorouter-target header.
    let (forward_body, rewrite, label, header_target, forward_base): (
        Vec<u8>,
        Option<String>,
        String,
        Option<String>,
        String,
    ) = match alias.as_deref() {
        None => {
            // No model field: the node autorouter 404s it as an unknown model.
            let msg = format!(
                "unknown model 'null'; the auto router serves 'auto' plus every model of {}",
                proxy.upstream
            );
            write_json(stream, 404, &error_body(&msg, None)).map_err(io_fail)?;
            return Ok("404 no model".into());
        }
        Some("auto") => match proxy.route() {
            Ok(decision) => {
                let target = decision.target.clone().unwrap_or_default();
                let mut body = parsed.clone();
                body["model"] = json!(target);
                (
                    serde_json::to_vec(&body).unwrap_or_default(),
                    Some("auto".to_string()),
                    format!("auto->{target}"),
                    Some(target),
                    proxy.upstream.clone(),
                )
            }
            Err(msg) => {
                write_json(stream, 503, &error_body(&msg, None)).map_err(io_fail)?;
                return Err(Failed {
                    status: 503,
                    note: "route failed".into(),
                });
            }
        },
        Some(a) if config::tiers().iter().any(|(alias, _)| alias == a) => {
            // Session affinity (session-affinity): the session's last box,
            // looked up before the decision. decide_tier prefers a resident
            // member that box serves; the pick is recorded below.
            let skey = session_key(req);
            let session_box = skey
                .as_deref()
                .and_then(|k| proxy.affinity.lock().unwrap().get(k).map(str::to_string));
            let t = proxy.decide_tier(a, &models, session_box.as_deref());
            match t.target.clone() {
                None => {
                    let f = tier_empty_error(&t);
                    write_json(
                        stream,
                        f.status,
                        &error_body(f.note.trim_start_matches("tier_empty "), Some("tier_empty")),
                    )
                    .map_err(io_fail)?;
                    return Err(f);
                }
                Some(target) => {
                    // The target may live on a remote box: forward to the box
                    // that serves it, and name it <peer>/<model> in the header.
                    let serve = t.target_serve.clone();
                    let base = match &serve {
                        Some(s) if s.peer.is_some() => s.url.clone(),
                        _ => proxy.upstream.clone(),
                    };
                    // Record where the session landed, so its next turn asks
                    // for this box first. A request without a session key
                    // records nothing and routes as before.
                    if let Some(k) = skey.as_deref() {
                        proxy.affinity.lock().unwrap().put(k, &base);
                    }
                    let header = serve
                        .as_ref()
                        .map(|s| s.label())
                        .unwrap_or_else(|| target.clone());
                    let mut body = parsed.clone();
                    body["model"] = json!(target);
                    (
                        serde_json::to_vec(&body).unwrap_or_default(),
                        Some(a.to_string()),
                        format!("{a}->{target}"),
                        Some(header),
                        base,
                    )
                }
            }
        }
        Some(a) => {
            // The merged pool: the local router plus every up remote, each id
            // once, served by the box the serve-from pin (or the local-wins
            // default) names. A remote id forwards to that box; an id no box
            // lists is the 404 below.
            let pool = proxy.merged_pool(&models);
            match pool.iter().find(|serve| serve.id == *a) {
                Some(serve) => {
                    // A remote model that is not loaded: load it on its box
                    // first and wait, then forward. The local path is
                    // untouched -- a local request stays byte-for-byte today's
                    // path (the local router auto-loads), and tiers never load.
                    if serve.peer.is_some()
                        && !router::is_routable(&serve.state)
                        && let Err(msg) = load_remote_wait(serve)
                    {
                        write_json(stream, 503, &error_body(&msg, None)).map_err(io_fail)?;
                        return Err(Failed {
                            status: 503,
                            note: "load failed".into(),
                        });
                    }
                    let base = if serve.peer.is_none() {
                        proxy.upstream.clone()
                    } else {
                        serve.url.clone()
                    };
                    (
                        req.body.clone(),
                        None,
                        serve.label(),
                        Some(serve.label()),
                        base,
                    )
                }
                None => {
                    let msg = format!(
                        "unknown model '{a}'; the auto router serves 'auto' plus every model of {}",
                        proxy.upstream
                    );
                    write_json(
                        stream,
                        404,
                        &json!({"error": {"message": msg, "type": "invalid_request_error"}}),
                    )
                    .map_err(io_fail)?;
                    return Ok(format!("404 unknown {a}"));
                }
            }
        }
    };

    // Overflow (issue #9): when the resolved local target has every slot busy
    // in llama.cpp, the request would queue there; send it to the cloud model
    // instead. Inert without a key (see config::overflow_*): the local path
    // below then answers exactly as before.
    let overflowed: Option<Overflowed> = match header_target.as_deref() {
        // Overflow is the LOCAL box's cloud fallback: a request a remote box
        // serves never overflows here -- its slots are not this box's, and an
        // id pinned to a remote that also exists locally must not probe the
        // local slots.
        Some(target)
            if forward_base == proxy.upstream && overflow_wanted(proxy, &models, target) =>
        {
            overflow_chat(stream, &parsed, target, rewrite.as_deref(), tee.as_mut())?
        }
        _ => None,
    };

    // Forward, then answer: aliased responses get the model field rewritten
    // back to the alias (SSE line by line, JSON whole); concrete ones pass
    // through raw. Both carry x-autorouter-target.
    // Did the request go to the cloud? The capture record names that base as
    // its redirect (the match below moves `overflowed`, so read it first).
    let did_overflow = overflowed.is_some();
    let (status, usage, outcome) = match overflowed {
        Some(v) => v,
        None => {
            let mut up = forward_to(&forward_base, req, &req.target, &forward_body)?;
            let status = up.status;
            let mut usage = None;
            let outcome = match &rewrite {
                Some(alias) if status == 200 && up.is_event_stream() => {
                    usage = sse_rewrite(
                        stream,
                        &mut up,
                        alias,
                        header_target.as_deref(),
                        tee.as_mut(),
                    )
                    .map_err(io_fail)?;
                    format!("{} {}", label, status)
                }
                Some(alias) if status == 200 => {
                    let body = up.read_whole().map_err(io_fail)?;
                    let mut obj: Value =
                        serde_json::from_slice(&body).map_err(|e| io_fail(io::Error::other(e)))?;
                    usage = usage_of(&obj);
                    obj["model"] = json!(alias);
                    let out = serde_json::to_vec(&obj).map_err(|e| io_fail(io::Error::other(e)))?;
                    let len = out.len().to_string();
                    write_head(
                        stream,
                        &up.status_line,
                        &up.headers,
                        Some(&len),
                        false,
                        header_target.as_deref(),
                    )
                    .map_err(io_fail)?;
                    stream.write_all(&out).map_err(io_fail)?;
                    stream.flush().map_err(io_fail)?;
                    if let Some(t) = tee.as_mut() {
                        t.append(&out);
                    }
                    format!("{} {}", label, status)
                }
                _ => {
                    // An error status passes through as the router answered it.
                    raw_response(stream, &mut up, header_target.as_deref(), tee.as_mut())
                        .map_err(io_fail)?;
                    format!("{} {}", label, status)
                }
            };
            (status, usage, outcome)
        }
    };
    // Publish the capture record: the tee owns the aggregated reply, the
    // request body is copied (bounded), and the resolved model and usage come
    // from the rewrite. The early returns above this line are failures the
    // client never got an answer to; they are not captured.
    if let Some(mut t) = tee.take() {
        let model = header_target.clone().unwrap_or_else(|| label.clone());
        // Where the request actually went: the cloud base when it overflowed,
        // else the forwarding base (the local upstream or a remote peer's URL).
        let redirect = if did_overflow {
            config::overflow_base().trim_end_matches('/').to_string()
        } else {
            forward_base.clone()
        };
        capture::publish(capture::CaptureRecord {
            ts: capture::now_secs(),
            method: req.method.clone(),
            path: req.path.clone(),
            model,
            alias: Some(label.clone()),
            headers: req.headers.clone(),
            client_ip: req.client_ip.clone(),
            redirect,
            status,
            secs: started.elapsed().as_secs_f64(),
            usage: usage.map(|u| (u.completion, u.prompt)),
            request_body: capture::capped_body(&req.body),
            response_body: t.take(),
        });
    }
    if let Some(u) = usage {
        return Ok(format!("{outcome} {}tok/{}pr", u.completion, u.prompt));
    }
    Ok(outcome)
}

// ---- the overflow to the cloud (issue #9) -----------------------------------------------

/// The answered tuple of an overflowed chat request: status, usage, and the
/// log's "what" column.
type Overflowed = (u16, Option<Usage>, String);

/// Should this request go to the cloud overflow model?
///
/// Active only when: overflow is enabled, an API key is present, the target's
/// card is loaded, and llama.cpp reports zero free slots for it. The slot
/// state is a direct loopback probe (~ms): the daemon's own slot snapshot is
/// not shared with this proxy, and the lease arbiter's figures are promises,
/// not real capacity -- when llama.cpp still has a free slot the request will
/// NOT queue, so there is nothing to overflow. A failed probe stays local
/// (fail safe), and so does every model that is not loaded: /slots on a
/// sleeping model would wake it (the guard slots_view uses).
fn overflow_wanted(proxy: &Proxy, models: &[router::Model], model_id: &str) -> bool {
    if !config::overflow_enabled() || config::overflow_key().is_none() {
        return false;
    }
    let Some(card) = models.iter().find(|m| m.id == model_id) else {
        return false;
    };
    if card.state != "loaded" {
        return false;
    }
    match router::probe_slots(&proxy.upstream, model_id, Duration::from_secs(2)) {
        Some(s) => s.total > 0 && s.busy >= s.total,
        None => false,
    }
}

/// The overflow failure note: kill the child, log, and hand back "not
/// answered" so the caller falls through to the local path.
fn overflow_failed(child: &mut Child, target: &str, note: &str) -> Option<Overflowed> {
    let _ = child.kill();
    let _ = child.wait();
    log(&format!(
        "overflow {target} -> {}: {note}; local path",
        config::overflow_model()
    ));
    None
}

/// The curl overflow transport. http.rs is plain TCP with no TLS and the
/// crate keeps its dependency list (serde + serde_json + ratatui), so the
/// HTTPS hop to the cloud goes through curl -- the codebase already shells
/// out (herdr.rs, config.rs). The request body is the original parsed JSON
/// with `model` replaced by the overflow model; everything else (messages,
/// stream, temperature) rides along.
///
/// Ok(None) means "not answered yet": curl did not start, the connection
/// failed, or the cloud answered non-2xx -- the caller falls back to the
/// local path. Ok(Some(..)) means the client got the cloud's answer. An
/// error AFTER the response head was written to the client propagates: the
/// answer is already in flight, and falling back now would answer twice.
fn overflow_chat(
    stream: &mut TcpStream,
    parsed: &Value,
    target: &str,
    alias: Option<&str>,
    mut tee: Option<&mut capture::Tee>,
) -> Result<Option<Overflowed>, Failed> {
    let Some(key) = config::overflow_key() else {
        return Ok(None); // unreachable through overflow_wanted; cheap insurance
    };
    let streaming = parsed.get("stream").and_then(|v| v.as_bool()) == Some(true);
    let model = config::overflow_model();
    let base = config::overflow_base().trim_end_matches('/').to_string();
    let url = format!("{base}/chat/completions");
    // The name the client gets back in the response's model field: the alias
    // it asked for (auto / a tier), else the concrete id -- the router's
    // contract holds either way.
    let out_model = alias.unwrap_or(target);

    let mut body = parsed.clone();
    body["model"] = json!(model);
    let body = serde_json::to_vec(&body).map_err(|e| io_fail(io::Error::other(e)))?;

    let mut cmd = Command::new("curl");
    cmd.args([
        "-sS",
        "-N",
        "-D",
        "-",
        "-X",
        "POST",
        url.as_str(),
        "-H",
        &format!("Authorization: Bearer {key}"),
        "-H",
        "Content-Type: application/json",
    ]);
    if streaming {
        cmd.args(["-H", "Accept: text/event-stream"]);
    }
    // --connect-timeout only, no --max-time: a generation can run long and
    // the client's own timeout governs.
    cmd.args(["--connect-timeout", "10", "--data-binary", "@-"]);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            // Nothing to kill: curl never started.
            log(&format!(
                "overflow {target} -> {model}: curl did not start ({e}); local path"
            ));
            return Ok(None);
        }
    };

    // Feed the body to curl's stdin, then close it (@- reads to EOF).
    {
        let mut stdin = child.stdin.take().expect("piped stdin");
        if stdin.write_all(&body).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            log(&format!(
                "overflow {target} -> {model}: the body write failed; local path"
            ));
            return Ok(None);
        }
    }

    // -D - puts the response head on stdout ahead of the body: read the head
    // first, the rest is the body. The caps mirror the request parser's.
    let mut reader = BufReader::new(child.stdout.take().expect("piped stdout"));
    let mut head: Vec<String> = Vec::new();
    let mut head_len = 0usize;
    loop {
        let mut line = String::new();
        let n = match (&mut reader).take(MAX_LINE as u64 + 1).read_line(&mut line) {
            Ok(n) => n,
            Err(e) => {
                return Ok(overflow_failed(
                    &mut child,
                    target,
                    &format!("the head read failed ({e})"),
                ));
            }
        };
        if n == 0 {
            return Ok(overflow_failed(
                &mut child,
                target,
                "the connection closed before the response head",
            ));
        }
        head_len += n;
        if line == "\r\n" || line == "\n" {
            break;
        }
        if line.len() > MAX_LINE || head_len > MAX_HEAD_TOTAL {
            return Ok(overflow_failed(
                &mut child,
                target,
                "the response head is too large",
            ));
        }
        head.push(line.trim_end().to_string());
    }
    let status_line = head.first().cloned().unwrap_or_default();
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(502);
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in &head[1..] {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    if !(200..300).contains(&status) {
        return Ok(overflow_failed(
            &mut child,
            target,
            &format!("the cloud answered HTTP {status}"),
        ));
    }
    // The overflow header makes the cloud answer traceable.
    headers.push(("x-autorouter-overflow".to_string(), model.to_string()));

    let outcome = format!("overflow {target} -> {model} {status}");
    if streaming {
        // Proxy the SSE body through as it arrives (curl already decoded the
        // chunk framing): rewrite the model field line by line, like the
        // local path's sse_rewrite, but off the curl pipe.
        write_head(stream, &status_line, &headers, None, true, None).map_err(io_fail)?;
        let mut usage = None;
        let mut line_buf = String::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                // The head is with the client: propagate, never fall back.
                Err(e) => return Err(io_fail(e)),
            };
            line_buf.push_str(&String::from_utf8_lossy(&buf[..n]));
            let mut out = String::new();
            while let Some(pos) = line_buf.find('\n') {
                let line: String = line_buf.drain(..=pos).collect();
                out.push_str(&rewrite_sse_line(&line, out_model, &mut usage));
            }
            if !out.is_empty() {
                write_chunk(stream, out.as_bytes()).map_err(io_fail)?;
                if let Some(t) = tee.as_mut() {
                    t.append_str(&out);
                }
            }
        }
        // A final line without its newline still gets rewritten.
        if !line_buf.is_empty() {
            let out = rewrite_sse_line(&line_buf, out_model, &mut usage);
            write_chunk(stream, out.as_bytes()).map_err(io_fail)?;
            if let Some(t) = tee.as_mut() {
                t.append_str(&out);
            }
        }
        write_chunk_end(stream).map_err(io_fail)?;
        stream.flush().map_err(io_fail)?;
        let _ = child.wait();
        log(&format!("overflow {target} -> {model} {status}"));
        return Ok(Some((status, usage, outcome)));
    }

    // Not streaming: buffer the JSON body, rewrite the model field, answer.
    let mut out_body = Vec::new();
    (&mut reader)
        .take(MAX_BODY as u64 + 1)
        .read_to_end(&mut out_body)
        .map_err(io_fail)?;
    if out_body.len() > MAX_BODY {
        return Ok(overflow_failed(
            &mut child,
            target,
            "the cloud body is over the cap",
        ));
    }
    let mut obj: Value = match serde_json::from_slice(&out_body) {
        Ok(v) => v,
        // Nothing has reached the client yet: fall back like any other failure.
        Err(e) => {
            return Ok(overflow_failed(
                &mut child,
                target,
                &format!("the cloud body is not JSON ({e})"),
            ));
        }
    };
    let usage = usage_of(&obj);
    obj["model"] = json!(out_model);
    let out = serde_json::to_vec(&obj).map_err(|e| io_fail(io::Error::other(e)))?;
    let len = out.len().to_string();
    write_head(stream, &status_line, &headers, Some(&len), false, None).map_err(io_fail)?;
    stream.write_all(&out).map_err(io_fail)?;
    stream.flush().map_err(io_fail)?;
    if let Some(t) = tee.as_mut() {
        t.append(&out);
    }
    let _ = child.wait();
    log(&format!("overflow {target} -> {model} {status}"));
    Ok(Some((status, usage, outcome)))
}

// ---- the model load handler -------------------------------------------------------------

/// POST /models/load: a concrete id passes through to the router only when the
/// model is already held (loaded, sleeping, or loading -- the load is a
/// no-op then) or is starred in los; any other load is refused, so a client
/// cannot pull weights in on its own (the "a server loads qwen3.8" case).
/// A tier never loads (it names the members to load by hand); `auto` reports
/// the resident target or loads the effective default and says so (the
/// harness self-heal calls this).
fn model_load(stream: &mut TcpStream, proxy: &Proxy, req: &Request) -> Result<String, Failed> {
    let parsed: Value = serde_json::from_slice(&req.body).unwrap_or_else(|_| json!({}));
    let id = parsed
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("auto")
        .to_string();
    if id != "auto" && !config::tiers().iter().any(|(a, _)| *a == id) {
        // The load gate: an id the router knows but does not hold may load
        // only when it is a los favorite. An id no box lists passes through,
        // and the router answers its 404 as before.
        let pool = proxy.merged_pool(&proxy.models(false));
        if let Some(serve) = pool.iter().find(|s| s.id == id)
            && !router::is_routable(&serve.state)
            && serve.state != "loading"
            && !overrides::read().favorites.iter().any(|f| f == &id)
        {
            let msg = format!(
                "load refused: '{id}' is not loaded and not a los favorite; \
                 load it by hand (los load {id}) or star it in los"
            );
            write_json(stream, 403, &error_body(&msg, Some("load_refused"))).map_err(io_fail)?;
            return Err(Failed {
                status: 403,
                note: format!("load refused {id}"),
            });
        }
        let mut up = forward(proxy, req, "/models/load", &req.body)?;
        let status = up.status;
        raw_response(stream, &mut up, None, None).map_err(io_fail)?;
        return Ok(format!("model={id} {status}"));
    }
    if config::tiers().iter().any(|(a, _)| *a == id) {
        let t = proxy.decide_tier(&id, &proxy.models(false), None);
        match t.target {
            None => {
                let f = tier_empty_error(&t);
                write_json(
                    stream,
                    f.status,
                    &error_body(f.note.trim_start_matches("tier_empty "), Some("tier_empty")),
                )
                .map_err(io_fail)?;
                return Err(f);
            }
            Some(target) => {
                let status = t.card.map(|c| c.state).unwrap_or_else(|| "loaded".into());
                write_json(
                    stream,
                    200,
                    &json!({"model": target, "status": status, "action": "already-resident", "reason": t.reason}),
                )
                .map_err(io_fail)?;
                return Ok(format!("load {id} already-resident"));
            }
        }
    }
    let decision = proxy.decide(&proxy.models(false));
    if !decision.candidates.is_empty() {
        let target = decision.target.clone().unwrap_or_default();
        let status = decision
            .card
            .map(|c| c.state)
            .unwrap_or_else(|| "loaded".into());
        write_json(
            stream,
            200,
            &json!({"model": target, "status": status, "action": "already-resident", "reason": decision.reason}),
        )
        .map_err(io_fail)?;
        return Ok(format!("load auto already-resident {target}"));
    }
    let def = overrides::read()
        .default
        .unwrap_or_else(config::auto_default);
    let body = json!({"model": def}).to_string();
    // A non-2xx is NOT an error: an already-loading or already-resident model
    // still ends up loaded; the client polls.
    let _ = http::request(
        "POST",
        &format!("{}/models/load", proxy.upstream),
        Some(&body),
        Duration::from_secs(10),
    );
    write_json(
        stream,
        202,
        &json!({"model": def, "status": "loading", "action": "load-requested"}),
    )
    .map_err(io_fail)?;
    Ok(format!("load auto loading {def} 202"))
}

// ---- the slot arbiter ----------------------------------------------------------------------

/// A refused lease op: the status, the message, the machine code (no_free_slot,
/// not_serving, wait_timeout, no_lease) and the live view the client explains
/// itself with.
struct LeaseError {
    status: u16,
    message: String,
    code: String,
    view: Option<Value>,
}

impl Proxy {
    /// The whole picture: capacity, holders, and what is still free. The
    /// caller holds the lease lock (the check-then-insert of a claim must not
    /// race, and the node arbiter was single-threaded for the same reason).
    fn slots_view(&self, leases: &mut HashMap<String, Lease>) -> Value {
        let models = self.models(false);
        let decision = self.decide(&models);
        let card = decision.card.as_ref();
        let arg = |flag: &str| card.and_then(|c| router::arg_value(&c.args, flag));
        let port = arg("--port")
            .or_else(|| arg("-p"))
            .and_then(|v| v.parse::<u32>().ok());
        let total = arg("--parallel")
            .or_else(|| arg("-np"))
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|n| *n > 0)
            .unwrap_or(1);
        // Only a loaded card is worth probing: reading a sleeping model's
        // slots would wake it and take GPU memory for nothing.
        let busy = match card {
            Some(c) if c.state == "loaded" => {
                router::probe_slots(&self.upstream, &c.id, Duration::from_secs(2)).map(|s| s.busy)
            }
            _ => None,
        };
        let held = live_leases(leases, card.map(|c| c.id.as_str()));
        let leased = held.len();
        // `busy` overlaps the leases -- a leased agent's in-flight request IS
        // one of those busy slots. The default counts leases only;
        // "lease+busy" takes the larger of the two (conservative, never
        // double-counts).
        let used = if config::slots_account_lease_busy() {
            leased.max(busy.unwrap_or(0))
        } else {
            leased
        };
        let headroom = config::slot_headroom();
        let serving = card.is_some();
        let now = now_ms();
        json!({
            "model": card.map(|c| c.id.clone()),
            "serving": serving,
            "port": port,
            "total_slots": total,
            "busy": busy,
            "leased": leased,
            "headroom": headroom,
            "account": if config::slots_account_lease_busy() { "lease+busy" } else { "lease" },
            "state": card.map(|c| c.state.clone()),
            "free": if serving { total.saturating_sub(used + headroom) } else { 0 },
            "waiters": self.leases.waiters.load(Ordering::Relaxed),
            "holders": held.iter().map(|l| json!({
                "token": l.token.chars().take(TOKEN_DISPLAY_LEN).collect::<String>(),
                "client": l.client,
                "pane": l.pane,
                "kind": l.kind,
                "held_s": now.saturating_sub(l.at) / 1000,
                "ttl_left_s": ttl_left(l.expires),
            })).collect::<Vec<_>>(),
        })
    }

    fn slots_view_now(&self) -> Value {
        let mut leases = self.leases.inner.lock().unwrap();
        self.slots_view(&mut leases)
    }

    /// Take (or renew) one lease. The whole check-then-insert runs under the
    /// lease lock.
    fn claim(&self, body: &Value) -> Result<Value, LeaseError> {
        let client = trim_field(body.get("client"), 64).unwrap_or_else(|| "unknown".into());
        let kind = trim_field(body.get("kind"), 32).unwrap_or_else(|| "agent".into());
        let pane = trim_field(body.get("pane"), 32);
        let ttl = config::lease_ttl_ms(body.get("ttl").and_then(|v| v.as_f64()));
        let now = now_ms();
        let mut leases = self.leases.inner.lock().unwrap();

        // A held token renews: the same slot, a new expiry, new labels.
        if let Some(token) = body.get("token").and_then(|v| v.as_str())
            && let Some(l) = leases.get_mut(token)
        {
            l.expires = now + ttl;
            l.client = client;
            l.kind = kind;
            l.pane = pane;
            let lease = l.clone();
            let view = self.slots_view(&mut leases);
            return Ok(
                json!({"granted": true, "renewed": true, "lease": public_lease(&lease), "view": view}),
            );
        }

        let view = self.slots_view(&mut leases);
        if view.get("serving").and_then(|v| v.as_bool()) != Some(true) {
            let model = view
                .get("model")
                .and_then(|v| v.as_str())
                .unwrap_or("the default");
            return Err(LeaseError {
                status: 503,
                message: format!(
                    "no resident chat model to lease from; the next request loads {model}"
                ),
                code: "not_serving".into(),
                view: Some(view),
            });
        }
        let free = view.get("free").and_then(|v| v.as_u64()).unwrap_or(0);
        if free < 1 {
            let model = view.get("model").and_then(|v| v.as_str()).unwrap_or("?");
            let total = view
                .get("total_slots")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let leased = view.get("leased").and_then(|v| v.as_u64()).unwrap_or(0);
            let headroom = view.get("headroom").and_then(|v| v.as_u64()).unwrap_or(0);
            return Err(LeaseError {
                status: 409,
                message: format!(
                    "no free slot: {model} has {total} slots, {leased} leased, {headroom} held back as headroom"
                ),
                code: "no_free_slot".into(),
                view: Some(view),
            });
        }
        if leases.len() >= MAX_LEASES {
            return Err(LeaseError {
                status: 503,
                message: format!("too many leases outstanding ({})", leases.len()),
                code: "error".into(),
                view: None,
            });
        }
        let model = view
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let lease = Lease {
            token: uuid_v4(),
            client,
            pane,
            kind,
            model,
            at: now,
            expires: now + ttl,
        };
        log(&format!(
            "lease: claim {}{} {} {} free={}",
            lease.client,
            lease
                .pane
                .as_ref()
                .map(|p| format!("@{p}"))
                .unwrap_or_default(),
            lease.kind,
            lease.model,
            free - 1
        ));
        leases.insert(lease.token.clone(), lease.clone());
        let view = self.slots_view(&mut leases);
        Ok(json!({"granted": true, "renewed": false, "lease": public_lease(&lease), "view": view}))
    }

    /// Renew a batch in one request. An EXPIRED token is not revived: its slot
    /// may have been handed to someone else; it comes back in `gone`.
    fn renew(&self, body: &Value) -> Value {
        let ttl = config::lease_ttl_ms(body.get("ttl").and_then(|v| v.as_f64()));
        let now = now_ms();
        let mut leases = self.leases.inner.lock().unwrap();
        let mut renewed = Vec::new();
        let mut gone = Vec::new();
        for token in tokens_of(body) {
            match leases.get_mut(&token) {
                None => gone.push(token.chars().take(TOKEN_DISPLAY_LEN).collect::<String>()),
                Some(l) if l.expires <= now => {
                    leases.remove(&token);
                    gone.push(token.chars().take(TOKEN_DISPLAY_LEN).collect::<String>());
                }
                Some(l) => {
                    l.expires = now + ttl;
                    renewed.push(public_lease(l));
                }
            }
        }
        let view = self.slots_view(&mut leases);
        json!({"renewed": renewed.len(), "gone": gone, "view": view})
    }

    /// Release one token or a batch. `released` is 0 when NO token was known
    /// (the caller answers 404); `gone` lists what was unknown or already
    /// expired either way.
    fn release(&self, body: &Value) -> (u64, Vec<String>, Option<Value>) {
        let mut leases = self.leases.inner.lock().unwrap();
        let mut gone = Vec::new();
        let mut released = 0u64;
        let mut first = false;
        let tokens: Vec<String> = tokens_of(body);
        for token in &tokens {
            match leases.remove(token) {
                None => gone.push(token.chars().take(TOKEN_DISPLAY_LEN).collect::<String>()),
                Some(l) => {
                    first = true;
                    released += 1;
                    log(&format!(
                        "lease: release {}{} {} {}",
                        l.client,
                        l.pane.as_ref().map(|p| format!("@{p}")).unwrap_or_default(),
                        l.kind,
                        l.model
                    ));
                }
            }
        }
        if !first {
            return (0, gone, None);
        }
        let view = self.slots_view(&mut leases);
        (released, gone, Some(view))
    }
}

fn trim_field(v: Option<&Value>, max: usize) -> Option<String> {
    let s = v?.as_str()?.trim();
    if s.is_empty() {
        return None;
    }
    Some(s.chars().take(max).collect())
}

/// The `token` field: an array of tokens or a single string.
fn tokens_of(body: &Value) -> Vec<String> {
    match body.get("token") {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect(),
        Some(v) => v.as_str().map(|s| vec![s.to_string()]).unwrap_or_default(),
        None => Vec::new(),
    }
}

/// POST /v1/slots/{claim,renew,release,wait}. The wait queue holds the
/// connection open and hands out the lease that frees up; a client that goes
/// away takes its place in the queue out.
fn lease_op(
    stream: &mut TcpStream,
    proxy: &Proxy,
    req: &Request,
    path: &str,
) -> Result<String, Failed> {
    let body: Value = serde_json::from_slice(&req.body).unwrap_or_else(|_| json!({}));
    match path {
        p if p.ends_with("/claim") => {
            let out = match proxy.claim(&body) {
                Ok(v) => v,
                Err(e) => {
                    let mut reply = error_body(&e.message, Some(&e.code));
                    if let Some(view) = &e.view {
                        reply["slots"] = view.clone();
                    }
                    write_json(stream, e.status, &reply).map_err(io_fail)?;
                    return Err(Failed {
                        status: e.status,
                        note: format!("claim {}", e.code),
                    });
                }
            };
            write_json(stream, 200, &out).map_err(io_fail)?;
            Ok("lease claim".into())
        }
        p if p.ends_with("/renew") => {
            let out = proxy.renew(&body);
            write_json(stream, 200, &out).map_err(io_fail)?;
            Ok(format!(
                "lease renew gone={}",
                out.get("gone")
                    .and_then(|g| g.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0)
            ))
        }
        p if p.ends_with("/release") => {
            let (released, gone, view) = proxy.release(&body);
            match view {
                None => {
                    write_json(
                        stream,
                        404,
                        &json!({"error": {"message": "unknown or already expired lease token", "type": "auto_router_error", "code": "no_lease"}, "gone": gone}),
                    )
                    .map_err(io_fail)?;
                    Err(Failed {
                        status: 404,
                        note: "release unknown token".into(),
                    })
                }
                Some(view) => {
                    write_json(
                        stream,
                        200,
                        &json!({"released": released, "gone": gone, "view": view}),
                    )
                    .map_err(io_fail)?;
                    Ok("lease release".into())
                }
            }
        }
        _ => {
            // wait: hold the connection, poll the arbiter, answer the first grant.
            let asked = body.get("deadline_ms").and_then(|v| v.as_f64());
            let deadline = asked
                .filter(|v| v.is_finite())
                .map(|v| (v as u64).clamp(WAIT_MIN_MS, WAIT_MAX_MS))
                .unwrap_or(WAIT_DEFAULT_MS);
            let started = Instant::now();
            proxy.leases.waiters.fetch_add(1, Ordering::Relaxed);
            let outcome = loop {
                if client_gone(stream) {
                    break None;
                }
                match proxy.claim(&body) {
                    Ok(v) => break Some(Ok(v)),
                    Err(e) if e.code == "no_free_slot" => {}
                    Err(e) => break Some(Err(e)),
                }
                if started.elapsed().as_millis() as u64 >= deadline {
                    let view = proxy.slots_view_now();
                    let model = view.get("model").and_then(|v| v.as_str()).unwrap_or("null");
                    let total = view
                        .get("total_slots")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let leased = view.get("leased").and_then(|v| v.as_u64()).unwrap_or(0);
                    let headroom = view.get("headroom").and_then(|v| v.as_u64()).unwrap_or(0);
                    let secs = started.elapsed().as_secs();
                    break Some(Err(LeaseError {
                        status: 408,
                        message: format!(
                            "no free slot after {secs}s: {model} has {total} slots, {leased} leased, {headroom} headroom"
                        ),
                        code: "wait_timeout".into(),
                        view: Some(view),
                    }));
                }
                std::thread::sleep(WAIT_POLL);
            };
            proxy.leases.waiters.fetch_sub(1, Ordering::Relaxed);
            match outcome {
                None => Ok("wait left".into()),
                Some(Ok(out)) => {
                    write_json(stream, 200, &out).map_err(io_fail)?;
                    Ok("lease wait granted".into())
                }
                Some(Err(e)) => {
                    let mut reply = error_body(&e.message, Some(&e.code));
                    if let Some(view) = &e.view {
                        reply["slots"] = view.clone();
                    }
                    write_json(stream, e.status, &reply).map_err(io_fail)?;
                    Err(Failed {
                        status: e.status,
                        note: format!("wait {}", e.code),
                    })
                }
            }
        }
    }
}

/// Is the client still on the line? A wait polls this between claims: a read
/// that times out means "nothing sent, still waiting"; a closed connection (or
/// a read error) means the client left.
fn client_gone(stream: &TcpStream) -> bool {
    stream
        .set_read_timeout(Some(Duration::from_millis(100)))
        .ok();
    let mut probe = [0u8; 1];
    match stream.try_clone() {
        Ok(mut s) => match s.read(&mut probe) {
            Ok(0) => true,
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    || e.kind() == io::ErrorKind::TimedOut
                    || e.raw_os_error() == Some(libc::EAGAIN)
                    || e.raw_os_error() == Some(libc::EWOULDBLOCK) =>
            {
                false
            }
            Err(_) => true,
            Ok(_) => false, // data where none should be: stay with the connection
        },
        Err(_) => true,
    }
}

// ---- forwarding to the router -------------------------------------------------------------

/// One upstream response: the status line and headers verbatim, and the body
/// behind a framing the readers below understand (chunked, content-length, or
/// to end-of-stream).
struct Upstream {
    status: u16,
    status_line: String,
    headers: Vec<(String, String)>,
    chunked: bool,
    content_length: Option<usize>,
    reader: BufReader<TcpStream>,
}

impl Upstream {
    fn header(&self, name: &str) -> Option<&str> {
        http::header(&self.headers, name)
    }

    fn is_event_stream(&self) -> bool {
        self.header("content-type")
            .map(|v| v.to_lowercase().contains("text/event-stream"))
            .unwrap_or(false)
    }

    /// The whole body, whatever the framing (only for responses small enough
    /// to hold: JSON answers, error bodies). The request body's ceiling
    /// (MAX_BODY) bounds it too: this is an allocation site, and a
    /// content-length past the ceiling would die on the spot -- an
    /// allocation failure aborts the process, and with it the daemon, the
    /// control API and the replay.
    fn read_whole(&mut self) -> io::Result<Vec<u8>> {
        if self.chunked {
            let mut dec = ChunkDecoder {
                reader: &mut self.reader,
            };
            let mut out = Vec::new();
            while let Some(chunk) = dec.next_chunk()? {
                out.extend_from_slice(&chunk);
                if out.len() > MAX_BODY {
                    return Err(bad_request("response body too large"));
                }
            }
            return Ok(out);
        }
        if let Some(len) = self.content_length {
            if len > MAX_BODY {
                return Err(bad_request("response body too large"));
            }
            let mut data = vec![0u8; len];
            self.reader.read_exact(&mut data)?;
            return Ok(data);
        }
        // No length and no chunking: read to the close, bounded -- a
        // close-delimited body past the ceiling is a broken answer, not a
        // buffer to grow.
        let mut out = Vec::new();
        let mut bounded = (&mut self.reader).take(MAX_BODY as u64 + 1);
        bounded.read_to_end(&mut out)?;
        if out.len() > MAX_BODY {
            return Err(bad_request("response body too large"));
        }
        Ok(out)
    }
}

/// Send the request to the router and read the response head. The client's
/// content-type / accept / authorization ride along (the node forward() did
/// the same), plus the session headers forward_to() passes through; everything
/// else is the proxy's own. Connection: close on both
/// sides: one request, one response, one connection -- loopback, and a
/// generation streams for as long as it streams.
fn forward(proxy: &Proxy, req: &Request, target: &str, body: &[u8]) -> Result<Upstream, Failed> {
    forward_to(&proxy.upstream, req, target, body)
}

/// The same hop to an explicit base URL: the local router for today's path, or
/// a remote los for a federated model (remote-los-federation). One thread, one
/// connection, Connection: close -- the shape forward() always had. The
/// session headers ride along (session-affinity), so the serving box's own
/// router can keep the session on its slots too.
fn forward_to(
    base_url: &str,
    req: &Request,
    target: &str,
    body: &[u8],
) -> Result<Upstream, Failed> {
    let upstream = base_url.trim_end_matches('/').to_string();
    let rest = upstream.strip_prefix("http://").unwrap_or(&upstream);
    let (host, port) = match rest.split_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().unwrap_or(80)),
        None => (rest.to_string(), 80),
    };
    let addr = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(io_fail)?
        .next()
        .ok_or_else(|| {
            io_fail(io::Error::new(
                io::ErrorKind::AddrNotAvailable,
                "cannot resolve the router",
            ))
        })?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).map_err(io_fail)?;
    stream
        .set_read_timeout(Some(UPSTREAM_TIMEOUT))
        .map_err(io_fail)?;
    stream
        .set_write_timeout(Some(UPSTREAM_TIMEOUT))
        .map_err(io_fail)?;
    stream.set_nodelay(true).ok();

    let mut head = format!(
        "{} {target} HTTP/1.1\r\nHost: {host}:{port}\r\n",
        req.method
    );
    for name in [
        "content-type",
        "accept",
        "authorization",
        "x-session-affinity",
        "x-session-id",
    ] {
        if let Some(v) = req.header(name) {
            head.push_str(&format!("{name}: {v}\r\n"));
        }
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    ));
    stream.write_all(head.as_bytes()).map_err(io_fail)?;
    stream.write_all(body).map_err(io_fail)?;
    stream.flush().map_err(io_fail)?;

    let mut reader = BufReader::new(stream);
    // The response side gets the same bounds as the request side: the cap
    // binds DURING the read (take stops at the cap), so a router -- or
    // anything answering in its place -- that never sends a newline cannot
    // grow the daemon's read buffer without bound.
    let mut status_line = String::new();
    if (&mut reader)
        .take(MAX_LINE as u64 + 1)
        .read_line(&mut status_line)
        .map_err(io_fail)?
        == 0
    {
        return Err(Failed {
            status: 502,
            note: "the router closed before answering".into(),
        });
    }
    if status_line.len() > MAX_LINE {
        return Err(Failed {
            status: 502,
            note: "the router's status line is too large".into(),
        });
    }
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(502);
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut head_len = 0usize;
    loop {
        let mut line = String::new();
        let n = (&mut reader)
            .take(MAX_LINE as u64 + 1)
            .read_line(&mut line)
            .map_err(io_fail)?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        head_len += n;
        if line.len() > MAX_LINE || head_len > MAX_HEAD_TOTAL {
            return Err(Failed {
                status: 502,
                note: "the router's response head is too large".into(),
            });
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let chunked = http::is_chunked(&headers);
    let content_length = http::content_length(&headers);
    Ok(Upstream {
        status,
        status_line,
        headers,
        chunked,
        content_length,
        reader,
    })
}

/// Copy an upstream response to the client as it came: the status line and
/// headers verbatim (connection forced to close, the target header added when
/// known), the body in its own framing -- chunk by chunk for a stream.
fn raw_response(
    stream: &mut TcpStream,
    up: &mut Upstream,
    target: Option<&str>,
    mut tee: Option<&mut capture::Tee>,
) -> io::Result<()> {
    let content_length = if up.chunked {
        None
    } else {
        up.content_length.map(|n| n.to_string())
    };
    write_head(
        stream,
        &up.status_line,
        &up.headers,
        content_length.as_deref(),
        up.chunked,
        target,
    )?;
    if up.chunked {
        let mut dec = ChunkDecoder {
            reader: &mut up.reader,
        };
        while let Some(chunk) = dec.next_chunk()? {
            write_chunk(stream, &chunk)?;
            if let Some(t) = tee.as_mut() {
                t.append(&chunk);
            }
        }
        write_chunk_end(stream)?;
    } else {
        // With or without a content-length: stream in bounded slices. The
        // old shape allocated the whole body up front -- a content-length
        // past what the box can hold would die on the spot, and an
        // allocation failure aborts the process (the daemon, the control
        // API and the replay with it). Streaming costs nothing here:
        // loopback, one connection.
        let mut left = up.content_length.unwrap_or(usize::MAX);
        let mut buf = [0u8; 64 * 1024];
        while left > 0 {
            let want = buf.len().min(left);
            let n = up.reader.read(&mut buf[..want])?;
            if n == 0 {
                break;
            }
            stream.write_all(&buf[..n])?;
            if let Some(t) = tee.as_mut() {
                t.append(&buf[..n]);
            }
            left -= n;
        }
        if up.content_length.is_some() && left > 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the router closed mid-body",
            ));
        }
    }
    stream.flush()
}

// ---- the response writers ------------------------------------------------------------------

/// The status line + headers, minus the hop-by-hop ones the proxy replaces:
/// connection is forced to close, transfer-encoding and content-length are the
/// proxy's to set (the body's framing is the proxy's choice once it streams),
/// and x-autorouter-target rides along when the target is known.
fn write_head(
    stream: &mut TcpStream,
    status_line: &str,
    headers: &[(String, String)],
    content_length: Option<&str>,
    chunked: bool,
    target: Option<&str>,
) -> io::Result<()> {
    let mut out = format!("{}\r\n", status_line.trim_end_matches(['\r', '\n']));
    for (k, v) in headers {
        let lower = k.to_lowercase();
        if lower == "connection"
            || lower == "transfer-encoding"
            || lower == "content-length"
            // The hub's own x-autorouter-target is the one the client reads;
            // a federated peer's would arrive duplicated in the upstream
            // headers, so it is dropped here and replaced by `target`.
            || lower == "x-autorouter-target"
        {
            continue;
        }
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    if chunked {
        out.push_str("transfer-encoding: chunked\r\n");
    }
    if let Some(len) = content_length {
        out.push_str(&format!("content-length: {len}\r\n"));
    }
    if let Some(target) = target {
        out.push_str(&format!("x-autorouter-target: {target}\r\n"));
    }
    out.push_str("connection: close\r\n\r\n");
    stream.write_all(out.as_bytes())?;
    stream.flush()
}

fn write_json(stream: &mut TcpStream, status: u16, value: &Value) -> io::Result<()> {
    let body = serde_json::to_vec(value)
        .unwrap_or_else(|_| br#"{"error":{"message":"serialization"}}"#.to_vec());
    let head = format!(
        "HTTP/1.1 {status} {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        reason(status),
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(&body)?;
    stream.flush()
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        404 => "Not Found",
        408 => "Request Timeout",
        409 => "Conflict",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "OK",
    }
}

// ---- the chunked codec ----------------------------------------------------------------------

/// Reads "<hex-len>\r\n<data>\r\n" frames off a stream. llama-server does not
/// use chunk extensions; a zero size (or a truncated tail) ends the body.
struct ChunkDecoder<'a, R: BufRead> {
    reader: &'a mut R,
}

impl<R: BufRead> ChunkDecoder<'_, R> {
    fn next_chunk(&mut self) -> io::Result<Option<Vec<u8>>> {
        let mut size_line = String::new();
        // The size line is a line the request parser reads too: the cap binds
        // DURING the read, the same rule the request side keeps -- an
        // upstream that never sends a newline cannot grow the buffer without
        // bound.
        let n = (&mut *self.reader)
            .take(MAX_LINE as u64 + 1)
            .read_line(&mut size_line)?;
        if n == 0 {
            return Ok(None);
        }
        if size_line.len() > MAX_LINE {
            return Err(bad_request("chunk size line too large"));
        }
        let size =
            usize::from_str_radix(size_line.trim().split(';').next().unwrap_or("").trim(), 16)
                .map_err(|_| bad_request("bad chunk size"))?;
        if size == 0 {
            return Ok(None);
        }
        // Same ceiling as the request body: a chunk size past it is a broken
        // router answer, not a body to allocate (the allocation would die on
        // the spot and take the connection with it).
        if size > MAX_BODY {
            return Err(bad_request("chunk size too large"));
        }
        let mut data = vec![0u8; size];
        self.reader.read_exact(&mut data)?;
        let mut crlf = [0u8; 2];
        let _ = self.reader.read_exact(&mut crlf);
        Ok(Some(data))
    }
}

fn write_chunk(stream: &mut TcpStream, data: &[u8]) -> io::Result<()> {
    if data.is_empty() {
        return Ok(());
    }
    stream.write_all(format!("{:X}\r\n", data.len()).as_bytes())?;
    stream.write_all(data)?;
    stream.write_all(b"\r\n")
}

fn write_chunk_end(stream: &mut TcpStream) -> io::Result<()> {
    stream.write_all(b"0\r\n\r\n")
}

/// An SSE stream with the `model` field rewritten back to the alias, line by
/// line (the node autorouter's rewriteSseLine): every "data:" line whose
/// payload is a JSON object gets obj.model = alias; "[DONE]" and every other
/// line pass through untouched. The usage object, when the stream carries one,
/// is the last one seen -- the request log's token figure.
fn sse_rewrite(
    stream: &mut TcpStream,
    up: &mut Upstream,
    alias: &str,
    target: Option<&str>,
    mut tee: Option<&mut capture::Tee>,
) -> io::Result<Option<Usage>> {
    write_head(stream, &up.status_line, &up.headers, None, true, target)?;
    let mut dec = ChunkDecoder {
        reader: &mut up.reader,
    };
    let mut line_buf = String::new();
    let mut usage = None;
    while let Some(chunk) = dec.next_chunk()? {
        line_buf.push_str(&String::from_utf8_lossy(&chunk));
        // Process every complete line; the tail (no newline yet) waits.
        let mut out = String::new();
        while let Some(pos) = line_buf.find('\n') {
            let line: String = line_buf.drain(..=pos).collect();
            out.push_str(&rewrite_sse_line(&line, alias, &mut usage));
        }
        if !out.is_empty() {
            write_chunk(stream, out.as_bytes())?;
            if let Some(t) = tee.as_mut() {
                t.append_str(&out);
            }
        }
    }
    // A final line without its newline still gets rewritten (the node
    // Transform's flush did the same).
    if !line_buf.is_empty() {
        let out = rewrite_sse_line(&line_buf, alias, &mut usage);
        write_chunk(stream, out.as_bytes())?;
        if let Some(t) = tee.as_mut() {
            t.append_str(&out);
        }
    }
    write_chunk_end(stream)?;
    stream.flush()?;
    Ok(usage)
}

fn rewrite_sse_line(line: &str, alias: &str, usage: &mut Option<Usage>) -> String {
    let Some(payload) = line.strip_prefix("data:") else {
        return line.to_string();
    };
    let payload = payload.trim_start();
    if payload == "[DONE]" {
        return line.to_string();
    }
    let Ok(mut obj) = serde_json::from_str::<Value>(payload) else {
        return line.to_string();
    };
    if let Some(u) = usage_of(&obj) {
        *usage = Some(u);
    }
    obj["model"] = json!(alias);
    format!(
        "data: {}\n",
        serde_json::to_string(&obj).unwrap_or_else(|_| payload.to_string())
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req_with(headers: &[(&str, &str)]) -> Request {
        Request {
            method: "POST".into(),
            path: "/v1/chat/completions".into(),
            target: "/v1/chat/completions".into(),
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            client_ip: String::new(),
            body: Vec::new(),
        }
    }

    #[test]
    fn session_key_prefers_affinity_header() {
        let r = req_with(&[("x-session-id", "sid"), ("x-session-affinity", "hash")]);
        assert_eq!(session_key(&r).as_deref(), Some("hash"));
    }

    #[test]
    fn session_key_falls_back_to_session_id() {
        let r = req_with(&[("x-session-id", "sid")]);
        assert_eq!(session_key(&r).as_deref(), Some("sid"));
    }

    #[test]
    fn session_key_absent_without_session_headers() {
        let r = req_with(&[("content-type", "application/json")]);
        assert_eq!(session_key(&r), None);
    }

    #[test]
    fn affinity_map_get_put() {
        let mut m = AffinityMap::new(4);
        assert_eq!(m.get("s1"), None);
        m.put("s1", "http://a:7080");
        assert_eq!(m.get("s1"), Some("http://a:7080"));
        // A put replaces the box a session moved to.
        m.put("s1", "http://b:7080");
        assert_eq!(m.get("s1"), Some("http://b:7080"));
        assert_eq!(m.entries.len(), 1);
    }

    #[test]
    fn affinity_map_evicts_least_recently_used() {
        let mut m = AffinityMap::new(2);
        m.put("s1", "http://a:7080");
        m.put("s2", "http://b:7080");
        // Touching s1 makes s2 the oldest.
        assert_eq!(m.get("s1"), Some("http://a:7080"));
        m.put("s3", "http://c:7080");
        assert_eq!(m.get("s2"), None);
        assert_eq!(m.get("s1"), Some("http://a:7080"));
        assert_eq!(m.get("s3"), Some("http://c:7080"));
    }

    #[test]
    fn affinity_map_stays_within_cap() {
        let mut m = AffinityMap::new(3);
        for i in 0..10 {
            m.put(&format!("s{i}"), "http://a:7080");
        }
        assert_eq!(m.entries.len(), 3);
        assert!(m.get("s9").is_some());
        assert_eq!(m.get("s0"), None);
    }
}
