// The monitoring view's keys. `handle_key` returns true when the view should
// close: Esc (with an empty filter) or `q`. The caller (the los TUI event loop)
// then drops the view and returns to the main interface -- the view never quits
// los (specs/monitoring.md).
//
// The key map follows sniff_llms: <-/> select a chat, ^/v scroll its content,
// pages and Home/End, `/` search, ^S usage, `?` help, and the chat commands
// x X m g u t d o c r R. While the search or the rename prompt is open, every
// key goes to that prompt instead.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::json;

use crate::addons::monitoring::view::Mode;

use super::MonitoringView;

/// A large scroll offset: the paragraph clamps it at render, so End pins the
/// body to its bottom however long the content grows.
const BOTTOM: u16 = u16::MAX / 2;

pub fn handle_key(view: &mut MonitoringView, key: KeyEvent) -> bool {
    // A prompt owns every key while it is open: ^S included.
    if view.filter_edit {
        return filter_key(view, key);
    }
    if view.renaming.is_some() {
        return rename_key(view, key);
    }
    // ^S is global inside the view (the user's rule: it works from the
    // monitoring view and the los root, replacing the old Shift+S): it opens
    // the usage dashboard from the chat list or the help panel, and closes it
    // back from the dashboard.
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('s') {
        match view.mode {
            Mode::Usage => {
                view.mode = Mode::Chats;
                view.scroll = 0;
            }
            _ => {
                view.mode = Mode::Usage;
                view.scroll = 0;
                view.usage_stale = true;
            }
        }
        return false;
    }
    match view.mode {
        // Any key leaves help.
        Mode::Help => {
            view.mode = Mode::Chats;
            false
        }
        Mode::Usage => usage_key(view, key),
        Mode::Chats => chats_key(view, key),
    }
}

fn chats_key(view: &mut MonitoringView, key: KeyEvent) -> bool {
    match key.code {
        // Esc clears the filter when one is set (sniff's rule), else closes
        // the view. `q` closes it too -- neither ever quits los.
        KeyCode::Esc if !view.filter.is_empty() => {
            view.filter.clear();
            view.selected = 0;
            false
        }
        KeyCode::Esc | KeyCode::Char('q') => true,
        // Chat selection: the arrows step through the visible list.
        KeyCode::Left => {
            if view.selected > 0 {
                view.selected -= 1;
                view.action.clear();
            }
            false
        }
        KeyCode::Right => {
            if view.selected + 1 < view.visible().len() {
                view.selected += 1;
                view.action.clear();
            }
            false
        }
        // Body scrolling: one row, a page, or pinned to the bottom.
        KeyCode::Up => {
            view.follow = false;
            view.scroll = view.scroll.saturating_sub(1);
            false
        }
        KeyCode::Down => {
            view.scroll = view.scroll.saturating_add(1);
            false
        }
        KeyCode::PageUp => {
            view.follow = false;
            view.scroll = view.scroll.saturating_sub(page_step(view));
            false
        }
        KeyCode::PageDown => {
            view.scroll = view.scroll.saturating_add(page_step(view));
            false
        }
        KeyCode::Home => {
            view.follow = false;
            view.scroll = 0;
            false
        }
        KeyCode::End => {
            view.follow = true;
            view.scroll = BOTTOM;
            false
        }
        // Jump to the next chat that is still generating, wrapping around;
        // chats the filter hides are skipped.
        KeyCode::Char('n') => {
            next_running(view);
            false
        }
        // The chat commands: close, clean finished, merge left, group,
        // ungroup, toggle requests, dump, open transcript, auto-clean,
        // rename, AI-name. Each sends its op; the reply feeds the action line.
        KeyCode::Char('x') => {
            close_chat(view);
            false
        }
        KeyCode::Char('X') => {
            view.mutate(json!({"op": "monitoring", "do": "clean"}));
            false
        }
        KeyCode::Char('m') => {
            merge_left(view);
            false
        }
        KeyCode::Char('g') => {
            group_step(view);
            false
        }
        KeyCode::Char('u') => {
            view.mutate(json!({"op": "monitoring", "do": "ungroup",
                               "id": view.current_id().unwrap_or_default()}));
            false
        }
        KeyCode::Char('t') => {
            view.show_requests = !view.show_requests;
            view.action = if view.show_requests {
                "requests shown".into()
            } else {
                "requests hidden".into()
            };
            false
        }
        KeyCode::Char('d') => {
            dump_chat(view);
            false
        }
        KeyCode::Char('o') => {
            open_transcript(view);
            false
        }
        KeyCode::Char('c') => {
            view.mutate(json!({"op": "monitoring", "do": "autoclean"}));
            false
        }
        KeyCode::Char('r') => {
            if view.current_id().is_none() {
                view.action = "no chat to rename".into();
            } else {
                view.renaming = Some(String::new());
                view.action = "rename".into();
            }
            false
        }
        KeyCode::Char('R') => {
            if let Some(id) = view.current_id() {
                view.mutate(json!({"op": "monitoring", "do": "name", "id": id}));
            } else {
                view.action = "no chat to name".into();
            }
            false
        }
        KeyCode::Char('/') => {
            view.filter_edit = true;
            false
        }
        KeyCode::Char('?') => {
            view.mode = Mode::Help;
            false
        }
        _ => false,
    }
}

