// The capture hook: one record per captured chat request, from the proxy to
// the monitoring addon. The proxy publishes; the addon subscribes and owns
// the consumer thread. The core knows the record shape and the queue; it does
// not know the addon (the addon lives behind a cargo feature and plugs in
// through `subscribe`/`unsubscribe`). With no subscriber, `publish` is one
// relaxed atomic load and `should_capture` says no — the request path pays
// nothing for a monitoring box.
//
// The contract, in one paragraph: `chat()` in the proxy builds a `Tee` before
// it forwards, the three response paths append the reply into it (bounded,
// stop at the cap), and after the reply is written the record is published on
// a bounded queue. On overflow the NEW record is dropped and counted — the
// consumer falls behind, and the addon's store enforces its own caps on what
// it keeps. Records carry the resolved model (after `auto` rewriting), the
// usage object when the reply had one, the raw request body, and the
// aggregated response (JSON whole, or the SSE text).
//
// The queue is std-only: a mutex-guarded VecDeque plus a condvar. One
// consumer (the addon's thread) calls `next()`, which blocks while the queue
// is empty and returns `None` once the addon unsubscribes — that is the
// consumer's stop signal.
//
// See specs/monitoring.md for the full design.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

/// Queue capacity: how many records may pile up while the consumer thread is
/// behind. Overflow drops the new record (see `DROPPED`).
pub const QUEUE_CAP: usize = 256;

/// Per-body ceiling, request and response alike: 1 MiB. A reply past the cap
/// is truncated in the record (the tee stops appending); the client still
/// gets the whole body — the tee never touches the stream.
pub const MAX_BODY_BYTES: usize = 1 << 20;

/// One captured chat request. `usage` is (completion, prompt) tokens, the
/// router's own numbers when the reply carried a usage object. `alias` is the
/// model the client asked for ("auto", a tier, or a concrete id); `model` is
/// the resolved concrete model that answered.
/// The fields are written by the proxy (core) and read only by the feature-
/// gated monitoring addon; in a core build nothing reads them, so the struct
/// is allowed dead there.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct CaptureRecord {
    pub ts: u64,
    pub method: String,
    pub path: String,
    pub model: String,
    pub alias: Option<String>,
    /// The request headers, for the store's continuation detection (thread-id
    /// headers, user agent). Bounded upstream: the proxy refuses a head over
    /// its own cap, so this list is small.
    pub headers: Vec<(String, String)>,
    /// The client's IP as the connection's peer address, empty when unknown.
    /// The monitoring view prefixes chat names with it (local vs remote).
    pub client_ip: String,
    /// The backend the request was forwarded to: the upstream base URL, a
    /// remote peer's URL, or the cloud overflow base. Empty when not captured.
    pub redirect: String,
    pub status: u16,
    pub secs: f64,
    pub usage: Option<(u64, u64)>,
    pub request_body: Vec<u8>,
    pub response_body: Vec<u8>,
}

/// The per-request response accumulator. `chat()` owns one for the life of
/// the request; the response paths append into it. Bounded: past the cap it
/// stops appending and flags `capped`, so a huge SSE stream costs one bool.
#[derive(Debug, Default)]
pub struct Tee {
    buf: Vec<u8>,
    capped: bool,
}

impl Tee {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn append(&mut self, bytes: &[u8]) {
        if self.capped {
            return;
        }
        let room = MAX_BODY_BYTES.saturating_sub(self.buf.len());
        if bytes.len() >= room {
            self.buf.extend_from_slice(&bytes[..room]);
            self.capped = true;
        } else {
            self.buf.extend_from_slice(bytes);
        }
    }

    pub fn append_str(&mut self, s: &str) {
        self.append(s.as_bytes());
    }

    /// Take the buffer out, leaving an empty tee behind (the record wants the
    /// bytes; the tee stays valid for anything appended after).
    pub fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.buf)
    }

    // Used by the monitoring addon (feature build) and the tests; dead in a core
    // build where nothing subscribes.
    #[allow(dead_code)]
    pub fn capped(&self) -> bool {
        self.capped
    }
}

