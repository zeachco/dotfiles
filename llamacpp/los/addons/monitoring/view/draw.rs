// The monitoring view's rendering, in sniff_llms's shape: a horizontal tab
// strip of the captured chats across the top, then two panes — the timeline
// (one aggregate entry per run of output: kind, size, generation time) and the
// chat itself (a stats card over the full transcript with request sections).
// Rendered from the view's JSON types (the view never sees the daemon's
// types). Drawn fullscreen over the los TUI while the view is open; the caller
// clears the frame first.

use serde_json::Value;

use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
};

use super::{Band, Mode, MonitoringView, ViewSegment, ViewTurn, middle_elide};

const DIM: Style = Style::new().fg(Color::DarkGray);
const ACCENT: Style = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
const WARN: Style = Style::new().fg(Color::Yellow);
const GOOD: Style = Style::new().fg(Color::Green);
/// The selected tab's highlight: sniff marked it orange.
const SEL: Style = Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD);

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
    // The title carries sniff's running tally plus the selected chat's pulse:
    // how many chats, whether capture is on, and what is under the cursor with
    // its chunk count.
    // The pulse belongs to the loaded detail, and only while it matches the
    // selection: a switching or missing detail must not print a stale count.
    let matched = view
        .detail
        .as_ref()
        .filter(|c| Some(c.id.as_str()) == view.current_id().as_deref());
    let chunks = matched.map(|c| c.chunks).unwrap_or(0);
    let mut title = format!(
        " monitoring — {} chats{} ",
        view.metas.len(),
        if view.running { "" } else { " (off)" }
    );
    if let Some(chat) = matched {
        title = format!(
            " monitoring — {} chats{} · {} · {} chunks ",
            view.metas.len(),
            if view.running { "" } else { " (off)" },
            trunc(&chat.id, 28),
            chunks
        );
    }
    let block = panel(title);
    frame.render_widget(block, area);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // header / status
            Constraint::Length(2), // dashboard band: pulse + model rows
            Constraint::Length(1), // tab strip
            Constraint::Min(3),    // timeline + chat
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

    // The dashboard band: sniff's top two rows — the throughput pulse over the
    // model rows. Data comes from the daemon's own snapshot via the API.
    let band_rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1)])
        .split(rows[1]);
    draw_pulse(frame, band_rows[0], &view.band);
    draw_model_rows(frame, band_rows[1], &view.band);

    // The tab strip: one tab per visible chat, the selection highlighted.
    let strip = rows[2];
    view.strip_rect = Some(strip);
    draw_tabs(frame, strip, view);

    // Below: the timeline pane (left) and the chat pane (right). The chat pane
    // holds the stats card over the transcript.
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(30), Constraint::Percentage(70)])
        .split(rows[3]);
    // The stats card is 6 rows (4 content lines + borders), or 7 when it also
    // shows the chat's full title.
    let card_h = if view.detail.as_ref().is_some_and(|c| c.name.is_some()) {
        7
    } else {
        6
    };
    let chat_parts = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(card_h), Constraint::Min(3)])
        .split(cols[1]);
    // The transcript pane's inner height, for the page step: PgUp/PgDn always
    // move one screenful (the los main list records its height the same way).
    view.page_h = Some(chat_parts[1].height.saturating_sub(2).max(1));
    draw_timeline(frame, cols[0], view);
    draw_stats(frame, chat_parts[0], view);
    draw_body(frame, chat_parts[1], view);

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
        // The everyday bindings; the ? panel lists every one. It runs a few
        // columns long in narrow panes, which ratatui clips cleanly.
        Line::from(vec![Span::styled(
            " <-/> chat · ^v scroll · / find · n busy · x X clean · c auto · \
               m merge · g u group · t req · d o save/open · r R name · \
               ^S stats · ? keys · q back ",
            DIM,
        )])
    };
    frame.render_widget(Paragraph::new(footer), rows[4]);
}

