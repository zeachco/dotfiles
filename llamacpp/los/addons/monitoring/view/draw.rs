// The monitoring view's rendering: the chat list, the conversation content
// with tool calls, the usage dashboard, and the help keymap. In the spirit of
// sniff_llms's panes, rendered from the view's JSON types (the view never sees
// the daemon's types). Drawn fullscreen over the los TUI while the view is
// open; the caller clears the frame first.

use serde_json::Value;

use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap},
};

use super::{Mode, MonitoringView, ViewTurn};

const DIM: Style = Style::new().fg(Color::DarkGray);
const ACCENT: Style = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
const WARN: Style = Style::new().fg(Color::Yellow);
const GOOD: Style = Style::new().fg(Color::Green);

/// Draw the whole monitoring view into `area` (the full frame).
pub fn draw(frame: &mut Frame, area: Rect, view: &mut MonitoringView) {
    frame.render_widget(Clear, area);
    match view.mode {
        Mode::Chats => draw_chats(frame, area, view),
        Mode::Usage => draw_usage(frame, area, view),
        Mode::Help => draw_help(frame, area, view),
    }
}

fn panel(title: String) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_style(DIM)
        .title(title)
        .title_style(ACCENT)
}

fn draw_chats(frame: &mut Frame, area: Rect, view: &mut MonitoringView) {
    let block = panel(format!(
        " monitoring — {} chats{} ",
        view.metas.len(),
        if view.running { "" } else { " (off)" }
    ));
    frame.render_widget(block, area);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // header / status
            Constraint::Min(3),    // list + body
            Constraint::Length(1), // filter line / hints
        ])
        .split(area);

    // Header: an error wins; then the last action's line (sniff's status);
    // then the daemon's status + drop count, dimmed.
    let header = match &view.error {
        Some(e) => Line::from(vec![
            Span::styled(" ! ", WARN),
            Span::styled(e.clone(), WARN),
        ]),
        None if !view.action.is_empty() => Line::from(vec![
            Span::styled(" ", ACCENT),
            Span::styled(view.action.clone(), ACCENT),
        ]),
        None => {
            let dropped = if view.dropped > 0 {
                format!("  ·  {} dropped", view.dropped)
            } else {
                String::new()
            };
            let clean = if view.auto_clean {
                ""
            } else {
                "  ·  auto-clean off"
            };
            Line::from(vec![
                Span::styled(" ", DIM),
                Span::styled(view.status.clone(), DIM),
                Span::styled(format!("{dropped}{clean}"), DIM),
            ])
        }
    };
    frame.render_widget(Paragraph::new(header), rows[0]);

    // Body: chat list on the left, the conversation on the right.
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(34), Constraint::Percentage(66)])
        .split(rows[1]);
    // The body pane's inner height, for the page step: PgUp/PgDn always move
    // one screenful (the los main list records its height the same way).
    view.page_h = Some(cols[1].height.saturating_sub(2).max(1));
    // The list's area, for mouse click hit-testing.
    view.list_area = Some(cols[0]);
    draw_list(frame, cols[0], view);
    draw_body(frame, cols[1], view);

    // Footer: the rename or filter prompt while one is being typed, else the
    // key hints.
    let footer = if let Some(buf) = view.renaming.as_ref() {
        Line::from(vec![
            Span::styled("rename ", ACCENT),
            Span::raw(buf.clone()),
            Span::styled("▏", ACCENT),
            Span::styled("  enter commit · esc cancel", DIM),
        ])
    } else if view.filter_edit {
        Line::from(vec![
            Span::styled("/", ACCENT),
            Span::raw(view.filter.clone()),
            Span::styled("▏", ACCENT),
        ])
    } else {
        Line::from(vec![Span::styled(
            " <-/> chat · ^v scroll · / search · n next running · x close · \
               X clean · m merge · g/u group · t requests · d dump · o open · \
               c autoclean · r rename · R AI-name · S usage · ? help · q/esc back ",
            DIM,
        )])
    };
    frame.render_widget(Paragraph::new(footer), rows[2]);
}

