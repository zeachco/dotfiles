// The router's prometheus surface: GET /metrics?model=<id>, per loaded model.
// The router has no aggregate metrics -- it proxies the request to the child --
// and it only answers when the router runs with --metrics (the flag propagates
// to every child it spawns). A router without it answers with an error, which
// shows up here as None and costs the TUI its tok/s readout, nothing else.
//
// Only the cumulative counters are read (tokens_predicted_total,
// prompt_tokens_total): the bucket gauges are window averages reset on every
// scrape, so they depend on who else is scraping. tok/s is the daemon's job --
// it keeps the previous totals and diffs them.

use std::time::Duration;

use crate::{http, router};

/// The cumulative token counters of one model, summed by the daemon across the
/// loaded models.
#[derive(Clone, Copy, Debug, Default)]
pub struct Totals {
    pub predicted: u64,
    pub prompt: u64,
}

/// GET /metrics?model=<id> -> the cumulative counters, or None when the model
/// is not loaded, the router runs without --metrics, or the request fails.
pub fn fetch(url: &str, model_id: &str, timeout: Duration) -> Option<Totals> {
    let q = router::urlencode(model_id);
    let resp = http::request("GET", &format!("{url}/metrics?model={q}"), None, timeout).ok()?;
    if !resp.ok() {
        return None;
    }
    Some(parse(&resp.body))
}

/// Pull the two counters out of prometheus text. Lines look like
/// "llamacpp:tokens_predicted_total 12345"; anything else is skipped, so a
/// renamed or added metric never breaks the read.
pub fn parse(body: &str) -> Totals {
    let mut out = Totals::default();
    for line in body.lines() {
        if line.starts_with('#') {
            continue;
        }
        let (name, value) = match line.split_once(' ') {
            Some((n, v)) => (n, v),
            None => continue,
        };
        let value = value.trim().parse::<f64>().unwrap_or(0.0);
        match name {
            "llamacpp:tokens_predicted_total" => out.predicted = value as u64,
            "llamacpp:prompt_tokens_total" => out.prompt = value as u64,
            _ => {}
        }
    }
    out
}