/// The dashboard's arrows follow sniff's two columns: up/down move the cursor
/// inside the focused column (the period tab IS the selection; the model rows
/// are picked with space/enter), Tab and <-/> hand the arrows to the other
/// column, `g` hides or shows the model column, and the page keys scroll the
/// table. (sniff's handle_usage_key.)
fn usage_key(view: &mut MonitoringView, key: KeyEvent) -> bool {
    // Row counts each column can hold right now; the cursor clamps to them.
    let grain_count = GRAINS.len();
    let model_count = if view.usage_by_model {
        view.usage_models.len() + 2 // plus select all / select none
    } else {
        0
    };
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => {
            view.mode = Mode::Chats;
            view.scroll = 0;
            false
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if view.usage_focus_period {
                // In the period column the cursor is the selection: moving it
                // changes the grain at once (sniff's rule).
                view.usage_cursor = view.usage_cursor.saturating_sub(1);
                set_grain(view, view.usage_cursor);
            } else {
                view.usage_cursor = view.usage_cursor.saturating_sub(1);
            }
            false
        }
        KeyCode::Down | KeyCode::Char('j') => {
            let last = if view.usage_focus_period {
                grain_count - 1
            } else {
                model_count.saturating_sub(1)
            };
            if view.usage_cursor < last {
                view.usage_cursor += 1;
                if view.usage_focus_period {
                    set_grain(view, view.usage_cursor);
                }
            }
            false
        }
        KeyCode::Tab | KeyCode::Right => {
            // Hand the arrows to the other column (Tab) or step the grain when
            // the period column already holds them (<-/> also steps, los rule).
            if key.code == KeyCode::Tab && view.usage_by_model {
                view.usage_focus_period = !view.usage_focus_period;
                view.usage_cursor = 0;
            } else if view.usage_focus_period {
                step_grain(view, 1);
                view.usage_cursor = view.usage_cursor.min(grain_count - 1);
            } else if view.usage_by_model {
                view.usage_focus_period = true;
                view.usage_cursor = 0;
            }
            false
        }
        KeyCode::Left => {
            if !view.usage_focus_period && view.usage_by_model {
                view.usage_focus_period = true;
                view.usage_cursor = 0;
            } else {
                step_grain(view, -1);
                view.usage_cursor = view.usage_cursor.min(grain_count - 1);
            }
            false
        }
        KeyCode::Char(' ') | KeyCode::Enter => {
            if !view.usage_focus_period && view.usage_by_model {
                pick_model_row(view);
            }
            false
        }
        KeyCode::Char('g') => {
            view.usage_by_model = !view.usage_by_model;
            view.usage_focus_period = true;
            view.usage_cursor = view.usage_cursor.min(grain_count - 1);
            false
        }
        KeyCode::PageUp => {
            view.usage_scroll = view.usage_scroll.saturating_sub(table_page(view));
            false
        }
        KeyCode::PageDown => {
            view.usage_scroll = view.usage_scroll.saturating_add(table_page(view));
            false
        }
        KeyCode::Home => {
            view.usage_scroll = 0;
            false
        }
        KeyCode::End => {
            view.usage_scroll = u16::MAX / 2;
            false
        }
        _ => false,
    }
}