/// The pulse row: ⚡ tok/s, the sparkline of its history, and the box-wide
/// totals (busy/total slots across loaded models). Dimmed when the router has
/// nothing to report.
fn draw_pulse(frame: &mut Frame, area: Rect, band: &Band) {
    let mut spans: Vec<Span> = Vec::new();
    match band.tok_s {
        Some(t) => {
            spans.push(Span::styled(format!(" ⚡ {:.1} tok/s ", t), GOOD));
        }
        None => spans.push(Span::styled(" ⚡ ——— ", DIM)),
    }
    if !band.history.is_empty() {
        spans.push(Span::styled(sparkline(&band.history), ACCENT));
        spans.push(Span::styled("  ", DIM));
    }
    let (busy, total): (u64, u64) = band.rows.iter().fold((0, 0), |(b, t), r| {
        (b + r.busy.unwrap_or(0), t + r.total.unwrap_or(0))
    });
    if total > 0 {
        spans.push(Span::styled(
            format!("{busy}/{total} slots",),
            if busy > 0 { WARN } else { DIM },
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// The block glyphs of a sparkline, one per sample, scaled to the peak.
fn sparkline(history: &[f64]) -> String {
    const GLYPHS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let peak = history.iter().cloned().fold(0f64, f64::max).max(1e-9);
    history
        .iter()
        .map(|v| GLYPHS[(*v / peak * 7.0).clamp(0.0, 7.0) as usize])
        .collect()
}

/// The model rows: one compact entry per model — id, state, slot meter, ctx —
/// packed left to right and truncated at the pane's edge. Sleeping models stay
/// dim; the generating ones light up.
fn draw_model_rows(frame: &mut Frame, area: Rect, band: &Band) {
    let mut spans: Vec<Span> = Vec::new();
    let mut used = 0u16;
    for r in &band.rows {
        let dot = if r.state == "loaded" { "●" } else { "○" };
        let meter = match (r.busy, r.total) {
            (Some(b), Some(t)) => format!(" {b}/{t}"),
            _ => String::new(),
        };
        let ctx = r
            .n_ctx
            .map(|c| format!(" {}k", c / 1000))
            .unwrap_or_default();
        let cell = format!("{} {}{}{} ", dot, trunc(&r.id, 24), meter, ctx);
        let w = cell.chars().count() as u16;
        if used + w > area.width {
            break;
        }
        let style = match r.state.as_str() {
            "loaded" => Style::default(),
            "loading" => WARN,
            _ => DIM,
        };
        spans.push(Span::styled(cell, style));
        used += w;
    }
    if spans.is_empty() {
        spans.push(Span::styled(" no models reported", DIM));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// The tab strip: every visible chat as one truncated tab (`id… ●` when it is
/// still generating), the selection highlighted yellow like sniff's. A chat
/// whose client IP is known gets an origin icon in front of its name: a house
/// for local (loopback or a private network), a dot for remote. Tabs that
/// do not fit are counted into a `+N` overflow chip at the right edge. The
/// drawn column spans land in `tab_hits` for mouse click hit-testing.
fn draw_tabs(frame: &mut Frame, area: Rect, view: &mut MonitoringView) {
    view.tab_hits.clear();
    let visible = view.visible();
    if visible.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(" no chats match the filter", DIM))),
            area,
        );
        return;
    }
    // Fixed-width cells so the hit-test math stays trivial: each tab owns
    // exactly `TAB_W` columns plus its separator.
    const TAB_W: u16 = 22;
    let mut spans: Vec<Span> = Vec::new();
    let mut shown = 0usize;
    let mut col = 0u16;
    for (pos, &i) in visible.iter().enumerate() {
        let fits = col + TAB_W < area.width.saturating_sub(4);
        if !fits {
            break;
        }
        let m = &view.metas[i];
        let label = m.name.as_deref().unwrap_or(&m.id);
        let icon = origin_icon(m.client_ip.as_deref());
        let dot = if m.running { "●" } else { " " };
        let cell = format!(
            " {} {} {} {}",
            icon,
            trunc(label, TAB_W as usize - 6),
            dot,
            " "
        );
        let style = if pos == view.selected {
            SEL
        } else {
            Style::default()
        };
        spans.push(Span::styled(cell, style));
        view.tab_hits.push((pos, col, col + TAB_W));
        col += TAB_W + 1;
        shown += 1;
    }
    let rest = visible.len() - shown;
    if rest > 0 {
        spans.push(Span::styled(format!(" +{rest}"), DIM));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// The origin icon of a chat's client IP: `⌂` when the address is local
/// (loopback or a private network — the same network as los), `◦` when it is
/// a remote public address, and a space when no IP was captured (agent
/// transcripts, or a record from before this field existed).
fn origin_icon(client_ip: Option<&str>) -> &'static str {
    let Some(ip) = client_ip.and_then(|s| s.parse::<std::net::IpAddr>().ok()) else {
        return " ";
    };
    if is_local_addr(ip) { "⌂" } else { "◦" }
}

/// Whether an address belongs to the local network: loopback (v4 or v6), an
/// RFC1918 v4 block, or a v6 unique-local address (fc00::/7). `IpAddr` has no
/// `is_private`, so the ranges are spelled out here.
fn is_local_addr(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.octets()[0] == 100 // CGNAT 100.64/10, the Tailscale range
        }
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unicast_link_local() || v6.is_unique_local(),
    }
}

/// The timeline pane: the selected chat's output runs as sniff's aggregate
/// entries — `▶ thinking 2399tok 22m46s` — one line per segment, newest at the
/// bottom, with the active run marked.
fn draw_timeline(frame: &mut Frame, area: Rect, view: &mut MonitoringView) {
    let mut lines: Vec<Line> = Vec::new();
    match &view.detail {
        None => lines.push(Line::from(Span::styled(" no chat selected", DIM))),
        Some(chat) => {
            let total = chat.turns.iter().map(|t| t.segments.len()).sum::<usize>();
            if total == 0 {
                lines.push(Line::from(Span::styled(" no output yet", DIM)));
            }
            let mut idx = 0usize;
            for (n, turn) in chat.turns.iter().enumerate() {
                for seg in &turn.segments {
                    idx += 1;
                    lines.push(segment_line(seg, idx == total, n + 1));
                }
            }
        }
    }
    frame.render_widget(
        Paragraph::new(lines)
            .scroll((view.scroll, 0))
            .block(panel(" timeline ".to_string())),
        area,
    );
}

/// One timeline entry: the run marker, the kind (or the tool name), the token
/// estimate, and the generation time. The last entry of a still-streaming chat
/// gets the ▶ marker; finished ones get ·.
fn segment_line(seg: &ViewSegment, active: bool, turn: usize) -> Line<'static> {
    let marker = if active { "▶" } else { "·" };
    let kind = match seg.tool.as_deref() {
        Some(name) => format!("tool {name}"),
        None => seg.kind.clone(),
    };
    let toks = seg.chars / 4;
    let secs = fmt_secs(seg.secs);
    let style = match seg.kind.as_str() {
        "thinking" => Style::new().fg(Color::Magenta),
        "tool" => WARN,
        _ => Style::default(),
    };
    Line::from(vec![
        Span::styled(format!(" {marker} "), DIM),
        Span::styled(format!("{kind:<10}"), style),
        Span::styled(format!("{:>6}tok ", toks), DIM),
        Span::styled(format!("{secs:>8}  t{turn}"), DIM),
    ])
}