struct Queue {
    items: VecDeque<CaptureRecord>,
    /// False until `subscribe`, false again after `unsubscribe`. `next()`
    /// returns `None` while false — the consumer's stop signal.
    active: bool,
}

static SUBSCRIBED: AtomicBool = AtomicBool::new(false);
static QUEUE: Mutex<Queue> = Mutex::new(Queue {
    items: VecDeque::new(),
    active: false,
});
static NOT_EMPTY: Condvar = Condvar::new();
static DROPPED: AtomicU64 = AtomicU64::new(0);

fn lock_queue() -> MutexGuard<'static, Queue> {
    // A poisoned lock means a thread panicked while holding it; the queue
    // itself is still sound, so the poison is cleared and the queue used.
    match QUEUE.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    }
}

/// The chat-shaped request paths the proxy captures. `chat()` is the only
/// entry point for both; everything else (control endpoints, leases, the
/// raw catch-all) is not captured.
pub fn is_chat_path(path: &str) -> bool {
    matches!(path, "/v1/chat/completions" | "/v1/completions")
}

/// Whether this request gets a tee: a POST on a chat path, with a subscriber
/// listening. The proxy calls this before forwarding.
pub fn should_capture(method: &str, path: &str) -> bool {
    method == "POST" && is_chat_path(path) && subscriber()
}

/// True when someone is listening. The proxy checks this to decide whether
/// to build a tee at all.
pub fn subscriber() -> bool {
    SUBSCRIBED.load(Ordering::Relaxed)
}

/// Start capturing. The queue is cleared first: records a previous run left
/// behind are not the new session's history. The caller then drains with
/// `next()` on its own thread (the monitoring addon does).
// Used by the monitoring addon (feature build) and the tests; dead in a core
// build where nothing subscribes.
#[allow(dead_code)]
pub fn subscribe() {
    let mut g = lock_queue();
    g.items.clear();
    g.active = true;
    SUBSCRIBED.store(true, Ordering::Relaxed);
}

/// Stop capturing: clear the queue and wake the consumer, whose next `next()`
/// returns `None` and ends its loop. The proxy stops building tees at the
/// atomic flag.
// Used by the monitoring addon (feature build) and the tests; dead in a core
// build where nothing subscribes.
#[allow(dead_code)]
pub fn unsubscribe() {
    let mut g = lock_queue();
    g.items.clear();
    g.active = false;
    SUBSCRIBED.store(false, Ordering::Relaxed);
    NOT_EMPTY.notify_all();
}

