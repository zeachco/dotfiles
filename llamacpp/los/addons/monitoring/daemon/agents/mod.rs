// The agent-transcript tailers: claude-code and codex. Both CLIs talk TLS
// straight to Anthropic / OpenAI, so los's proxy never sees them; the only way
// to watch them is to read the JSONL transcripts they write to disk
// (specs/monitoring.md, the "agent transcripts" section).
//
// sniff_llms found those transcripts by watching the network (ngrep saw the TLS
// ClientHello to api.anthropic.com, then lsof mapped the connection to a pid).
// los has no packet capture, and claude-code's per-pid session records are not
// always present, so los takes the simpler, sturdier road: scan the transcript
// directories themselves and tail whatever changed recently. No lsof, no ps, no
// packet framing — just files and byte offsets.
//
// This module is the shared machinery: `Tail` (a byte-offset reader for one
// file) and `Reply` (one assistant response, the unit the store turns into a
// Turn). The two tailers — `claudecode` and `codex` — parse their own JSONL
// shapes into `Reply`s and feed the store. Daemon-side only: no TUI types.

use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::addons::monitoring::domain::turn::ToolCall;

pub mod claudecode;
pub mod codex;

/// How much of a transcript a new tail reads on its first pass. A long history
/// is bounded to this window; only the most recent part is loaded, then the
/// tail follows appended bytes. Mirrors sniff_llms's tail window.
const TAIL_START_BYTES: u64 = 256 * 1024;

/// A byte-offset tailer for one transcript file.
///
/// The first `read` starts `TAIL_START_BYTES` from the end (a fragment of a
/// line may sit at that boundary; it is dropped). After that each `read`
/// returns only the lines appended since the last call, and a line counts only
/// once its `\n` is on disk. If the file shrinks under us (truncated or
/// rotated) the tail starts over from the beginning.
pub(crate) struct Tail {
    path: PathBuf,
    offset: u64,
    /// True until the first (possibly partial) line at the start boundary has
    /// been seen and dropped.
    skip_partial: bool,
    /// Bytes after the last complete `\n`, kept until the rest of the line
    /// arrives.
    unfinished: Vec<u8>,
}

impl Tail {
    /// A tail positioned at the end of the last `TAIL_START_BYTES` of `path`.
    /// None when the file cannot be stat-ed (it does not exist yet).
    pub(crate) fn new(path: PathBuf) -> Option<Self> {
        let len = std::fs::metadata(&path).ok()?.len();
        let offset = len.saturating_sub(TAIL_START_BYTES);
        Some(Self {
            path,
            offset,
            skip_partial: offset > 0,
            unfinished: Vec::new(),
        })
    }

    /// The complete lines appended since the last call, as raw bytes for the
    /// caller to parse. Empty when nothing new landed or the file is gone.
    pub(crate) fn read(&mut self) -> Vec<Vec<u8>> {
        let mut file = match std::fs::File::open(&self.path) {
            Ok(f) => f,
            Err(_) => return Vec::new(),
        };
        // Truncated or rotated under us: the old offset is now past (or beyond)
        // the new end, so start over rather than stall forever.
        if let Ok(m) = file.metadata()
            && m.len() < self.offset
        {
            self.offset = 0;
            self.unfinished.clear();
            self.skip_partial = false;
        }
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return Vec::new();
        }
        let mut buf = Vec::new();
        if file.read_to_end(&mut buf).is_err() {
            return Vec::new();
        }
        self.offset += buf.len() as u64;
        self.unfinished.extend_from_slice(&buf);

        let mut lines = Vec::new();
        while let Some(pos) = self.unfinished.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.unfinished.drain(..=pos).collect();
            line.pop(); // the `\n` itself
            if self.skip_partial {
                // The tail began mid-line, so this first line is a fragment of
                // a line that started before us: drop it, keep the rest.
                self.skip_partial = false;
                continue;
            }
            if !line.is_empty() {
                lines.push(line);
            }
        }
        lines
    }
}

