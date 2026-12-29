//! The usage accumulator for the monitoring addon (specs/monitoring.md).
//!
//! Ported from sniff_llms `addons/usage.rs`: totals per (hour, model), the
//! TSV persistence, the merge rule, and the grain rollups. The feed is
//! re-based: sniff parsed the router journal because it stood outside; los
//! owns the data, so every CaptureRecord the proxy publishes is folded in
//! directly here -- no journal parsing, no threads, no TUI types.
//!
//! The old sniff store is imported on first run, so the history survives
//! the port.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::{env, fs};

/// Characters of an hour key: `2026-12-04T17`. (sniff)
const HOUR_KEY_CHARS: usize = 13;
/// How often changed totals are written to the store. (sniff)
const SAVE_INTERVAL: Duration = Duration::from_secs(30);
/// The one bucket every model the router could not name lands in. (sniff)
const UNKNOWN_MODEL: &str = "unknown";
/// Hours in a mean month: 365.25 days / 12. (sniff)
const MONTH_HOURS: f64 = 730.5;

// ------------------------------------------------------------------- counts

/// What the server measured for a group of requests. (sniff, unchanged)
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Counts {
    pub requests: u64,
    /// Prompt tokens the server evaluated. Cached prompt tokens are not here.
    pub prompt: u64,
    pub generated: u64,
}

impl Counts {
    fn add(&mut self, other: Counts) {
        self.requests += other.requests;
        self.prompt += other.prompt;
        self.generated += other.generated;
    }
}

/// One measurement: the local hour, the model, and the counts. (sniff)
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    pub hour: String,
    pub model: String,
    pub counts: Counts,
}

/// Totals per (hour, model). The hour is the local hour of the record,
/// `2026-12-04T17`, so the keys sort by time. (sniff, unchanged)
pub type Hours = BTreeMap<(String, String), Counts>;
// -------------------------------------------------------------------- hours

/// `2026-12-04T17:22:24-05:00` into `2026-12-04T17`. `None` when the text is
/// not a timestamp. (sniff's `hour_key`, kept for parsing stored lines)
fn hour_key(stamp: &str) -> Option<String> {
    let key = stamp.get(..HOUR_KEY_CHARS)?;
    let shape_ok = key.char_indices().all(|(at, c)| match at {
        4 | 7 => c == '-',
        10 => c == 'T',
        _ => c.is_ascii_digit(),
    });
    shape_ok.then(|| key.to_owned())
}

/// The local hour key of a unix timestamp, `2026-12-04T17`. (sniff's
/// `now_hour`, re-based: the hour comes from the record's `ts`, not the
/// wall clock, so a buffered record lands in the hour it happened in.)
fn hour_of(ts: u64) -> String {
    let seconds = ts as i64;
    // `localtime_r` fills the buffer the caller owns.
    let mut broken = std::mem::MaybeUninit::<libc::tm>::uninit();
    let filled = unsafe { libc::localtime_r(&seconds, broken.as_mut_ptr()) };
    let (year, month, day, hour) = if filled.is_null() {
        // A broken clock: fall back to the UTC date of the epoch seconds.
        let (year, month, day) = civil_from_days(seconds.div_euclid(86_400));
        (year, month, day, seconds.rem_euclid(86_400) / 3600)
    } else {
        let broken = unsafe { broken.assume_init() };
        (
            broken.tm_year as i64 + 1900,
            broken.tm_mon as i64 + 1,
            broken.tm_mday as i64,
            broken.tm_hour as i64,
        )
    };
    format!("{year:04}-{month:02}-{day:02}T{hour:02}")
}
// ---------------------------------------------------------------- the store

/// Where the totals are kept: `$XDG_STATE_HOME/los/monitoring/usage.tsv`,
/// or the same under `~/.local/state`. (sniff's `default_store`, re-based
/// from `sniff-llms` to `los/monitoring`.)
pub fn default_store() -> Option<PathBuf> {
    let state = match env::var_os("XDG_STATE_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => PathBuf::from(env::var_os("HOME")?).join(".local/state"),
    };
    Some(state.join("los").join("monitoring").join("usage.tsv"))
}