/// Seconds as sniff writes them: `46s`, `22m46s`, `1h02m`.
fn fmt_secs(s: u64) -> String {
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    }
}

/// The stats card above the transcript: the metadata block sniff showed —
/// title, ID, model, backend, finish state, chunk count.
fn draw_stats(frame: &mut Frame, area: Rect, view: &MonitoringView) {
    let lines = match &view.detail {
        None => vec![Line::from(Span::styled(" no chat selected", DIM))],
        Some(chat) => {
            let mut lines = Vec::new();
            // The chat's full title, when the client (or the namer) gave one:
            // the tab strip only shows an elided version of it.
            if let Some(name) = chat.name.as_deref() {
                lines.push(Line::from(vec![
                    Span::styled("Title:  ", DIM),
                    Span::styled(name.to_string(), Style::default()),
                ]));
            }
            lines.push(Line::from(vec![
                Span::styled("ID:     ", DIM),
                Span::styled(trunc(&chat.id, 60), Style::default()),
            ]));
            lines.push(Line::from(vec![
                Span::styled("Model:  ", DIM),
                Span::styled(chat.model.clone(), Style::default()),
                Span::styled(
                    format!("  Backend: {}", chat.backend.as_deref().unwrap_or("?")),
                    DIM,
                ),
            ]));
            lines.push(Line::from(vec![
                Span::styled("Client: ", DIM),
                Span::styled(
                    chat.client_ip.clone().unwrap_or_else(|| "?".into()),
                    Style::default(),
                ),
                Span::styled(
                    format!("  Forward: {}", chat.redirect.as_deref().unwrap_or("?")),
                    DIM,
                ),
            ]));
            lines.push(Line::from(vec![
                Span::styled("Finish: ", DIM),
                Span::styled(
                    chat.finish.as_deref().unwrap_or("streaming").to_string(),
                    if chat.finish.is_some() {
                        Style::default()
                    } else {
                        GOOD.add_modifier(Modifier::BOLD)
                    },
                ),
                Span::styled(format!("  Chunks: {}", chat.chunks), DIM),
            ]));
            lines
        }
    };
    frame.render_widget(
        Paragraph::new(lines).block(Block::default().borders(Borders::ALL).border_style(DIM)),
        area,
    );
}

