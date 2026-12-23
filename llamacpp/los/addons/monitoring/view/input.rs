// The monitoring view's keys. `handle_key` returns true when the view should
// close: Esc (with an empty filter) or `q`. The caller (the los TUI event loop)
// then drops the view and returns to the main interface -- the view never quits
// los (specs/monitoring.md).
//
// The key map follows sniff_llms: <-/> select a chat, ^/v scroll its content,
// pages and Home/End, `/` search, `S` usage, `?` help, and the chat commands
// x X m g u t d o c r R. While the search or the rename prompt is open, every
// key goes to that prompt instead.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use serde_json::json;

use crate::addons::monitoring::view::Mode;

use super::MonitoringView;

/// A large scroll offset: the paragraph clamps it at render, so End pins the
/// body to its bottom however long the content grows.
const BOTTOM: u16 = u16::MAX / 2;

pub fn handle_key(view: &mut MonitoringView, key: KeyEvent) -> bool {
    if view.filter_edit {
        return filter_key(view, key);
    }
    if view.renaming.is_some() {
        return rename_key(view, key);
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
        KeyCode::Char('S') => {
            view.mode = Mode::Usage;
            view.scroll = 0;
            view.usage_stale = true;
            false
        }
        KeyCode::Char('?') => {
            view.mode = Mode::Help;
            false
        }
        _ => false,
    }
}

fn usage_key(view: &mut MonitoringView, key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Esc | KeyCode::Char('S') | KeyCode::Char('q') => {
            view.mode = Mode::Chats;
            view.scroll = 0;
            false
        }
        KeyCode::Up | KeyCode::Char('k') => {
            view.scroll = view.scroll.saturating_sub(1);
            false
        }
        KeyCode::Down | KeyCode::Char('j') => {
            view.scroll = view.scroll.saturating_add(1);
            false
        }
        KeyCode::PageUp => {
            view.scroll = view.scroll.saturating_sub(page_step(view));
            false
        }
        KeyCode::PageDown => {
            view.scroll = view.scroll.saturating_add(page_step(view));
            false
        }
        KeyCode::Home => {
            view.scroll = 0;
            false
        }
        KeyCode::End => {
            view.scroll = BOTTOM;
            false
        }
        KeyCode::Left => {
            step_grain(view, -1);
            false
        }
        KeyCode::Right => {
            step_grain(view, 1);
            false
        }
        _ => false,
    }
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
    match mouse.kind {
        MouseEventKind::ScrollUp => {
            view.follow = false;
            view.scroll = view.scroll.saturating_sub(WHEEL_STEP);
        }
        MouseEventKind::ScrollDown => {
            view.scroll = view.scroll.saturating_add(WHEEL_STEP);
        }
        MouseEventKind::Down(MouseButton::Left) => {
            if let Some(area) = view.strip_rect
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
    view.usage_stale = true;
    view.scroll = 0;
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