/// One assistant response parsed out of a transcript — the unit the store turns
/// into a `Turn`. `id` is the API response id (claude `msg_…`, codex `resp_…`):
/// a new id opens a new turn, the same id continues the last one. `request`
/// holds the user messages that led to it, shaped `{"messages": [...]}`.
pub(crate) struct Reply {
    pub id: String,
    pub model: Option<String>,
    pub request: Value,
    /// The reasoning / thinking text, blocks concatenated.
    pub reasoning: String,
    /// The visible answer text, blocks concatenated.
    pub answer: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Option<Value>,
    /// The stop reason, where the format has one (claude does, codex does not).
    pub stop: Option<String>,
}

impl Reply {
    pub(crate) fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            model: None,
            request: json!({"messages": []}),
            reasoning: String::new(),
            answer: String::new(),
            tool_calls: Vec::new(),
            usage: None,
            stop: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tmp(name: &str, content: &[u8]) -> PathBuf {
        let dir = std::env::temp_dir().join("los-agents-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{name}.jsonl"));
        std::fs::write(&path, content).unwrap();
        path
    }

    #[test]
    fn a_tail_reads_the_lines_already_there_then_what_is_appended() {
        let path = tmp("read_then_append", b"line1\nline2\n");
        let mut tail = Tail::new(path.clone()).unwrap();
        let first: Vec<String> = tail
            .read()
            .into_iter()
            .map(|l| String::from_utf8(l).unwrap())
            .collect();
        assert_eq!(first, ["line1", "line2"]);

        // Append a third line; only it comes back.
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        f.write_all(b"line3\n").unwrap();
        drop(f);
        let next: Vec<String> = tail
            .read()
            .into_iter()
            .map(|l| String::from_utf8(l).unwrap())
            .collect();
        assert_eq!(next, ["line3"]);
    }

    #[test]
    fn a_line_counts_only_once_its_newline_is_on_disk() {
        let path = tmp("partial_line", b"done\npar");
        let mut tail = Tail::new(path.clone()).unwrap();
        let first: Vec<String> = tail
            .read()
            .into_iter()
            .map(|l| String::from_utf8(l).unwrap())
            .collect();
        assert_eq!(first, ["done"], "the partial tail is held back");

        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        f.write_all(b"tial\n").unwrap();
        drop(f);
        let next: Vec<String> = tail
            .read()
            .into_iter()
            .map(|l| String::from_utf8(l).unwrap())
            .collect();
        assert_eq!(next, ["partial"], "the completed line arrives whole");
    }

    #[test]
    fn a_tail_started_mid_file_drops_the_fragment_line() {
        // Over the 256 KiB window so the tail begins mid-content: the first
        // line it sees is a fragment of the padding and must be dropped.
        let mut content = vec![b'x'; 300 * 1024];
        content.extend_from_slice(b"\nLINE_A\nLINE_B\n");
        let path = tmp("mid_file_start", &content);
        let mut tail = Tail::new(path).unwrap();
        let lines: Vec<String> = tail
            .read()
            .into_iter()
            .map(|l| String::from_utf8(l).unwrap())
            .collect();
        assert_eq!(lines, ["LINE_A", "LINE_B"], "the padding fragment is gone");
    }

    #[test]
    fn a_truncated_file_is_reread_from_the_start() {
        let path = tmp("truncated", b"line1\nline2\n");
        let mut tail = Tail::new(path.clone()).unwrap();
        let _: Vec<Vec<u8>> = tail.read(); // consumes both lines, offset at the end

        // Shrink the file under the tail.
        std::fs::write(&path, b"fresh\n").unwrap();
        let next: Vec<String> = tail
            .read()
            .into_iter()
            .map(|l| String::from_utf8(l).unwrap())
            .collect();
        assert_eq!(
            next,
            ["fresh"],
            "the tail restarted and read the new content"
        );
    }

    #[test]
    fn a_missing_file_yields_no_lines() {
        let path = std::env::temp_dir().join("los-agents-test/does-not-exist.jsonl");
        let _ = std::fs::remove_file(&path);
        assert!(
            Tail::new(path).is_none(),
            "a tail is not made for a missing file"
        );
    }
}
