//! BROWSE: search, the listener's library, and what Apple suggests.
//!
//! ```text
//! ╔═ APPLE MUSIC — Search › Moving Pictures ══════════════════╗
//! ║ SEARCH  FOR YOU  RECENT  PLAYLISTS  ALBUMS  ARTISTS  SONGS ║
//! ║ / rush▏                                                    ║
//! ║ ▸ Tom Sawyer · Rush               HI-RES   4:36            ║
//! ║   Red Barchetta · Rush            HI-RES   6:10            ║
//! ║ ↵ open · p play · a add · A to playlist · / search         ║
//! ╚════════════════════════════════════════════════════════════╝
//! ```

use starcore::chrome::frame::{self, Badge, Frame, Tone};
use starcore::chrome::rgb;
use starcore::ratatui::buffer::Buffer;
use starcore::ratatui::layout::Rect;
use starcore::ratatui::style::{Modifier, Style};
use starcore::ratatui::widgets::Widget;
use starcore::theme::Theme;
use unicode_width::UnicodeWidthStr;

use super::{clock, NoWords};
use crate::tunes::{Purpose, Row, Severity, Tab, Tunes};

pub struct BrowseView<'a> {
    pub theme: &'a Theme,
    pub tunes: &'a mut Tunes,
    pub focused: bool,
}

fn put(buf: &mut Buffer, x: u16, y: u16, text: &str, width: usize, style: Style) -> u16 {
    if width == 0 {
        return 0;
    }
    let text = starcore::text::truncate(text, width);
    let w = UnicodeWidthStr::width(text.as_str()) as u16;
    buf.set_string(x, y, &text, style);
    w
}