fn draw_list(frame: &mut Frame, area: Rect, view: &MonitoringView) {
    let visible = view.visible();
    let items: Vec<ListItem> = visible
        .iter()
        .map(|&i| {
            let m = &view.metas[i];
            let name = m.name.as_deref().unwrap_or(&m.id);
            let dot = if m.running { "● " } else { "  " };
            let dot_style = if m.running { GOOD } else { DIM };
            ListItem::new(Line::from(vec![
                Span::styled(dot, dot_style),
                Span::styled(trunc(name, 18), Style::default()),
                Span::styled(format!(" {}", trunc(&m.model, 14)), DIM),
                Span::styled(format!(" {}t", m.turns), DIM),
            ]))
        })
        .collect();
    let mut state = ListState::default();
    state.select(Some(view.selected.min(items.len().saturating_sub(1))));
    let list = List::new(items)
        .block(Block::default().borders(Borders::RIGHT).border_style(DIM))
        .highlight_style(ACCENT)
        .highlight_symbol("▶ ");
    frame.render_stateful_widget(list, area, &mut state);
}

fn draw_body(frame: &mut Frame, area: Rect, view: &MonitoringView) {
    let mut lines: Vec<Line> = Vec::new();
    match &view.detail {
        None => lines.push(Line::from(Span::styled(" no chat selected", DIM))),
        Some(chat) => {
            lines.push(Line::from(vec![
                Span::styled(trunc(&chat.id, 40), ACCENT),
                Span::styled(format!("  {}", chat.model), DIM),
            ]));
            lines.push(Line::from(""));
            for (n, turn) in chat.turns.iter().enumerate() {
                lines.extend(turn_lines(n + 1, turn, view.show_requests));
            }
        }
    }
    let para = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .scroll((view.scroll, 0))
        .block(Block::default().borders(Borders::LEFT).border_style(DIM));
    frame.render_widget(para, area);
}

/// One turn's content: a divider, then (behind the `t` toggle) the request
/// messages, reasoning, answer, and tool calls.
fn turn_lines(n: usize, turn: &ViewTurn, show_requests: bool) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let finish = turn.finish.as_deref().unwrap_or("");
    out.push(Line::from(vec![
        Span::styled(format!("── turn {n} "), DIM),
        Span::styled(finish.to_string(), DIM),
    ]));
    if show_requests
        && let Some(messages) = turn
            .request
            .as_ref()
            .and_then(|r| r.get("messages"))
            .and_then(Value::as_array)
    {
        out.push(Line::from(Span::styled(
            "request:",
            Style::new().fg(Color::Blue),
        )));
        for m in messages {
            let role = m.get("role").and_then(Value::as_str).unwrap_or("?");
            let text = match m.get("content") {
                Some(Value::String(s)) => s.clone(),
                Some(other) => other.to_string(),
                None => String::new(),
            };
            for l in trunc(&text.replace('\n', " "), 200).lines() {
                out.push(Line::from(Span::styled(
                    format!("  {role}: {l}"),
                    Style::new().fg(Color::DarkGray),
                )));
            }
        }
    }
    if !turn.reasoning.is_empty() {
        out.push(Line::from(Span::styled(
            "thinking:",
            Style::new().fg(Color::Magenta),
        )));
        for l in turn.reasoning.lines() {
            out.push(Line::from(Span::styled(
                format!("  {l}"),
                Style::new().fg(Color::DarkGray),
            )));
        }
    }
    if !turn.answer.is_empty() {
        for l in turn.answer.lines() {
            out.push(Line::from(format!("  {l}")));
        }
    }
    for call in &turn.tool_calls {
        let args = call.arguments.replace('\n', " ");
        out.push(Line::from(vec![
            Span::styled("  ▸ ", Style::new().fg(Color::Yellow)),
            Span::styled(call.name.clone(), Style::new().fg(Color::Yellow)),
            Span::styled(format!(" {}", trunc(&args, 60)), DIM),
        ]));
    }
    out.push(Line::from(""));
    out
}

