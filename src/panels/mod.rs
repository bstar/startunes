//! The Apple Music panels: BROWSE and NOW PLAYING.
//!
//! Drawn with STAR/CORE's panel chrome and the host's theme, so they sit in
//! STAR/AMP's dock beside the playlist and library as if they had always been
//! there. Neither knows where it is docked: the host gives each one a `Rect`,
//! routes keys and mouse events to the focused one through [`key`] and
//! [`mouse`], and calls [`Tunes::poll`] once a frame.
//!
//! Keys are only consumed when they mean something here; anything else is
//! returned to the host to handle as its own.

mod browse;
mod now;

pub use browse::BrowseView;
pub use now::NowPlayingView;

use starcore::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use starcore::ratatui::layout::Rect;

use crate::api::Rating;
use crate::engine::Request;
use crate::tunes::{Tab, Tunes};

/// Which Apple Music panel an event is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    Browse,
    NowPlaying,
}

/// Rows a host should give each panel at minimum.
pub const BROWSE_MIN_ROWS: u16 = 10;
pub const NOW_PLAYING_ROWS: u16 = 9;

/// Where the last frame put the things a click can land on.
#[derive(Debug, Clone, Default)]
pub struct Hits {
    pub tabs: Vec<(Tab, Rect)>,
    /// The browse list, with its first visible row index.
    pub list: Rect,
    pub list_scroll: usize,
    pub progress: Rect,
    pub route: Rect,
    pub transport: Vec<(Transport, Rect)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Previous,
    PlayPause,
    Next,
    Shuffle,
    Repeat,
}

/// Keys that work in either panel: the transport.
fn transport_key(t: &mut Tunes, k: &KeyEvent) -> bool {
    match k.code {
        KeyCode::Char(' ') => t.control(Request::PlayPause),
        KeyCode::Char('.') | KeyCode::Char('>') => t.control(Request::Next),
        KeyCode::Char(',') | KeyCode::Char('<') => t.control(Request::Previous),
        KeyCode::Char('}') => t.seek_by(10.0),
        KeyCode::Char('{') => t.seek_by(-10.0),
        KeyCode::Char('=') | KeyCode::Char('+') => t.volume_by(5),
        KeyCode::Char('-') => t.volume_by(-5),
        KeyCode::Char('s') => t.toggle_shuffle(),
        KeyCode::Char('R') => t.cycle_repeat(),
        _ => return false,
    }
    true
}

/// Handle a key for `panel`. Returns whether it was used.
pub fn key(t: &mut Tunes, panel: Panel, k: KeyEvent) -> bool {
    if k.kind == KeyEventKind::Release {
        return false;
    }
    match panel {
        Panel::Browse => browse_key(t, &k) || transport_key(t, &k),
        Panel::NowPlaying => now_key(t, &k) || transport_key(t, &k),
    }
}

/// [`key`] for a host with its own transport and focus keys, such as
/// STAR/AMP: only what browsing means is taken, and Tab, function keys and
/// anything with Ctrl or Alt are left to the host. Tabs are `[`/`]` and the
/// digits instead.
pub fn hosted_key(t: &mut Tunes, k: KeyEvent) -> bool {
    if k.kind == KeyEventKind::Release {
        return false;
    }
    let text = capturing_text(t);
    let host_owned = matches!(k.code, KeyCode::Tab | KeyCode::BackTab | KeyCode::F(_))
        || (!text
            && k.modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT));
    if host_owned {
        return false;
    }
    if !text {
        match k.code {
            KeyCode::Char(']') => {
                t.cycle_tab(1);
                return true;
            }
            KeyCode::Char('[') => {
                t.cycle_tab(-1);
                return true;
            }
            _ => {}
        }
    }
    browse_key(t, &k)
}

/// True while a text field is taking every key, so a host suspends its own
/// global shortcuts until it closes.
pub fn capturing_text(t: &Tunes) -> bool {
    t.search.editing || t.prompt.is_some()
}

fn edit_field(f: &mut crate::tunes::Field, k: &KeyEvent) -> bool {
    match k.code {
        KeyCode::Char(c)
            if !k
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            f.insert(c)
        }
        KeyCode::Backspace => f.backspace(),
        KeyCode::Left => f.left(),
        KeyCode::Right => f.right(),
        KeyCode::Home => f.cursor = 0,
        KeyCode::End => f.cursor = f.text.chars().count(),
        KeyCode::Char('u') if k.modifiers.contains(KeyModifiers::CONTROL) => {
            f.text.clear();
            f.cursor = 0;
        }
        _ => return false,
    }
    true
}