/// The old sniff store, imported once on first run: the same XDG rule with
/// `sniff-llms` in place of `los/monitoring`. (new for los: the spec's
/// "history survives the port" promise.)
fn legacy_store() -> Option<PathBuf> {
    let state = match env::var_os("XDG_STATE_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => PathBuf::from(env::var_os("HOME")?).join(".local/state"),
    };
    Some(state.join("sniff-llms").join("usage.tsv"))
}

/// The store as text: one `hour model requests prompt generated` line per
/// total, tab-separated. (sniff, unchanged -- the old TSV imports cleanly.)
pub fn store_text(hours: &Hours) -> String {
    let mut out = String::new();
    for ((hour, model), counts) in hours {
        let model = model.replace(['\t', '\n'], " ");
        out.push_str(&format!(
            "{hour}\t{model}\t{}\t{}\t{}\n",
            counts.requests, counts.prompt, counts.generated
        ));
    }
    out
}

/// The opposite of `store_text`. A line that does not parse is skipped.
/// (sniff, unchanged.)
pub fn parse_store(text: &str) -> Hours {
    let mut hours = Hours::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        let [hour, model, requests, prompt, generated] = fields[..] else {
            continue;
        };
        let (Some(hour), Ok(requests), Ok(prompt), Ok(generated)) = (
            hour_key(hour).filter(|_| hour.len() == HOUR_KEY_CHARS),
            requests.parse(),
            prompt.parse(),
            generated.parse(),
        ) else {
            continue;
        };
        hours
            .entry((hour, normalize_model(model).to_owned()))
            .or_default()
            .add(Counts {
                requests,
                prompt,
                generated,
            });
    }
    hours
}

/// Older builds named a model the router could not identify by its port,
/// `port 33435`. Those are all one bucket now, so a stored line of that
/// shape is folded into `unknown` as the store is read. (sniff, unchanged.)
fn normalize_model(model: &str) -> &str {
    match model.strip_prefix("port ") {
        Some(rest) if !rest.is_empty() && rest.bytes().all(|c| c.is_ascii_digit()) => UNKNOWN_MODEL,
        _ => model,
    }
}
// ------------------------------------------------------------------- merge

/// The totals of the store and of the new source as one set.
///
/// The source is complete from its first hour on, and has nothing before it.
/// So the store wins before that hour and the source wins after it. In that
/// first hour both can be partial: the source may have started mid-hour, and
/// the store may have been written before it ended. There the larger count
/// wins, per model. (sniff's `merge`, unchanged; "journal" becomes "source":
/// the capture records replace the journal lines.)
pub fn merge(stored: &Hours, source: &Hours) -> Hours {
    let Some(((first, _), _)) = source.first_key_value() else {
        return stored.clone();
    };
    let mut merged: Hours = stored
        .iter()
        .filter(|((hour, _), _)| hour <= first)
        .map(|(key, counts)| (key.clone(), *counts))
        .collect();
    for (key, counts) in source {
        let kept = merged.entry(key.clone()).or_default();
        if counts.generated >= kept.generated {
            *kept = *counts;
        }
    }
    merged
}
// ----------------------------------------------------------------- calendar

/// Days from 1970-01-01 to a date of the proleptic Gregorian calendar. (sniff)
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The opposite of `days_from_civil`. (sniff)
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// The day number of an hour key, and its hour of the day. (sniff)
fn day_and_hour(hour: &str) -> Option<(i64, i64)> {
    let number = |range: std::ops::Range<usize>| hour.get(range)?.parse::<i64>().ok();
    let days = days_from_civil(number(0..4)?, number(5..7)?, number(8..10)?);
    Some((days, number(11..13)?))
}
// ------------------------------------------------------------------- grain