fn draw_usage(frame: &mut Frame, area: Rect, view: &mut MonitoringView) {
    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::from(vec![
        Span::styled(format!("{:<12}", "period"), ACCENT),
        Span::styled(format!("{:>8}", "req"), ACCENT),
        Span::styled(format!("{:>12}", "prompt"), ACCENT),
        Span::styled(format!("{:>12}", "generated"), ACCENT),
    ]));
    if view.usage_rows.is_empty() {
        lines.push(Line::from(Span::styled(" no usage recorded yet", DIM)));
    }
    for row in &view.usage_rows {
        lines.push(Line::from(vec![
            Span::styled(format!("{:<12}", row.period), Style::default()),
            Span::styled(format!("{:>8}", row.total.requests), Style::default()),
            Span::styled(format!("{:>12}", row.total.prompt), Style::default()),
            Span::styled(format!("{:>12}", row.total.generated), Style::default()),
        ]));
        // A bar over the requests, scaled to the busiest period on screen.
        let width = area.width.saturating_sub(46) as usize;
        let peak = view
            .usage_rows
            .iter()
            .map(|r| r.total.requests)
            .max()
            .unwrap_or(1)
            .max(1);
        let filled = if width > 0 {
            (row.total.requests * width as u64 / peak).min(width as u64) as usize
        } else {
            0
        };
        lines.push(Line::from(vec![Span::styled(
            format!("  {}", "█".repeat(filled)),
            GOOD,
        )]));
        // Every model of the period, indented: the quick "who spent it".
        for m in &row.models {
            lines.push(Line::from(vec![
                Span::styled(format!("  {:<24}", trunc(&m.model, 24)), DIM),
                Span::styled(
                    format!(
                        "{:>7} req · {:>9} prompt · {:>9} generated",
                        m.requests, m.prompt, m.generated
                    ),
                    DIM,
                ),
            ]));
        }
    }
    frame.render_widget(
        Paragraph::new(lines)
            .scroll((view.scroll, 0))
            .block(panel(format!(
                " usage — per {} · S or esc back ",
                view.usage_grain
            ))),
        area,
    );
}