impl Widget for BrowseView<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let t = self.theme;
        let tunes = self.tunes;
        let crumb = tunes.breadcrumb();
        let count = tunes
            .level()
            .rows
            .iter()
            .filter(|r| matches!(r, Row::Item(_)))
            .count();
        let badge_text = if tunes.level().loading {
            "loading".to_string()
        } else if count > 0 {
            count.to_string()
        } else {
            String::new()
        };
        let footer = match (&tunes.level().purpose, tunes.search.editing || tunes.prompt.is_some()) {
            (_, true) => "\u{21b5} done \u{b7} esc cancel",
            (Purpose::AddTo(_), _) => "\u{21b5} add here \u{b7} esc cancel",
            _ if area.width < 70 => "\u{21b5} open \u{b7} p play \u{b7} / search",
            _ => "\u{21b5} open \u{b7} p play \u{b7} a add \u{b7} A to playlist \u{b7} L love \u{b7} S save \u{b7} / search",
        };
        let body = frame::frame(
            area,
            buf,
            &Frame {
                theme: t,
                focused: self.focused,
                title: "apple music",
                detail: Some(&crumb),
                heading: false,
                badge: (!badge_text.is_empty()).then_some(Badge {
                    text: &badge_text,
                    tone: if tunes.level().loading {
                        Tone::Warn
                    } else {
                        Tone::Dim
                    },
                }),
                footer: Some(footer),
                words: &[] as &[NoWords],
            },
        );
        if body.width < 4 || body.height < 2 {
            return;
        }
        let x0 = body.x + 1;
        let width = body.width.saturating_sub(2) as usize;
        let mut y = body.y;

        // Tabs.
        tunes.hits.tabs.clear();
        let mut x = x0;
        for tab in Tab::ALL {
            let label = tab.label();
            let w = label.len() as u16;
            if x + w > body.x + body.width - 1 {
                break;
            }
            let style = if tab == tunes.tab {
                Style::default()
                    .fg(rgb(t.accent))
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            } else {
                Style::default().fg(rgb(t.header_fg))
            };
            buf.set_string(x, y, label, style);
            tunes.hits.tabs.push((tab, Rect::new(x, y, w, 1)));
            x += w + 2;
        }
        y += 1;

        // Search or prompt field.
        let field = if let Some(p) = &tunes.prompt {
            Some(("new playlist: ", p, true))
        } else if tunes.tab == Tab::Search && tunes.stack.len() == 1 {
            Some(("/ ", &tunes.search, tunes.search.editing))
        } else {
            None
        };
        if let Some((label, f, editing)) = field {
            let lw = put(buf, x0, y, label, width, Style::default().fg(rgb(t.accent)));
            let style = Style::default().fg(rgb(if editing { t.fg } else { t.row_meta_fg }));
            let shown = if f.text.is_empty() && !editing {
                "type / to search Apple Music and your library".to_string()
            } else {
                f.text.clone()
            };
            put(
                buf,
                x0 + lw,
                y,
                &shown,
                width.saturating_sub(lw as usize),
                style,
            );
            if editing {
                let before: String = f.text.chars().take(f.cursor).collect();
                let cx = x0 + lw + UnicodeWidthStr::width(before.as_str()) as u16;
                if cx < body.x + body.width - 1 {
                    let cell = &mut buf[(cx, y)];
                    cell.set_style(Style::default().add_modifier(Modifier::REVERSED));
                    if cell.symbol().trim().is_empty() {
                        cell.set_symbol(" ");
                    }
                }
            }
            y += 1;
        }

        // Status line at the bottom: an error, an action in progress, or a
        // notice.
        let bottom = body.y + body.height - 1;
        let status = if let Some(busy) = &tunes.busy {
            Some((format!("\u{2026} {busy}"), t.warn))
        } else {
            tunes.notice.as_ref().map(|n| {
                (
                    n.text.clone(),
                    if n.severity == Severity::Error {
                        t.error
                    } else {
                        t.ok
                    },
                )
            })
        };
        let list_bottom = if status.is_some() && bottom > y {
            bottom
        } else {
            bottom + 1
        };
        if let Some((text, colour)) = status {
            if bottom >= y {
                put(
                    buf,
                    x0,
                    bottom,
                    &text,
                    width,
                    Style::default().fg(rgb(colour)),
                );
            }
        }

        // The list.
        let list = Rect::new(body.x, y, body.width, list_bottom.saturating_sub(y));
        let playing = tunes
            .status
            .track
            .as_ref()
            .map(|tr| (tr.name.clone(), tr.artist.clone()));
        let level = tunes.level_mut();
        level.follow(list.height as usize);
        let scroll = level.scroll;
        if level.rows.is_empty() {
            let msg = if level.loading {
                "loading\u{2026}"
            } else if matches!(level.purpose, Purpose::AddTo(_)) {
                "you have no playlists of your own"
            } else {
                "nothing here"
            };
            starcore::chrome::empty(list, buf, t, msg);
        }
        for (i, row) in level
            .rows
            .iter()
            .enumerate()
            .skip(scroll)
            .take(list.height as usize)
        {
            let ry = list.y + (i - scroll) as u16;
            match row {
                Row::Heading(h) => {
                    put(
                        buf,
                        x0,
                        ry,
                        &h.to_uppercase(),
                        width,
                        Style::default()
                            .fg(rgb(t.header_fg))
                            .add_modifier(Modifier::BOLD),
                    );
                }
                Row::Item(item) => {
                    let cursor = i == level.cursor;
                    let is_playing = playing
                        .as_ref()
                        .is_some_and(|(n, a)| *n == item.name && *a == item.artist);
                    let (fg, bg) = if cursor && self.focused {
                        (t.row_cursor_fg, Some(t.row_cursor_bg))
                    } else if cursor {
                        (t.row_selected_fg, Some(t.row_selected_bg))
                    } else if is_playing {
                        (t.row_playing_fg, t.row_playing_bg)
                    } else {
                        (t.row_fg, None)
                    };
                    let mut base = Style::default().fg(rgb(fg));
                    if let Some(bg) = bg {
                        base = base.bg(rgb(bg));
                        buf.set_string(body.x, ry, " ".repeat(body.width as usize), base);
                    }
                    let meta = if cursor {
                        base
                    } else {
                        base.fg(rgb(t.row_meta_fg))
                    };

                    // Right side: quality badge and duration or kind.
                    let right_text = if item.kind().is_song() {
                        clock(item.duration_ms as f64 / 1000.0)
                    } else if item.track_count > 0 {
                        format!("{} {}", item.track_count, item.kind().tag())
                    } else {
                        item.kind().tag().to_string()
                    };
                    let quality = item.quality().unwrap_or("");
                    let right_w = right_text.len()
                        + if quality.is_empty() {
                            0
                        } else {
                            quality.len() + 2
                        };
                    let right_x = body.x + body.width - 1 - right_w as u16;
                    if width > right_w + 12 {
                        if !quality.is_empty() {
                            buf.set_string(right_x, ry, quality, base.fg(rgb(t.accent)));
                        }
                        buf.set_string(
                            right_x
                                + if quality.is_empty() {
                                    0
                                } else {
                                    quality.len() as u16 + 2
                                },
                            ry,
                            &right_text,
                            if cursor {
                                base
                            } else {
                                base.fg(rgb(t.row_duration_fg))
                            },
                        );
                    }
                    let room = if width > right_w + 12 {
                        width - right_w - 1
                    } else {
                        width
                    };

                    let marker = if is_playing {
                        "\u{266a} "
                    } else if item.explicit {
                        "E "
                    } else {
                        "  "
                    };
                    let mw = put(buf, x0, ry, marker, room, base.fg(rgb(t.accent)));
                    let name_w = put(
                        buf,
                        x0 + mw,
                        ry,
                        &item.name,
                        room.saturating_sub(mw as usize),
                        base.add_modifier(if is_playing {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                    );
                    let sub = item.subtitle();
                    if !sub.is_empty() {
                        let used = (mw + name_w) as usize;
                        put(
                            buf,
                            x0 + mw + name_w,
                            ry,
                            &format!(" \u{b7} {sub}"),
                            room.saturating_sub(used),
                            meta,
                        );
                    }
                }
            }
        }
        tunes.hits.list = list;
        tunes.hits.list_scroll = scroll;
    }
}