/// Apply the model row under the cursor: a model toggles its checkbox, the
/// "select all"/"select none" rows act on the whole set. (sniff's pick.)
fn pick_model_row(view: &mut MonitoringView) {
    match view.usage_cursor {
        row if row < view.usage_models.len() => {
            let model = view.usage_models[row].clone();
            view.toggle_model(&model);
        }
        row if row == view.usage_models.len() => view.select_all_models(),
        row if row == view.usage_models.len() + 1 => view.select_none_models(),
        _ => {}
    }
}

/// Point the grain at row `index` of the tab order.
fn set_grain(view: &mut MonitoringView, index: usize) {
    if let Some(g) = GRAINS.get(index) {
        view.usage_grain = (*g).to_string();
        view.usage_stale = true;
        view.usage_scroll = 0;
    }
}

/// One screen of the table, from its drawn height when known.
fn table_page(view: &MonitoringView) -> u16 {
    view.usage_table_h.unwrap_or(10).saturating_sub(1).max(1)
}

/// While the search prompt is open: Esc clears the filter (sniff's rule),
/// Enter keeps it, Backspace and printable characters edit it.
fn filter_key(view: &mut MonitoringView, key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Esc => {
            view.filter_edit = false;
            view.filter.clear();
            view.selected = 0;
            false
        }
        KeyCode::Enter => {
            view.filter_edit = false;
            false
        }
        KeyCode::Backspace => {
            view.filter.pop();
            false
        }
        KeyCode::Char(c) => {
            view.filter.push(c);
            false
        }
        _ => false,
    }
}

/// While the rename prompt is open: type the name, Enter commits it through
/// the daemon's rename op (an empty name clears it, sniff's rule), Esc cancels.
fn rename_key(view: &mut MonitoringView, key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Esc => {
            view.renaming = None;
            view.action = "rename cancelled".into();
            false
        }
        KeyCode::Enter => {
            let name = view.renaming.take().unwrap_or_default();
            if let Some(id) = view.current_id() {
                view.mutate(json!({"op": "monitoring", "do": "rename",
                                   "id": id, "name": name.trim()}));
            }
            false
        }
        KeyCode::Backspace => {
            if let Some(buf) = view.renaming.as_mut() {
                buf.pop();
            }
            false
        }
        KeyCode::Char(c) => {
            if let Some(buf) = view.renaming.as_mut() {
                buf.push(c);
            }
            false
        }
        _ => false,
    }
}

/// Rows one wheel notch scrolls.
const WHEEL_STEP: u16 = 3;