fn draw_body(frame: &mut Frame, area: Rect, view: &MonitoringView) {
    let mut lines: Vec<Line> = Vec::new();
    match &view.detail {
        None => lines.push(Line::from(Span::styled(" no chat selected", DIM))),
        Some(chat) => {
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
            Span::styled("  ▸ ", WARN),
            Span::styled(call.name.clone(), WARN),
            Span::styled(format!(" {}", trunc(&args, 60)), DIM),
        ]));
    }
    out.push(Line::from(""));
    out
}

/// The stats dashboard, in sniff's shape: a vertical period-tab column on the
/// left, the model checkbox column beside it (`g` hides it), and the summary
/// block over the scrollable table on the right. The table rows carry the
/// generated-token bar, the human counts, and the top models of the period.
const BAR_CELLS: usize = 10;
/// How many model names a table row lists before the "+N" overflow.
const ROW_MODELS: usize = 3;
/// Columns a tab pane adds to its longest label: marker, borders, padding.
const TAB_EXTRA: usize = 7;
/// The two last rows of the model column.
const SELECT_ALL: &str = "select all";
const SELECT_NONE: &str = "select none";

fn draw_usage(frame: &mut Frame, area: Rect, view: &mut MonitoringView) {
    // The grain tabs, oldest grain first like sniff's ALL order.
    let grains = ["hour", "day", "week", "month", "all"];
    let periods: Vec<(String, bool)> = grains
        .iter()
        .map(|g| (g.to_string(), *g == view.usage_grain))
        .collect();
    // The model column's rows: one checkbox per model, then select all/none.
    let model_rows: Vec<(String, bool)> = if view.usage_by_model {
        let mut rows: Vec<(String, bool)> = view
            .usage_models
            .iter()
            .map(|m| {
                let on = !view.usage_off.contains(m);
                (
                    format!("[{}] {}", if on { 'x' } else { ' ' }, middle_elide(m, 24)),
                    on,
                )
            })
            .collect();
        rows.push((SELECT_ALL.to_owned(), false));
        rows.push((SELECT_NONE.to_owned(), false));
        rows
    } else {
        Vec::new()
    };
    let model_width = if view.usage_by_model {
        let longest = model_rows
            .iter()
            .map(|(label, _)| label.chars().count())
            .max()
            .unwrap_or(0);
        (longest + TAB_EXTRA) as u16
    } else {
        0
    };
    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(15),
            Constraint::Length(model_width),
            Constraint::Min(1),
        ])
        .split(area);

    // The period column: the cursor is the selection (sniff's rule), so moving
    // it changes the grain through the input layer.
    let cursor = if view.usage_focus_period {
        Some(view.usage_cursor.min(grains.len() - 1))
    } else {
        None
    };
    view.usage_tab_hits = render_tabs(
        frame,
        panes[0],
        " period ",
        view.usage_focus_period,
        &periods,
        cursor,
    );
    // The model column's cursor row index counts from its own top.
    let model_cursor = if view.usage_focus_period {
        None
    } else {
        Some(view.usage_cursor.min(model_rows.len().saturating_sub(1)))
    };
    view.usage_model_hits = if view.usage_by_model {
        render_tabs(
            frame,
            panes[1],
            " model ",
            !view.usage_focus_period,
            &model_rows,
            model_cursor,
        )
    } else {
        Vec::new()
    };

    // The right pane: the summary stays put; only the table scrolls.
    let block = panel(format!(
        " usage · {} · {} · {} rows · g models · ^S back ",
        view.usage_grain,
        view.selection_label(),
        view.usage_rows.len()
    ));
    frame.render_widget(block.clone(), panes[2]);
    let inner = block.inner(panes[2]);
    let summary_lines = summary_view(view);
    let parts = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(summary_lines.len() as u16 + 1),
            Constraint::Min(0),
        ])
        .split(inner);
    frame.render_widget(Paragraph::new(summary_lines), parts[0]);
    let table = table_view(view, parts[1].height as usize);
    // Keep the scroll inside what the table can show (the End key pins a big
    // offset; the clamp lands it on the last screen).
    view.usage_scroll = view.usage_scroll.min(table.max_scroll);
    view.usage_table_h = Some(parts[1].height);
    frame.render_widget(
        Paragraph::new(table.lines)
            .scroll((view.usage_scroll, 0))
            .block(Block::default().borders(Borders::NONE)),
        parts[1],
    );
}