fn draw_help(frame: &mut Frame, area: Rect, _view: &mut MonitoringView) {
    let block = panel(" monitoring help · any key back ".to_string());
    frame.render_widget(block, area);
    let keys = [
        ("<- / >", "select a chat"),
        ("^ / v", "scroll the conversation"),
        ("PgUp / PgDn", "page through the conversation"),
        ("Home / End", "top / follow the bottom"),
        ("n", "jump to the next running chat"),
        ("/", "search (multi-word AND, !word excludes)"),
        ("t", "show / hide the request sections"),
        ("x", "close the selected chat"),
        ("X", "clean the finished chats"),
        ("m", "merge into the chat on the left"),
        ("g / u", "group under a marked parent / ungroup"),
        ("d", "dump the chat to ~/chat-id-<id>.log"),
        ("o", "open the transcript file in an editor"),
        ("c", "toggle auto-clean of finished chats"),
        ("r", "rename by hand"),
        ("R", "ask a local model for a name"),
        ("S", "the usage dashboard (<-/> changes the grain)"),
        ("?", "this help"),
        ("q / esc", "back to the los main view"),
    ];
    let mut lines: Vec<Line> = Vec::new();
    for (key, what) in keys {
        lines.push(Line::from(vec![
            Span::styled(format!("  {key:<16}"), ACCENT),
            Span::styled(what, Style::default()),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn trunc(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let kept: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{kept}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::addons::monitoring::view::{
        Mode, UsageModel, UsageRow, UsageTotal, ViewChat, ViewMeta, ViewToolCall, ViewTurn,
    };
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn fixture() -> MonitoringView {
        let mut v = MonitoringView::new();
        v.metas = vec![
            ViewMeta {
                id: "chat_1".into(),
                name: Some("first chat".into()),
                model: "Qwen3".into(),
                backend: None,
                turns: 2,
                running: false,
                source: None,
            },
            ViewMeta {
                id: "chat_2".into(),
                name: None,
                model: "Gemma4".into(),
                backend: None,
                turns: 1,
                running: true,
                source: None,
            },
        ];
        v.detail = Some(ViewChat {
            id: "chat_1".into(),
            name: Some("first chat".into()),
            model: "Qwen3".into(),
            transcript: None,
            source: None,
            turns: vec![ViewTurn {
                id: "t1".into(),
                request: None,
                reasoning: "hmm let me think".into(),
                answer: "the answer text".into(),
                tool_calls: vec![ViewToolCall {
                    id: "c1".into(),
                    name: "bash".into(),
                    arguments: "{\"cmd\":\"ls\"}".into(),
                }],
                finish: Some("stop".into()),
            }],
        });
        v.detail_id = "chat_1".into();
        v
    }

    fn screen(v: &mut MonitoringView, w: u16, h: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| draw(f, f.area(), v)).unwrap();
        term.backend().to_string()
    }

    #[test]
    fn the_chats_view_renders_the_list_and_the_content() {
        let mut v = fixture();
        let s = screen(&mut v, 120, 30);
        assert!(
            s.contains("first chat"),
            "the list shows the chat name: {s}"
        );
        assert!(s.contains("Qwen3"), "the list shows the model: {s}");
        assert!(
            s.contains("the answer text"),
            "the body shows the answer: {s}"
        );
        assert!(s.contains("bash"), "the body shows the tool call: {s}");
        assert!(s.contains("monitoring"), "the title names the view: {s}");
    }

    #[test]
    fn the_body_says_so_when_no_chat_is_selected() {
        let mut v = fixture();
        v.detail = None;
        let s = screen(&mut v, 120, 30);
        assert!(s.contains("no chat selected"), "{s}");
    }

    #[test]
    fn the_filter_narrows_the_list() {
        let mut v = fixture();
        v.filter = "gemma".into();
        let vis = v.visible();
        assert_eq!(vis.len(), 1, "only the gemma chat matches: {vis:?}");
        assert_eq!(v.metas[vis[0]].model, "Gemma4");
        // A `!word` term excludes.
        let mut v = fixture();
        v.filter = "!gemma".into();
        assert_eq!(v.visible().len(), 1, "the non-gemma chat remains");
    }

    #[test]
    fn the_usage_dashboard_renders() {
        let mut v = fixture();
        v.mode = Mode::Usage;
        v.usage_stale = false;
        v.usage_rows = vec![UsageRow {
            period: "2026-12-22".into(),
            total: UsageTotal {
                requests: 5,
                prompt: 100,
                generated: 50,
            },
            models: vec![UsageModel {
                model: "Qwen3".into(),
                requests: 5,
                prompt: 100,
                generated: 50,
            }],
        }];
        let s = screen(&mut v, 100, 24);
        assert!(s.contains("usage"), "{s}");
        assert!(s.contains("period"), "the table header: {s}");
        assert!(s.contains("2026-12-22"), "the row period: {s}");
        assert!(s.contains("Qwen3"), "the top model: {s}");
    }

    #[test]
    fn request_sections_follow_the_t_toggle() {
        use serde_json::json;
        let mut v = fixture();
        v.detail.as_mut().unwrap().turns[0].request = Some(json!({"messages": [
            {"role": "user", "content": "explain this repo"}
        ]}));
        let shown = screen(&mut v, 140, 30);
        assert!(shown.contains("request:"), "t shows requests: {shown}");
        assert!(shown.contains("user: explain this repo"), "{shown}");
        v.show_requests = false;
        let hidden = screen(&mut v, 140, 30);
        assert!(!hidden.contains("request:"), "t hides requests: {hidden}");
    }

    #[test]
    fn the_action_line_shows_over_the_daemon_status() {
        let mut v = fixture();
        v.action = "merged 3 turns into chat_1".into();
        let s = screen(&mut v, 140, 30);
        assert!(s.contains("merged 3 turns"), "{s}");
    }

    #[test]
    fn the_help_view_lists_the_keys() {
        let mut v = fixture();
        v.mode = Mode::Help;
        let s = screen(&mut v, 100, 30);
        assert!(s.contains("select a chat"), "{s}");
        assert!(s.contains("usage dashboard"), "{s}");
        assert!(s.contains("back to the los main view"), "{s}");
    }
}