/// How the table groups the hours. (sniff; the TUI-only `step`/`heading`
/// helpers stay out -- the view owns tab navigation in P4.)
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Grain {
    /// The whole history as one period.
    All,
    Month,
    Week,
    Day,
    Hour,
}

impl Grain {
    /// The order of the period tabs: the shortest period first, the whole
    /// history last. (sniff)
    #[allow(dead_code)] // staged: the view's period tabs use it in P4
    pub const ALL: [Grain; 5] = [
        Grain::Hour,
        Grain::Day,
        Grain::Week,
        Grain::Month,
        Grain::All,
    ];

    #[allow(dead_code)] // staged: the view's period tabs use it in P4
    pub fn label(self) -> &'static str {
        match self {
            Grain::All => "forever",
            Grain::Month => "month",
            Grain::Week => "week",
            Grain::Day => "day",
            Grain::Hour => "hour",
        }
    }

    /// Hours in one period, for the mean rate. `None` for the whole history:
    /// it has no mean per period. (sniff; the view's mean-rate line uses it
    /// in P4, so it stays here for the rollup API.)
    #[allow(dead_code)]
    fn hours(self) -> Option<f64> {
        match self {
            Grain::All => None,
            Grain::Month => Some(MONTH_HOURS),
            Grain::Week => Some(168.0),
            Grain::Day => Some(24.0),
            Grain::Hour => Some(1.0),
        }
    }

    /// The period an hour belongs to, as a label that sorts by time. A week
    /// is named by its Monday, and the whole history is named by its year.
    /// (sniff, unchanged.)
    pub fn period(self, hour: &str) -> String {
        match self {
            Grain::All => hour.get(..4).unwrap_or(hour).to_owned(),
            Grain::Month => hour.get(..7).unwrap_or(hour).to_owned(),
            Grain::Day => hour.get(..10).unwrap_or(hour).to_owned(),
            Grain::Hour => format!("{}h", hour.replace('T', " ")),
            Grain::Week => {
                let Some((days, _)) = day_and_hour(hour) else {
                    return hour.to_owned();
                };
                // 1970-01-01 was a Thursday, so day 4 was a Monday.
                let monday = days - (days - 4).rem_euclid(7);
                let (year, month, day) = civil_from_days(monday);
                format!("{year:04}-{month:02}-{day:02}")
            }
        }
    }
}
// -------------------------------------------------------------------- rows

/// One row of the table: a period, its total, and its models, the one that
/// generated most first. (sniff, unchanged.)
#[derive(Debug, PartialEq)]
pub struct Row {
    pub period: String,
    pub total: Counts,
    pub models: Vec<(String, Counts)>,
}

/// The totals grouped by a key: one row per key, in key order. (sniff)
fn grouped(hours: &Hours, key: impl Fn(&str) -> String) -> Vec<Row> {
    let mut groups: BTreeMap<String, BTreeMap<&str, Counts>> = BTreeMap::new();
    for ((hour, model), counts) in hours {
        groups
            .entry(key(hour))
            .or_default()
            .entry(model)
            .or_default()
            .add(*counts);
    }
    groups
        .into_iter()
        .map(|(period, models)| {
            let mut total = Counts::default();
            let mut models: Vec<(String, Counts)> = models
                .into_iter()
                .map(|(model, counts)| {
                    total.add(counts);
                    (model.to_owned(), counts)
                })
                .collect();
            models.sort_by(|a, b| b.1.generated.cmp(&a.1.generated).then(a.0.cmp(&b.0)));
            Row {
                period,
                total,
                models,
            }
        })
        .collect()
}

/// The totals without the models in `off`. (sniff; the model column filter
/// the view uses.)
fn without<'a>(hours: &'a Hours, off: &BTreeSet<String>) -> std::borrow::Cow<'a, Hours> {
    if off.is_empty() {
        return std::borrow::Cow::Borrowed(hours);
    }
    std::borrow::Cow::Owned(
        hours
            .iter()
            .filter(|((_, name), _)| !off.contains(name))
            .map(|(key, counts)| (key.clone(), *counts))
            .collect(),
    )
}
// ------------------------------------------------------------------- state