/// The view's mouse: the wheel scrolls whatever is showing, a left click on
/// the tab strip picks that tab. Returns false -- the mouse never closes the
/// view. Hit-testing uses the spans recorded on the last draw.
pub fn handle_mouse(
    view: &mut MonitoringView,
    mouse: ratatui::crossterm::event::MouseEvent,
) -> bool {
    use ratatui::crossterm::event::{MouseButton, MouseEventKind};
    // While the dashboard is open, the wheel scrolls its table and clicks pick
    // tabs and checkboxes (sniff's rule); otherwise they scroll the body.
    let dashboard = matches!(view.mode, Mode::Usage);
    match mouse.kind {
        MouseEventKind::ScrollUp => {
            if dashboard {
                view.usage_scroll = view.usage_scroll.saturating_sub(WHEEL_STEP);
            } else {
                view.follow = false;
                view.scroll = view.scroll.saturating_sub(WHEEL_STEP);
            }
        }
        MouseEventKind::ScrollDown => {
            if dashboard {
                view.usage_scroll = view.usage_scroll.saturating_add(WHEEL_STEP);
            } else {
                view.scroll = view.scroll.saturating_add(WHEEL_STEP);
            }
        }
        MouseEventKind::Down(MouseButton::Left) => {
            if dashboard {
                // A period tab click selects the grain at once; a model row
                // click toggles its checkbox (the last two rows act on all).
                for (row, hit) in view.usage_tab_hits.iter().enumerate() {
                    if point_in(hit, mouse) {
                        set_grain(view, row);
                        view.usage_focus_period = true;
                        view.usage_cursor = row;
                        return false;
                    }
                }
                for (row, hit) in view.usage_model_hits.iter().enumerate() {
                    if point_in(hit, mouse) {
                        view.usage_focus_period = false;
                        view.usage_cursor = row;
                        pick_model_row(view);
                        return false;
                    }
                }
            } else if let Some(area) = view.strip_rect
                && mouse.row >= area.y
                && mouse.row < area.y + area.height
            {
                // The drawn spans say which tab owns each column range.
                for &(pos, start, end) in &view.tab_hits {
                    if mouse.column >= start && mouse.column < end {
                        view.selected = pos;
                        view.action.clear();
                        break;
                    }
                }
            }
        }
        _ => {}
    }
    false
}

/// Whether a mouse point lands inside a drawn rect.
fn point_in(hit: &ratatui::layout::Rect, mouse: ratatui::crossterm::event::MouseEvent) -> bool {
    mouse.column >= hit.x
        && mouse.column < hit.x + hit.width
        && mouse.row >= hit.y
        && mouse.row < hit.y + hit.height
}

/// One page of scrolling, measured from the body pane's drawn height when the
/// view knows it, ten rows otherwise.
fn page_step(view: &MonitoringView) -> u16 {
    view.page_h.unwrap_or(10).saturating_sub(1).max(1)
}

/// Jump to the next running chat in the visible list, wrapping; the filter
/// hides a chat from this jump too (sniff's rule). Status when none runs.
fn next_running(view: &mut MonitoringView) {
    let vis = view.visible();
    if vis.is_empty() {
        view.action = "no chats to jump to".into();
        return;
    }
    let mut i = view.selected;
    loop {
        i = (i + 1) % vis.len();
        let idx = vis[i];
        if view.metas[idx].running {
            view.selected = i;
            view.action = format!("jumped to running {}", view.metas[idx].id);
            return;
        }
        if i == view.selected {
            view.action = "no running chats".into();
            return;
        }
    }
}

/// Close the selected chat: forget it (the daemon ignores its ids afterwards)
/// and clear any group mark or pending detail that named it.
fn close_chat(view: &mut MonitoringView) {
    let Some(id) = view.current_id() else {
        view.action = "no chat to close".into();
        return;
    };
    if view.group_mark.as_deref() == Some(id.as_str()) {
        view.group_mark = None;
    }
    view.detail_id.clear();
    view.mutate(json!({"op": "monitoring", "do": "close", "id": id}));
    // Stay within the (now shorter) visible list.
    let count = view.visible().len();
    if count == 0 {
        view.selected = 0;
    } else if view.selected >= count {
        view.selected = count - 1;
    }
}

/// Merge the selected chat into the one on its left as a continuation: the
/// safety net for conversations whose threads were split by missed ids.
fn merge_left(view: &mut MonitoringView) {
    let vis = view.visible();
    if view.selected == 0 || vis.is_empty() {
        view.action = "nothing on the left to merge into".into();
        return;
    }
    let Some(id) = view.current_id() else { return };
    let into = view.metas[vis[view.selected - 1]].id.clone();
    view.mutate(json!({"op": "monitoring", "do": "merge", "id": id, "into": into}));
    view.selected -= 1;
    if view.group_mark.as_deref() == Some(into.as_str()) {
        view.group_mark = Some(id);
    }
}