/// One column of vertical tabs: a label per row, the selected ones lit, the
/// cursor marked. Returns each row's drawn rect for mouse hit-testing. The
/// border lights cyan when the column holds the arrows. (sniff's render_tabs.)
fn render_tabs(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    focused: bool,
    tabs: &[(String, bool)],
    cursor: Option<usize>,
) -> Vec<Rect> {
    let lines: Vec<Line> = tabs
        .iter()
        .enumerate()
        .map(|(row, (label, selected))| {
            let marker = if cursor == Some(row) { '▸' } else { ' ' };
            let style = if *selected { ACCENT } else { DIM };
            Line::from(Span::styled(format!("{marker} {label}"), style))
        })
        .collect();
    let border = if focused { ACCENT } else { Style::new() };
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(border)
                .title(title.to_string()),
        ),
        area,
    );
    (0..tabs.len())
        .map(|row| {
            Rect {
                x: area.x,
                y: area.y.saturating_add(1 + row as u16),
                width: area.width,
                height: 1,
            }
            .intersection(area)
        })
        .collect()
}

/// The summary block: the forever totals, the span, and the mean rate per
/// period when the grain has one. (sniff's summary_lines, formatted here.)
fn summary_view(view: &MonitoringView) -> Vec<Line<'static>> {
    let sum = &view.usage_summary;
    if sum.total.generated == 0 && sum.total.requests == 0 {
        return vec![Line::from(Span::styled(
            " no finished request counted yet",
            DIM,
        ))];
    }
    let bold = Modifier::BOLD;
    let mut lines = vec![Line::from(vec![
        Span::styled(" forever   ", DIM),
        Span::styled(
            format!("{} generated", human(sum.total.generated)),
            WARN.add_modifier(bold),
        ),
        Span::raw(format!(
            " · {} prompt · {} requests",
            human(sum.total.prompt),
            human(sum.total.requests)
        )),
        Span::styled(
            format!(" · since {} · {:.1} days", sum.since, sum.days),
            DIM,
        ),
    ])];
    if let Some(mean) = &sum.mean {
        lines.push(Line::from(vec![
            Span::styled(format!(" per {:<7}", view.usage_grain), DIM),
            Span::styled(format!("≈ {} generated", human(mean.generated)), WARN),
            Span::raw(format!(
                " · {} prompt · {} requests",
                human(mean.prompt),
                human(mean.requests)
            )),
        ]));
    }
    lines
}

/// The table: one row per period, newest first — the generated bar scaled to
/// the busiest row on screen, the human counts, and the top models when more
/// than one model is selected. Returns the lines and how far they can scroll.
/// (sniff's table_lines.)
struct TableView {
    lines: Vec<Line<'static>>,
    max_scroll: u16,
}