/// The usage accumulator: the totals per (hour, model), the TSV path, and
/// the save bookkeeping. `Default`; the addon wraps it in Arc<Mutex<..>>.
/// (sniff's `Usage`, re-based: the journal/metrics plumbing and every TUI
/// field are gone -- the feed is `record`, the state is just the totals.)
/// The summary block's raw numbers: whole-history totals, the first period,
/// the span in days, and the optional mean rate per period.
#[derive(Debug, Default, PartialEq)]
pub struct Summary {
    pub total: Counts,
    pub since: String,
    pub days: f64,
    pub mean: Option<Counts>,
}

pub struct Usage {
    /// What the store held when the program started (or was imported).
    stored: Hours,
    /// What the capture records have added since.
    records: Hours,
    /// `merge(stored, records)`; rebuilt when `stale`.
    merged: Hours,
    stale: bool,
    /// The totals changed since the last write to the store.
    unsaved: bool,
    last_save: Instant,
    store: Option<PathBuf>,
}

impl Default for Usage {
    fn default() -> Self {
        Self {
            stored: Hours::new(),
            records: Hours::new(),
            merged: Hours::new(),
            stale: false,
            unsaved: false,
            last_save: Instant::now(),
            store: None,
        }
    }
}

impl Usage {
    /// Read the store and keep its path for the later writes. A missing file
    /// is an empty store. (sniff's `load`, plus the first-run import: when
    /// the new TSV does not exist and the old sniff one does, the old rows
    /// are loaded -- the spec's "history survives the port" promise.)
    pub fn load(&mut self, store: Option<PathBuf>) {
        let text = store
            .as_deref()
            .and_then(|path| fs::read_to_string(path).ok());
        let text = match text {
            Some(text) => Some(text),
            // The new store does not exist yet: try the old sniff store.
            None => legacy_store()
                .as_deref()
                .and_then(|path| fs::read_to_string(path).ok()),
        };
        if let Some(text) = text {
            self.stored = parse_store(&text);
            self.stale = true;
        }
        self.store = store;
    }

    /// Fold one capture record in: +1 request under the record's model, and
    /// its (completion, prompt) tokens when the reply carried a usage
    /// object. A record without usage still counts the request. (new for
    /// los: this replaces sniff's journal `Message::Sample` feed.)
    pub fn record(&mut self, record: &crate::capture::CaptureRecord) {
        // The record's usage is (completion, prompt): generated, then prompt.
        let (generated, prompt) = record.usage.unwrap_or((0, 0));
        self.apply(Sample {
            hour: hour_of(record.ts),
            model: record.model.clone(),
            counts: Counts {
                requests: 1,
                prompt,
                generated,
            },
        });
    }

    /// Fold one sample into the record totals. (sniff's
    /// `apply(Message::Sample)` branch, minus the journal/metrics split.)
    fn apply(&mut self, sample: Sample) {
        self.records
            .entry((sample.hour, sample.model))
            .or_default()
            .add(sample.counts);
        self.stale = true;
        self.unsaved = true;
    }

    /// The totals per (hour, model). The caller calls this at most once per
    /// read. (sniff's `hours`, minus the metrics branch.)
    pub fn hours(&mut self) -> &Hours {
        if self.stale {
            self.merged = merge(&self.stored, &self.records);
            self.stale = false;
        }
        &self.merged
    }

    /// Write the store when the totals changed and the last write is old
    /// enough. `force` drops the age condition: the program is closing.
    /// (sniff's `save`, unchanged.)
    pub fn save(&mut self, force: bool) {
        if !self.unsaved || (!force && self.last_save.elapsed() < SAVE_INTERVAL) {
            return;
        }
        self.last_save = Instant::now();
        let Some(path) = self.store.clone() else {
            return;
        };
        let text = store_text(self.hours());
        if write_atomic(&path, &text).is_ok() {
            self.unsaved = false;
        }
    }