/// The two-step group (sniff's rule): the first `g` marks the selected chat as
/// the parent, the second `g` on another chat groups it under the mark; a third
/// `g` on the marked chat clears it.
fn group_step(view: &mut MonitoringView) {
    let Some(child) = view.current_id() else {
        view.action = "no chat to group".into();
        return;
    };
    match view.group_mark.take() {
        None => {
            view.action = format!("group parent {child}: select a child and press g");
            view.group_mark = Some(child);
        }
        Some(parent) => {
            if parent == child {
                view.action = "group mark cleared".into();
            } else {
                view.mutate(json!({"op": "monitoring", "do": "group",
                                   "id": child, "parent": parent}));
            }
        }
    }
}

/// Dump the selected chat's plain-text render to ~/chat-id-<id>.log (sniff's
/// `d`: explicit dumps are the only persisted artifact besides the usage TSV).
fn dump_chat(view: &mut MonitoringView) {
    let Some(id) = view.current_id() else {
        view.action = "no chat to dump".into();
        return;
    };
    let Some(text) = view.detail.as_ref().and_then(|c| c.transcript.clone()) else {
        view.action = "no transcript to dump yet".into();
        return;
    };
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let safe: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let path = home.join(format!("chat-id-{safe}.log"));
    view.action = match std::fs::write(&path, text) {
        Ok(()) => format!("dumped {}", path.display()),
        Err(e) => format!("dump failed: {e}"),
    };
}