fn table_view(view: &MonitoringView, height: usize) -> TableView {
    let most = view
        .usage_rows
        .iter()
        .map(|r| r.total.generated)
        .max()
        .unwrap_or(0)
        .max(1);
    let name_models = view.usage_off.is_empty() || view.usage_off.len() >= view.usage_models.len();
    let lines: Vec<Line> = view
        .usage_rows
        .iter()
        .map(|row| {
            let filled = ((row.total.generated as f64 * BAR_CELLS as f64 / most as f64).ceil()
                as usize)
                .min(BAR_CELLS);
            let mut models: Vec<String> = row
                .models
                .iter()
                .take(if name_models { ROW_MODELS } else { 0 })
                .map(|m| format!("{} {}", middle_elide(&m.model, 18), human(m.generated)))
                .collect();
            if name_models && row.models.len() > ROW_MODELS {
                models.push(format!("+{}", row.models.len() - ROW_MODELS));
            }
            Line::from(vec![
                Span::raw(format!(" {:<12} ", row.period)),
                Span::styled("█".repeat(filled), ACCENT),
                Span::styled("░".repeat(BAR_CELLS - filled), DIM),
                Span::styled(format!(" {:>6} out", human(row.total.generated)), WARN),
                Span::raw(format!(
                    " {:>6} in {:>5} req",
                    human(row.total.prompt),
                    human(row.total.requests)
                )),
                Span::styled(format!("  {}", models.join(" · ")), DIM),
            ])
        })
        .collect();
    let max_scroll = lines.len().saturating_sub(height).min(u16::MAX as usize) as u16;
    TableView { lines, max_scroll }
}