    /// The table rows of one grain, the newest period first. `off` names the
    /// models the view has deselected. (sniff's `rows`, unchanged.)
    pub fn rows(&mut self, grain: Grain, off: &BTreeSet<String>) -> Vec<Row> {
        let hours = without(self.hours(), off);
        let mut rows = grouped(hours.as_ref(), |hour| grain.period(hour));
        rows.reverse();
        rows
    }

    /// What the dashboard's summary block shows: the whole-history totals
    /// with the deselected models removed, the first counted period, the span
    /// in days, and the mean rate per period of the asked grain (None for the
    /// whole history, which has no mean per period). (sniff's `summary_lines`
    /// numbers, computed here so the view only formats.)
    pub fn summary(&mut self, grain: Grain, off: &BTreeSet<String>) -> Summary {
        let hours = without(self.hours(), off);
        let hours = hours.as_ref();
        let mut total = Counts::default();
        for counts in hours.values() {
            total.requests += counts.requests;
            total.prompt += counts.prompt;
            total.generated += counts.generated;
        }
        let Some(((first_hour, _), _)) = hours.first_key_value() else {
            return Summary::default();
        };
        let ((last_hour, _), _) = hours.last_key_value().expect("first implies last");
        let since = grain.period(first_hour);
        // The days the history covers, ends included: one hour at one instant
        // is still one day, and the rate division never meets a zero.
        let days = match (day_and_hour(first_hour), day_and_hour(last_hour)) {
            (Some((a, _)), Some((b, _))) => (b - a + 1).max(1) as f64,
            _ => 1.0,
        };
        let mean = grain.hours().map(|period_hours| {
            let scale = period_hours / (days * 24.0);
            Counts {
                requests: (total.requests as f64 * scale).round() as u64,
                prompt: (total.prompt as f64 * scale).round() as u64,
                generated: (total.generated as f64 * scale).round() as u64,
            }
        });
        Summary {
            total,
            since,
            days,
            mean,
        }
    }

    /// The models of the whole history, in alphabetical order. (sniff's
    /// `models`, unchanged.)
    pub fn models(&mut self) -> Vec<String> {
        let names: BTreeSet<&String> = self.hours().keys().map(|(_, model)| model).collect();
        let mut names: Vec<String> = names.into_iter().cloned().collect();
        names.sort_by_key(|name| (name.to_lowercase(), name.clone()));
        names
    }
}
// ------------------------------------------------------------------- atomic