/// Take the next record, blocking while the queue is empty. Returns `None`
/// once the addon has unsubscribed — the consumer's exit.
// Used by the monitoring addon (feature build) and the tests; dead in a core
// build where nothing subscribes.
#[allow(dead_code)]
pub fn next() -> Option<CaptureRecord> {
    let mut g = lock_queue();
    loop {
        if let Some(rec) = g.items.pop_front() {
            return Some(rec);
        }
        if !g.active {
            return None;
        }
        g = match NOT_EMPTY.wait(g) {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
    }
}

/// Publish one record. With no subscriber this returns at the atomic load;
/// with a full queue the record is dropped and counted.
pub fn publish(rec: CaptureRecord) {
    if !SUBSCRIBED.load(Ordering::Relaxed) {
        return;
    }
    let mut g = lock_queue();
    if !g.active {
        return;
    }
    if g.items.len() >= QUEUE_CAP {
        DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    g.items.push_back(rec);
    NOT_EMPTY.notify_one();
}

/// Records dropped on a full queue since the daemon started.
// Used by the monitoring addon (feature build) and the tests; dead in a core
// build where nothing subscribes.
#[allow(dead_code)]
pub fn dropped() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}

/// Unix seconds for a record.
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The request body for a record, bounded: past the cap it truncates.
pub fn capped_body(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len().min(MAX_BODY_BYTES));
    out.extend_from_slice(&body[..body.len().min(MAX_BODY_BYTES)]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    // The queue is global static state; the tests share the process, so they
    // run one at a time under this lock (cargo test is parallel by default).
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn lock() -> MutexGuard<'static, ()> {
        match TEST_LOCK.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        }
    }

    fn rec(model: &str) -> CaptureRecord {
        CaptureRecord {
            ts: 1,
            method: "POST".into(),
            path: "/v1/chat/completions".into(),
            model: model.into(),
            alias: Some("auto".into()),
            headers: vec![("user-agent".into(), "test".into())],
            client_ip: String::new(),
            redirect: String::new(),
            status: 200,
            secs: 1.0,
            usage: Some((10, 20)),
            request_body: b"{}".to_vec(),
            response_body: b"{}".to_vec(),
        }
    }

    #[test]
    fn should_capture_matches_the_chat_paths_only() {
        let _g = lock();
        subscribe();
        assert!(should_capture("POST", "/v1/chat/completions"));
        assert!(should_capture("POST", "/v1/completions"));
        assert!(!should_capture("POST", "/v1/models"));
        assert!(!should_capture("GET", "/v1/chat/completions"));
        assert!(!should_capture("POST", "/systemone"));
        unsubscribe();
    }

    #[test]
    fn publish_without_a_subscriber_is_a_no_op() {
        let _g = lock();
        unsubscribe();
        assert!(!subscriber());
        let before = dropped();
        publish(rec("m")); // must not panic, must not block
        assert_eq!(dropped(), before);
        assert!(next().is_none()); // not subscribed: nothing to take
    }

    #[test]
    fn a_published_record_round_trips_to_the_consumer() {
        let _g = lock();
        subscribe();
        assert!(subscriber());
        publish(rec("Qwen3"));
        let got = next().expect("the record arrives");
        assert_eq!(got.model, "Qwen3");
        assert_eq!(got.usage, Some((10, 20)));
        unsubscribe();
        assert!(!subscriber());
        assert!(next().is_none());
    }

    #[test]
    fn a_full_queue_drops_the_new_record_and_counts_it() {
        let _g = lock();
        subscribe();
        for _ in 0..QUEUE_CAP {
            publish(rec("m"));
        }
        let before = dropped();
        publish(rec("m")); // one past the cap
        assert_eq!(dropped(), before + 1);
        // The cap records are still queued; the overflow one is not.
        let mut n = 0;
        for _ in 0..QUEUE_CAP {
            assert!(next().is_some());
            n += 1;
        }
        assert_eq!(n, QUEUE_CAP);
        unsubscribe();
        assert!(next().is_none());
    }

    #[test]
    fn subscribing_again_clears_stale_records() {
        let _g = lock();
        subscribe();
        publish(rec("old"));
        subscribe(); // replaces the session: the queue starts empty
        publish(rec("new"));
        let got = next().expect("the new record");
        assert_eq!(got.model, "new");
        unsubscribe();
        assert!(next().is_none());
    }

    #[test]
    fn unsubscribing_wakes_a_waiting_consumer() {
        let _g = lock();
        subscribe();
        let handle = std::thread::spawn(next); // blocks: queue empty, active
        std::thread::sleep(std::time::Duration::from_millis(50));
        unsubscribe(); // must wake it, and it must see None
        let got = handle.join().expect("the consumer thread");
        assert!(got.is_none());
    }

    #[test]
    fn the_tee_stops_at_the_cap_and_flags_it() {
        let mut t = Tee::new();
        let chunk = vec![b'x'; MAX_BODY_BYTES];
        t.append(&chunk);
        assert_eq!(t.buf.len(), MAX_BODY_BYTES);
        assert!(t.capped());
        t.append(b"more");
        assert_eq!(t.buf.len(), MAX_BODY_BYTES); // nothing past the cap
        let taken = t.take();
        assert_eq!(taken.len(), MAX_BODY_BYTES);
        assert!(t.buf.is_empty());
    }

    #[test]
    fn capped_body_truncates_past_the_cap() {
        let big = vec![7u8; MAX_BODY_BYTES + 10];
        let out = capped_body(&big);
        assert_eq!(out.len(), MAX_BODY_BYTES);
        let small = vec![1, 2, 3];
        assert_eq!(capped_body(&small), small);
    }
}