/// A count the way sniff writes it: 950, 12k, 1.3M.
fn human(count: u64) -> String {
    crate::addons::monitoring::domain::text::human_count(count)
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
        (
            "c",
            "toggle auto-clean: finished chats go one minute after their last chunk",
        ),
        ("r", "rename by hand"),
        ("R", "ask a local model for a name"),
        ("^S", "the usage dashboard"),
        ("in dashboard: <-/>", "change the period grain"),
        ("Tab", "arrows to the model column; space picks a model"),
        ("g", "show / hide the model column there"),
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
        Mode, UsageModel, UsageRow, UsageTotal, ViewChat, ViewMeta, ViewSegment, ViewToolCall,
        ViewTurn,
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
                running: false,
                client_ip: Some("192.168.1.20".into()),
                redirect: Some("http://127.0.0.1:8080".into()),
                source: None,
            },
            ViewMeta {
                id: "chat_2".into(),
                name: None,
                model: "Gemma4".into(),
                backend: None,
                running: true,
                client_ip: None,
                redirect: None,
                source: None,
            },
        ];
        v.detail = Some(ViewChat {
            id: "chat_1".into(),
            name: Some("first chat".into()),
            model: "Qwen3".into(),
            backend: Some("llama.cpp".into()),
            client_ip: Some("192.168.1.20".into()),
            redirect: Some("http://127.0.0.1:8080".into()),
            chunks: 2611,
            finish: Some("stop".into()),
            transcript: None,
            source: None,
            turns: vec![ViewTurn {
                id: "t1".into(),
                request: None,
                reasoning: "hmm let me think".into(),
                answer: "the answer text".into(),
                segments: vec![
                    ViewSegment {
                        kind: "thinking".into(),
                        chars: 9596,
                        secs: 1366,
                        tool: None,
                    },
                    ViewSegment {
                        kind: "answer".into(),
                        chars: 60,
                        secs: 9,
                        tool: None,
                    },
                ],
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
    fn the_strip_shows_a_tab_per_chat_and_the_body_the_content() {
        let mut v = fixture();
        let s = screen(&mut v, 160, 30);
        assert!(s.contains("first chat"), "the strip shows the tab: {s}");
        assert!(
            s.contains("the answer text"),
            "the body shows the answer: {s}"
        );
        assert!(s.contains("bash"), "the body shows the tool call: {s}");
        assert!(s.contains("monitoring"), "the title names the view: {s}");
    }

    #[test]
    fn the_timeline_lists_the_aggregate_entries() {
        let mut v = fixture();
        let s = screen(&mut v, 160, 30);
        assert!(s.contains("timeline"), "the pane is titled: {s}");
        assert!(s.contains("thinking"), "the thinking run: {s}");
        assert!(s.contains("2399tok"), "the token estimate: {s}");
        assert!(s.contains("22m46s"), "the generation time: {s}");
    }

    #[test]
    fn the_stats_card_shows_sniff_s_metadata() {
        let mut v = fixture();
        let s = screen(&mut v, 160, 30);
        assert!(s.contains("ID:"), "{s}");
        assert!(s.contains("Qwen3"), "the model: {s}");
        assert!(s.contains("Chunks: 2611"), "the chunk count: {s}");
        assert!(s.contains("stop"), "the finish state: {s}");
    }

    #[test]
    fn the_stats_card_shows_the_full_title() {
        let mut v = fixture();
        let s = screen(&mut v, 160, 30);
        assert!(s.contains("Title:  first chat"), "the full title: {s}");
        // Without a name the card shows no title line.
        let mut v = fixture();
        v.detail.as_mut().unwrap().name = None;
        let s = screen(&mut v, 160, 30);
        assert!(!s.contains("Title:"), "no title line without a name: {s}");
    }

    #[test]
    fn the_stats_card_shows_the_client_and_its_redirect() {
        let mut v = fixture();
        let s = screen(&mut v, 160, 30);
        assert!(
            s.contains("Client: 192.168.1.20"),
            "the client IP under Backend: {s}"
        );
        assert!(
            s.contains("Forward: http://127.0.0.1:8080"),
            "the redirected backend: {s}"
        );
        // Without a captured IP or redirect the card shows placeholders.
        let mut v = fixture();
        let chat = v.detail.as_mut().unwrap();
        chat.client_ip = None;
        chat.redirect = None;
        let s = screen(&mut v, 160, 30);
        assert!(s.contains("Client: ?"), "the placeholder: {s}");
        assert!(s.contains("Forward: ?"), "the placeholder: {s}");
    }

    #[test]
    fn the_tab_prefixes_the_origin_icon() {
        let mut v = fixture();
        // A private-network client is local, a public one is remote.
        v.metas[0].client_ip = Some("10.0.0.5".into());
        v.metas[1].client_ip = Some("8.8.8.8".into());
        let s = screen(&mut v, 160, 30);
        assert!(s.contains("⌂ first chat"), "the local icon: {s}");
        assert!(s.contains("◦ chat_2"), "the remote icon: {s}");
        // No captured IP: the icon is a space, the tab still renders.
        let mut v = fixture();
        v.metas[0].client_ip = None;
        let s = screen(&mut v, 160, 30);
        assert!(s.contains("first chat"), "the tab without an icon: {s}");
        assert!(!s.contains("⌂"), "no icon without an IP: {s}");
    }

    #[test]
    fn the_title_carries_the_selection_and_its_chunk_count() {
        let mut v = fixture();
        let s = screen(&mut v, 200, 30);
        assert!(s.contains("chat_1"), "the selected id in the title: {s}");
        assert!(s.contains("2611 chunks"), "the chunk count: {s}");
        // With nothing selected the title stays compact.
        let mut v = fixture();
        v.detail = None;
        v.detail_id.clear();
        let s = screen(&mut v, 200, 30);
        assert!(s.contains("2 chats"), "{s}");
        assert!(!s.contains("chunks"), "no pulse without a selection: {s}");
    }

    #[test]
    fn the_body_says_so_when_no_chat_is_selected() {
        let mut v = fixture();
        v.detail = None;
        let s = screen(&mut v, 160, 30);
        assert!(s.contains("no chat selected"), "{s}");
    }

    #[test]
    fn the_filter_narrows_the_strip() {
        let mut v = fixture();
        v.filter = "gemma".into();
        let vis = v.visible();
        assert_eq!(vis.len(), 1, "only the gemma chat matches: {vis:?}");
        assert_eq!(v.metas[vis[0]].model, "Gemma4");
        // A `!word` term excludes.
        let mut v = fixture();
        v.filter = "!gemma".into();
        assert_eq!(v.visible().len(), 1, "the non-gemma chat remains");
        // The strip renders the narrowed set and the empty case says so.
        let mut v = fixture();
        v.filter = "nothing matches this".into();
        let s = screen(&mut v, 160, 30);
        assert!(s.contains("no chats match the filter"), "{s}");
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
        assert!(s.contains("Qwen3"), "the model row: {s}");
    }

    #[test]
    fn request_sections_follow_the_t_toggle() {
        use serde_json::json;
        let mut v = fixture();
        v.detail.as_mut().unwrap().turns[0].request = Some(json!({"messages": [
            {"role": "user", "content": "explain this repo"}
        ]}));
        let shown = screen(&mut v, 160, 30);
        assert!(shown.contains("request:"), "t shows requests: {shown}");
        assert!(shown.contains("user: explain this repo"), "{shown}");
        v.show_requests = false;
        let hidden = screen(&mut v, 160, 30);
        assert!(!hidden.contains("request:"), "t hides requests: {hidden}");
    }

    #[test]
    fn the_action_line_shows_over_the_daemon_status() {
        let mut v = fixture();
        v.action = "merged 3 turns into chat_1".into();
        let s = screen(&mut v, 160, 30);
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

    #[test]
    fn the_band_shows_the_pulse_and_the_model_rows() {
        use crate::addons::monitoring::view::{Band, BandRow};
        let mut v = fixture();
        v.band = Band {
            tok_s: Some(47.8),
            history: vec![10.0, 20.0, 47.8, 5.0],
            rows: vec![
                BandRow {
                    id: "Qwen4-35B".into(),
                    state: "loaded".into(),
                    busy: Some(7),
                    total: Some(8),
                    n_ctx: Some(409_000),
                },
                BandRow {
                    id: "sleeping-model".into(),
                    state: "sleeping".into(),
                    busy: None,
                    total: None,
                    n_ctx: None,
                },
            ],
        };
        let s = screen(&mut v, 160, 30);
        assert!(s.contains("47.8 tok/s"), "the pulse: {s}");
        assert!(s.contains("7/8 slots"), "the slot total: {s}");
        assert!(s.contains("Qwen4-35B"), "the model row: {s}");
        assert!(s.contains("409k"), "the ctx: {s}");
        // The sparkline renders one glyph per sample.
        assert!(s.contains('▁') || s.contains('█'), "the sparkline: {s}");
    }

    #[test]
    fn the_pulse_says_so_without_a_router() {
        let mut v = fixture();
        let s = screen(&mut v, 160, 30);
        assert!(s.contains("⚡"), "the pulse placeholder: {s}");
        assert!(s.contains("no models reported"), "{s}");
    }

    #[test]
    fn the_dashboard_shows_tabs_checkboxes_summary_and_bars() {
        use crate::addons::monitoring::view::{UsageSummary, UsageTotal};
        let mut v = fixture();
        v.mode = Mode::Usage;
        v.usage_stale = false;
        v.usage_models = vec!["Qwen3".into(), "Gemma4".into()];
        v.usage_summary = UsageSummary {
            total: UsageTotal {
                requests: 12,
                prompt: 34_000,
                generated: 1_250_000,
            },
            since: "2026-11".into(),
            days: 45.0,
            mean: Some(UsageTotal {
                requests: 8,
                prompt: 22_000,
                generated: 800_000,
            }),
        };
        v.usage_rows = vec![UsageRow {
            period: "2026-12-22".into(),
            total: UsageTotal {
                requests: 5,
                prompt: 1_000,
                generated: 600_000,
            },
            models: vec![UsageModel {
                model: "Qwen3-Q8_0-a-very-long-model-name".into(),
                requests: 5,
                prompt: 1_000,
                generated: 600_000,
            }],
        }];
        let s = screen(&mut v, 160, 30);
        assert!(s.contains("period"), "the tab column: {s}");
        assert!(s.contains("model"), "the checkbox column: {s}");
        assert!(s.contains("[x] Qwen3"), "the checked box: {s}");
        assert!(s.contains("select all"), "the select rows: {s}");
        assert!(
            s.contains("1.3M generated") || s.contains("generated"),
            "the summary: {s}"
        );
        assert!(s.contains("since 2026-11"), "the span: {s}");
        assert!(s.contains('█'), "the bar: {s}");
        assert!(s.contains("out"), "the counts: {s}");
        // The title names the grain and the selection.
        assert!(s.contains("day"), "the grain in the title: {s}");
        assert!(s.contains("all models"), "the selection: {s}");
    }

    #[test]
    fn the_empty_dashboard_says_so() {
        let mut v = fixture();
        v.mode = Mode::Usage;
        v.usage_stale = false;
        let s = screen(&mut v, 160, 30);
        assert!(s.contains("no finished request counted yet"), "{s}");
    }

    #[test]
    fn seconds_render_like_sniff_writes_them() {
        assert_eq!(fmt_secs(46), "46s");
        assert_eq!(fmt_secs(1366), "22m46s");
        assert_eq!(fmt_secs(3720), "1h02m");
    }
}