/// Open the chat's transcript file (agent tailers record where they read it)
/// in the system opener: `open -t` on macOS picks the text editor, elsewhere
/// `xdg-open`. Proxy-captured chats have no file and say so.
fn open_transcript(view: &mut MonitoringView) {
    let Some(path) = view
        .current_meta()
        .and_then(|m| m.source.clone())
        .or_else(|| view.detail.as_ref().and_then(|c| c.source.clone()))
    else {
        view.action = "no transcript on disk for this chat".into();
        return;
    };
    let (program, flags): (&str, &[&str]) = if cfg!(target_os = "macos") {
        ("open", &["-t"])
    } else {
        ("xdg-open", &[])
    };
    let started = Command::new(program)
        .args(flags)
        .arg(&path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    view.action = match started {
        Ok(_) => format!("opened {path}"),
        Err(e) => format!("{program} failed: {e}"),
    };
}

/// The usage grains, in order; Left/Right step through them.
const GRAINS: [&str; 5] = ["hour", "day", "week", "month", "all"];

fn step_grain(view: &mut MonitoringView, dir: isize) {
    let cur = GRAINS
        .iter()
        .position(|g| *g == view.usage_grain)
        .unwrap_or(1);
    let len = GRAINS.len() as isize;
    let next = (cur as isize + dir).rem_euclid(len) as usize;
    view.usage_grain = GRAINS[next].to_string();
    view.usage_cursor = next;
    view.usage_stale = true;
    view.usage_scroll = 0;
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::addons::monitoring::view::ViewMeta;
    use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::layout::Rect;

    fn mouse(kind: MouseEventKind, col: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            modifiers: KeyModifiers::NONE,
            column: col,
            row,
        }
    }

    fn view_with_two() -> MonitoringView {
        let mut v = MonitoringView::new();
        v.metas = vec![
            ViewMeta {
                id: "a".into(),
                model: "m1".into(),
                ..Default::default()
            },
            ViewMeta {
                id: "b".into(),
                model: "m2".into(),
                ..Default::default()
            },
            ViewMeta {
                id: "c".into(),
                model: "m3".into(),
                ..Default::default()
            },
        ];
        v
    }

    #[test]
    fn a_click_on_a_tab_picks_that_chat() {
        let mut v = view_with_two();
        // The strip's recorded spans: tab 0 owns cols 0..22, tab 1 owns 23..45.
        v.strip_rect = Some(Rect::new(0, 5, 120, 1));
        v.tab_hits = vec![(0, 0, 22), (1, 23, 45)];
        handle_mouse(
            &mut v,
            mouse(MouseEventKind::Down(MouseButton::Left), 30, 5),
        );
        assert_eq!(v.selected, 1, "column 30 is inside the second tab's span");
        // Outside every span (or off the strip's row) changes nothing.
        handle_mouse(
            &mut v,
            mouse(MouseEventKind::Down(MouseButton::Left), 60, 5),
        );
        assert_eq!(v.selected, 1);
        handle_mouse(
            &mut v,
            mouse(MouseEventKind::Down(MouseButton::Left), 30, 9),
        );
        assert_eq!(v.selected, 1);
    }

    #[test]
    fn in_the_dashboard_down_selects_the_next_grain() {
        use crate::addons::monitoring::view::Mode;
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState};
        let key = |code| KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        };
        let mut v = view_with_two();
        v.mode = Mode::Usage;
        assert_eq!(v.usage_grain, "day");
        handle_key(&mut v, key(KeyCode::Down));
        assert_eq!(v.usage_grain, "week", "down moves the grain selection");
        handle_key(&mut v, key(KeyCode::Up));
        assert_eq!(v.usage_grain, "day");
        // Tab hands the arrows to the model column; space picks a row.
        v.usage_models = vec!["a".into(), "b".into()];
        handle_key(&mut v, key(KeyCode::Tab));
        assert!(!v.usage_focus_period);
        handle_key(&mut v, key(KeyCode::Char(' ')));
        assert_eq!(v.usage_off, ["a"], "space toggled the first model off");
        // g hides the column and returns focus to the tabs.
        handle_key(&mut v, key(KeyCode::Char('g')));
        assert!(!v.usage_by_model);
        assert!(v.usage_focus_period);
    }

    #[test]
    fn ctrl_s_toggles_the_dashboard_and_shift_s_is_gone() {
        use crate::addons::monitoring::view::Mode;
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState};
        let mut v = view_with_two();
        let ctrl_s = KeyEvent {
            code: KeyCode::Char('s'),
            modifiers: KeyModifiers::CONTROL,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        };
        // ^S opens the dashboard from the chat list, rows flagged stale.
        assert!(!handle_key(&mut v, ctrl_s));
        assert_eq!(v.mode, Mode::Usage, "^S opened the dashboard");
        assert!(v.usage_stale, "the rows fetch on the next loop");
        // ^S closes it back to the chat list.
        assert!(!handle_key(&mut v, ctrl_s));
        assert_eq!(v.mode, Mode::Chats, "^S closed the dashboard");
        // The old Shift+S binding is gone: a plain 'S' does nothing now.
        let shift_s = KeyEvent {
            code: KeyCode::Char('S'),
            modifiers: KeyModifiers::SHIFT,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        };
        assert!(!handle_key(&mut v, shift_s));
        assert_eq!(v.mode, Mode::Chats, "Shift+S no longer opens anything");
    }

    #[test]
    fn ctrl_s_does_not_fire_while_a_prompt_is_open() {
        use crate::addons::monitoring::view::Mode;
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState};
        let mut v = view_with_two();
        let ctrl_s = KeyEvent {
            code: KeyCode::Char('s'),
            modifiers: KeyModifiers::CONTROL,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        };
        // The search prompt owns every key: ^S is typed as text, not a mode
        // switch.
        v.filter_edit = true;
        assert!(!handle_key(&mut v, ctrl_s));
        assert_eq!(v.mode, Mode::Chats, "the prompt keeps ^S as text");
        assert_eq!(v.filter, "s", "the character landed in the filter");
    }

    #[test]
    fn the_wheel_scrolls_and_never_closes() {
        let mut v = view_with_two();
        assert!(!handle_mouse(
            &mut v,
            mouse(MouseEventKind::ScrollDown, 3, 3)
        ));
        assert_eq!(v.scroll, WHEEL_STEP);
        handle_mouse(&mut v, mouse(MouseEventKind::ScrollUp, 3, 3));
        assert_eq!(v.scroll, 0);
        v.follow = true;
        handle_mouse(&mut v, mouse(MouseEventKind::ScrollUp, 3, 3));
        assert!(!v.follow, "scrolling up cancels the follow");
    }
}