/// Write through a temporary file, so a reader never sees half a store.
/// (sniff, unchanged.)
fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let temporary = path.with_extension("tsv.tmp");
    fs::write(&temporary, text)?;
    fs::rename(&temporary, path)
}
// ------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    /// A unique temp dir per test, cleaned up by the caller.
    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "los-usage-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A capture record with the fields the accumulator reads.
    fn record(ts: u64, model: &str, usage: Option<(u64, u64)>) -> crate::capture::CaptureRecord {
        crate::capture::CaptureRecord {
            ts,
            method: "POST".into(),
            path: "/v1/chat/completions".into(),
            model: model.into(),
            alias: None,
            headers: vec![],
            client_ip: String::new(),
            redirect: String::new(),
            status: 200,
            secs: 1.0,
            usage,
            request_body: vec![],
            response_body: vec![],
        }
    }

    /// A sample at a fixed hour, for the grain tests (the record feed needs
    /// a real timestamp; the hour strings are what the rollups read).
    fn sample(hour: &str, model: &str, generated: u64) -> Sample {
        Sample {
            hour: hour.into(),
            model: model.into(),
            counts: Counts {
                requests: 1,
                prompt: 5,
                generated,
            },
        }
    }

    /// Fill the store through the sample path (the tests below read grain
    /// rollups, not timestamps).
    fn filled(entries: &[(&str, &str, u64)]) -> Usage {
        let mut usage = Usage::default();
        for &(hour, model, generated) in entries {
            usage.apply(sample(hour, model, generated));
        }
        usage
    }

    #[test]
    fn the_summary_totals_the_filtered_history() {
        let mut usage = filled(&[
            ("2026-12-01T08", "big", 100),
            ("2026-12-01T09", "big", 50),
            ("2026-12-03T08", "small", 25),
        ]);
        let off: BTreeSet<String> = ["small".to_owned()].into_iter().collect();
        let all = usage.summary(Grain::All, &off);
        assert_eq!(
            all.total.generated, 150,
            "only the kept models count: {all:?}"
        );
        assert_eq!(all.total.requests, 2);
        assert_eq!(all.since, "2026", "the forever grain names by year");
        assert_eq!(all.days, 1.0, "the filter left only Dec 1 behind");
        assert_eq!(all.mean, None, "the whole history has no mean per period");

        // Unfiltered: Dec 1 through Dec 3 covers three days.
        let full = usage.summary(Grain::Day, &BTreeSet::new());
        assert_eq!(full.total.generated, 175);
        assert_eq!(full.days, 3.0);
        assert!(full.mean.is_some(), "a grain period carries a mean rate");
    }

    #[test]
    fn an_empty_store_summarizes_to_zeros() {
        let mut usage = Usage::default();
        let summary = usage.summary(Grain::Week, &BTreeSet::new());
        assert_eq!(summary.total, Counts::default());
        assert!(summary.since.is_empty());
        assert_eq!(summary.mean, None);
    }

    #[test]
    fn the_model_list_is_alphabetical_and_complete() {
        let mut usage = filled(&[
            ("2026-12-01T08", "zeta", 1),
            ("2026-12-01T08", "Alpha", 1),
            ("2026-12-02T08", "zeta", 1),
        ]);
        assert_eq!(usage.models(), ["Alpha", "zeta"], "case-insensitive order");
    }

    #[test]
    fn record_folds_usage_and_counts_requests_without_it() {
        let mut usage = Usage::default();
        let ts = 1_796_112_000; // any fixed second; the hour comes from it
        usage.record(&record(ts, "big", Some((42, 7))));
        usage.record(&record(ts, "big", None));
        usage.record(&record(ts + 3600, "small", Some((1, 2))));
        let hours = usage.hours().clone();
        let hour = hour_of(ts);
        assert_eq!(hour.len(), HOUR_KEY_CHARS);
        assert_eq!(
            hours[&(hour.clone(), "big".to_owned())],
            Counts {
                requests: 2,
                prompt: 7,
                generated: 42
            }
        );
        assert_eq!(
            hours[&(hour_of(ts + 3600), "small".to_owned())].generated,
            1
        );
    }

    #[test]
    fn store_text_and_parse_store_round_trip() {
        // Built through the feed so the shapes match what `save` writes.
        let mut usage = Usage::default();
        usage.record(&record(1_796_112_000, "big", Some((42, 7))));
        let text = store_text(usage.hours());
        assert!(text.starts_with(&format!("{}\tbig\t", hour_of(1_796_112_000))));
        let back = parse_store(&text);
        assert_eq!(back, *usage.hours());
        // A line that does not parse is skipped, not fatal.
        assert!(parse_store("garbage\n\n2026-12-08T19\tm\t1\t2\t3").len() == 1);
    }

    #[test]
    fn save_writes_the_tsv_and_load_reads_it_back() {
        let dir = temp_dir("save");
        let path = dir.join("usage.tsv");
        // Pre-create the new store (empty) so `load` does not fall back to
        // the real sniff store on this box.
        fs::write(&path, "").unwrap();
        let mut usage = Usage::default();
        usage.load(Some(path.clone()));
        usage.record(&record(1_796_112_000, "big", Some((42, 7))));
        usage.save(true);
        assert!(path.exists(), "save(true) writes even inside the interval");
        assert!(
            !path.with_extension("tsv.tmp").exists(),
            "the temp is renamed"
        );
        let mut reloaded = Usage::default();
        reloaded.load(Some(path.clone()));
        assert_eq!(
            reloaded.hours()[&(hour_of(1_796_112_000), "big".to_owned())].generated,
            42
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_keeps_stored_rows_before_the_first_and_the_source_wins_after() {
        let mut stored = Hours::new();
        stored.insert(
            ("2026-11-30T08".into(), "m".into()),
            Counts {
                requests: 1,
                prompt: 5,
                generated: 5,
            },
        );
        stored.insert(
            ("2026-12-01T09".into(), "m".into()),
            Counts {
                requests: 1,
                prompt: 5,
                generated: 9,
            },
        );
        let mut source = Hours::new();
        source.insert(
            ("2026-12-01T09".into(), "m".into()),
            Counts {
                requests: 1,
                prompt: 5,
                generated: 3,
            },
        );
        source.insert(
            ("2026-12-02T09".into(), "m".into()),
            Counts {
                requests: 1,
                prompt: 5,
                generated: 4,
            },
        );
        let merged = merge(&stored, &source);
        // Before the source's first hour: the stored row is kept as is.
        assert_eq!(
            merged[&("2026-11-30T08".to_owned(), "m".to_owned())].generated,
            5
        );
        // In the first hour the larger count wins (both can be partial).
        assert_eq!(
            merged[&("2026-12-01T09".to_owned(), "m".to_owned())].generated,
            9
        );
        // After it: the source wins.
        assert_eq!(
            merged[&("2026-12-02T09".to_owned(), "m".to_owned())].generated,
            4
        );
    }

    /// The fixture of sniff's `app_with_usage`: two models, `big` generated
    /// most.
    fn usage_with_samples() -> Usage {
        let mut usage = Usage::default();
        for (hour, model, generated) in [
            ("2026-12-01T10", "small", 10),
            ("2026-12-03T09", "big", 500),
            ("2026-12-04T17", "big", 300),
            ("2026-12-04T17", "small", 20),
        ] {
            usage.apply(sample(hour, model, generated));
        }
        usage
    }

    #[test]
    fn forever_grain_is_one_row_per_year() {
        // (sniff's `stats_view_forever_is_one_row_per_year`, minus the TUI
        // tab stepping.)
        let mut usage = usage_with_samples();
        usage.apply(sample("2025-06-01T08", "big", 100));
        let rows = usage.rows(Grain::All, &BTreeSet::new());
        // One row per year, the newest first.
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].period, "2026");
        assert_eq!(rows[0].total.generated, 830);
        assert_eq!(rows[1].period, "2025");
        assert_eq!(rows[1].total.generated, 100);
        assert_eq!(Grain::All.label(), "forever");
    }

    #[test]
    fn rows_are_all_periods_newest_first() {
        // (sniff's `stats_view_rows_are_all_periods_newest_first`, minus the
        // TUI selection.)
        let mut usage = usage_with_samples();

        // hour: one row per hour, the newest first.
        let rows = usage.rows(Grain::Hour, &BTreeSet::new());
        assert_eq!(
            rows.iter()
                .map(|row| row.period.clone())
                .collect::<Vec<_>>(),
            vec!["2026-12-04 17h", "2026-12-03 09h", "2026-12-01 10h"]
        );
        assert_eq!(rows[0].total.generated, 320);

        // day: one row per day, the newest first.
        assert_eq!(
            usage
                .rows(Grain::Day, &BTreeSet::new())
                .iter()
                .map(|row| row.period.clone())
                .collect::<Vec<_>>(),
            vec!["2026-12-04", "2026-12-03", "2026-12-01"]
        );

        // Older periods, so the table grows.
        for (hour, generated) in [
            ("2026-01-05T08", 10),
            ("2025-12-29T08", 10),
            ("2025-01-06T08", 10),
            ("2024-11-04T08", 10),
            ("2021-01-04T08", 10),
            ("2019-06-03T08", 10),
        ] {
            usage.apply(sample(hour, "big", generated));
        }

        // week: one row per week, named by its Monday, the newest first.
        assert_eq!(
            usage
                .rows(Grain::Week, &BTreeSet::new())
                .iter()
                .map(|row| row.period.clone())
                .collect::<Vec<_>>(),
            vec![
                "2026-11-30",
                "2026-01-05",
                "2025-12-29",
                "2025-01-06",
                "2024-11-04",
                "2021-01-04",
                "2019-06-03"
            ]
        );

        // month: one row per month, the newest first.
        assert_eq!(
            usage
                .rows(Grain::Month, &BTreeSet::new())
                .iter()
                .map(|row| row.period.clone())
                .collect::<Vec<_>>(),
            vec![
                "2026-12", "2026-01", "2025-12", "2025-01", "2024-11", "2021-01", "2019-06"
            ]
        );
    }

    #[test]
    fn stored_port_rows_regroup_into_unknown() {
        // (sniff's test, unchanged: older builds wrote one row per
        // unidentified port; reading folds them into the one bucket.)
        let text = "2026-12-08T19\tport 33435\t1\t5\t42\n\
                    2026-12-08T19\tport 54321\t1\t5\t7\n\
                    2026-12-08T19\tQwen4-35B-A3B\t1\t5\t3";
        let hours = parse_store(text);
        let unknown = hours
            .iter()
            .filter(|((_, model), _)| model == "unknown")
            .map(|(_, counts)| counts.generated)
            .sum::<u64>();
        assert_eq!(unknown, 49, "both port rows fold into unknown");
        assert!(
            !hours.keys().any(|(_, model)| model.starts_with("port ")),
            "no `port N` row survives"
        );
        assert_eq!(
            hours[&("2026-12-08T19".to_owned(), "Qwen4-35B-A3B".to_owned())].generated,
            3,
            "a named model is untouched"
        );
    }

    #[test]
    fn hour_of_has_the_shape_of_an_hour_key() {
        // (sniff's `now_hour_has_the_shape_of_an_hour_key`, re-based: the
        // hour comes from a record's timestamp, not the wall clock.)
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let hour = hour_of(now);
        assert_eq!(hour.len(), 13);
        let shaped = hour.char_indices().all(|(at, c)| match at {
            4 | 7 => c == '-',
            10 => c == 'T',
            _ => c.is_ascii_digit(),
        });
        assert!(shaped, "{hour} is not an hour key");
        assert!(
            hour[11..].parse::<u8>().is_ok_and(|hour| hour < 24),
            "{hour} has no hour of the day"
        );
    }

    #[test]
    fn first_run_imports_the_old_sniff_store() {
        // The spec's promise: the history survives the port. With no new TSV
        // and an old sniff one, `load` reads the old rows.
        let dir = temp_dir("import");
        let old = dir.join("sniff-llms").join("usage.tsv");
        fs::create_dir_all(old.parent().unwrap()).unwrap();
        fs::write(&old, "2026-11-01T08\tm\t3\t10\t77\n").unwrap();
        // Point the XDG rule at the temp dir for this test only. The other
        // tests never read XDG_STATE_HOME, so the process-wide change is
        // safe here (edition 2024 makes set_var unsafe; restored below).
        let saved = env::var_os("XDG_STATE_HOME");
        unsafe { env::set_var("XDG_STATE_HOME", &dir) };
        let mut usage = Usage::default();
        usage.load(Some(dir.join("los").join("monitoring").join("usage.tsv")));
        match saved {
            Some(value) => unsafe { env::set_var("XDG_STATE_HOME", value) },
            None => unsafe { env::remove_var("XDG_STATE_HOME") },
        }
        let hours = usage.hours();
        assert_eq!(
            hours[&("2026-11-01T08".to_owned(), "m".to_owned())].generated,
            77,
            "the old rows are loaded"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
