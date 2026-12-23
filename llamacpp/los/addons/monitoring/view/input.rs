// The monitoring view's keys. `handle_key` returns true when the view should
// close: Esc at the root of the chat list. The caller (the los TUI event loop)
// then drops the view and returns to the main interface -- the view never quits
// los (specs/monitoring.md). While the search prompt is open, every key goes to
// the query instead.

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use serde_json::json;

use crate::api;
use crate::config;

use super::{Mode, MonitoringView};

/// The usage grains, in order; Left/Right step through them.
const GRAINS: [&str; 5] = ["hour", "day", "week", "month", "all"];

pub fn handle_key(view: &mut MonitoringView, key: KeyEvent) -> bool {
    if view.filter_edit {
        return filter_key(view, key);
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
        // Esc at the root closes the view (back to los), it does not quit.
        KeyCode::Esc => true,
        KeyCode::Up | KeyCode::Char('k') => {
            view.selected = view.selected.saturating_sub(1);
            view.scroll = 0;
            false
        }
        KeyCode::Down | KeyCode::Char('j') => {
            let count = view.visible().len();
            if view.selected + 1 < count {
                view.selected += 1;
                view.scroll = 0;
            }
            false
        }
        KeyCode::PageUp => {
            view.scroll = view.scroll.saturating_sub(10);
            false
        }
        KeyCode::PageDown => {
            view.scroll = view.scroll.saturating_add(10);
            false
        }
        KeyCode::Home => {
            view.scroll = 0;
            false
        }
        KeyCode::End => {
            // "Bottom": a large scroll; the paragraph clamps it at render.
            view.scroll = u16::MAX / 2;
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
        KeyCode::Char('x') => {
            if let Some(id) = view.current_id() {
                close_chat(&id);
                view.detail_id.clear(); // force a refetch of the new selection
            }
            false
        }
        _ => false,
    }
}

fn usage_key(view: &mut MonitoringView, key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Esc | KeyCode::Char('S') => {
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
            view.scroll = view.scroll.saturating_sub(10);
            false
        }
        KeyCode::PageDown => {
            view.scroll = view.scroll.saturating_add(10);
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

/// Close one chat through the control API (the `x` key). The next fetch drops
/// it from the list.
fn close_chat(id: &str) {
    let req = json!({"op": "monitoring", "do": "close", "id": id});
    let _ = api::call(
        &config::socket_path(),
        req,
        std::time::Duration::from_millis(800),
    );
}