fn browse_key(t: &mut Tunes, k: &KeyEvent) -> bool {
    if let Some(prompt) = t.prompt.as_mut() {
        match k.code {
            KeyCode::Esc => t.prompt = None,
            KeyCode::Enter => {
                let name = prompt.text.trim().to_string();
                t.prompt = None;
                if !name.is_empty() {
                    t.save_level_as_playlist(name);
                }
            }
            _ => {
                edit_field(prompt, k);
            }
        }
        return true;
    }
    if t.search.editing {
        match k.code {
            KeyCode::Esc => t.search.editing = false,
            KeyCode::Enter => t.run_search(),
            KeyCode::Down => t.search.editing = false,
            _ => {
                edit_field(&mut t.search, k);
            }
        }
        return true;
    }
    let page = t.hits.list.height.max(1) as isize;
    match k.code {
        KeyCode::Char('/') => {
            if t.tab != Tab::Search {
                t.set_tab(Tab::Search);
            }
            t.search.editing = true;
            t.search.cursor = t.search.text.chars().count();
        }
        KeyCode::Tab => t.cycle_tab(1),
        KeyCode::BackTab => t.cycle_tab(-1),
        KeyCode::Char(c @ '1'..='8') => t.set_tab(Tab::ALL[(c as u8 - b'1') as usize]),
        KeyCode::Up | KeyCode::Char('k') => t.level_mut().step(-1),
        KeyCode::Down | KeyCode::Char('j') => t.level_mut().step(1),
        KeyCode::PageUp => t.level_mut().step(-page),
        KeyCode::PageDown => t.level_mut().step(page),
        KeyCode::Home | KeyCode::Char('g') => t.level_mut().home(),
        KeyCode::End | KeyCode::Char('G') => t.level_mut().end(),
        KeyCode::Enter => t.open(),
        KeyCode::Right => t.open_context(),
        KeyCode::Left | KeyCode::Backspace | KeyCode::Esc | KeyCode::Char('h') => return t.back(),
        KeyCode::Char('p') => t.play_selected(),
        KeyCode::Char('a') => t.add_selected_to_library(),
        KeyCode::Char('A') => t.choose_playlist_for_selected(),
        KeyCode::Char('L') => t.rate_selected(Rating::Love),
        KeyCode::Char('D') => t.rate_selected(Rating::Dislike),
        KeyCode::Char('U') => t.rate_selected(Rating::Clear),
        KeyCode::Char('S') => t.prompt = Some(Default::default()),
        KeyCode::Char('r') => t.refresh(),
        _ => return false,
    }
    true
}

fn now_key(t: &mut Tunes, k: &KeyEvent) -> bool {
    match k.code {
        KeyCode::Enter => t.control(Request::PlayPause),
        KeyCode::Left => t.seek_by(-10.0),
        KeyCode::Right => t.seek_by(10.0),
        KeyCode::Up => t.volume_by(5),
        KeyCode::Down => t.volume_by(-5),
        KeyCode::Char('l') | KeyCode::Char('L') => {
            let on = !t.status.track.as_ref().is_some_and(|x| x.loved);
            if let Some(track) = t.status.track.as_mut() {
                track.loved = on;
            }
            t.control(Request::Love { on });
        }
        _ => return false,
    }
    true
}

fn inside(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

/// Handle a mouse event inside `panel`. Returns whether it was used.
pub fn mouse(t: &mut Tunes, panel: Panel, m: MouseEvent) -> bool {
    let (x, y) = (m.column, m.row);
    match (panel, m.kind) {
        (Panel::Browse, MouseEventKind::ScrollDown) => t.level_mut().step(3),
        (Panel::Browse, MouseEventKind::ScrollUp) => t.level_mut().step(-3),
        (Panel::Browse, MouseEventKind::Down(MouseButton::Left)) => {
            if let Some((tab, _)) = t.hits.tabs.iter().find(|(_, r)| inside(*r, x, y)).copied() {
                t.set_tab(tab);
            } else if inside(t.hits.list, x, y) {
                let row = t.hits.list_scroll + (y - t.hits.list.y) as usize;
                let level = t.level_mut();
                if matches!(level.rows.get(row), Some(crate::tunes::Row::Item(_))) {
                    if level.cursor == row {
                        t.open();
                    } else {
                        level.cursor = row;
                    }
                }
            } else {
                return false;
            }
        }
        (Panel::NowPlaying, MouseEventKind::Down(MouseButton::Left)) => {
            if inside(t.hits.progress, x, y) && t.hits.progress.width > 0 {
                let d = t.status.track.as_ref().map_or(0.0, |tr| tr.duration);
                let frac = (x - t.hits.progress.x) as f64 / t.hits.progress.width as f64;
                t.control(Request::Seek { seconds: d * frac });
            } else if let Some((b, _)) = t
                .hits
                .transport
                .iter()
                .find(|(_, r)| inside(*r, x, y))
                .copied()
            {
                match b {
                    Transport::Previous => t.control(Request::Previous),
                    Transport::PlayPause => t.control(Request::PlayPause),
                    Transport::Next => t.control(Request::Next),
                    Transport::Shuffle => t.toggle_shuffle(),
                    Transport::Repeat => t.cycle_repeat(),
                }
            } else {
                return false;
            }
        }
        (Panel::NowPlaying, MouseEventKind::ScrollUp) => t.volume_by(2),
        (Panel::NowPlaying, MouseEventKind::ScrollDown) => t.volume_by(-2),
        _ => return false,
    }
    true
}

/// `m:ss`, or `h:mm:ss` past an hour.
pub fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// A panel header word that is never drawn: these panels lay out their
/// own header rows.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NoWords;

impl starcore::chrome::header::Word for NoWords {
    fn word(self) -> std::borrow::Cow<'static, str> {
        "".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clocks() {
        assert_eq!(clock(0.0), "0:00");
        assert_eq!(clock(276.9), "4:36");
        assert_eq!(clock(3725.0), "1:02:05");
    }
}
