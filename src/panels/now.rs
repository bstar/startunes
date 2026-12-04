//! NOW PLAYING: what Music.app is doing, and where its sound is going.
//!
//! ```text
//! ╔═ NOW PLAYING — native ══════════════════════════ HI-RES ═╗
//! ║ ▶ Tom Sawyer                                          ♥  ║
//! ║   Rush · Moving Pictures                                 ║
//! ║ 1:23 ━━━━━━━━━━━━━━━━━──────────────────────────── 4:36  ║
//! ║ |◀  ❚❚  ▶|   SHUFFLE  REPEAT ALL   VOL 80                ║
//! ║ ROUTE ▸ NATIVE · Music.app on this Mac, lossless         ║
//! ║ UP NEXT                                                  ║
//! ║   Red Barchetta · Rush                              6:10 ║
//! ╚══════════════════════════════════════════════════════════╝
//! ```

use starcore::chrome::frame::{self, Badge, Frame, Tone};
use starcore::chrome::rgb;
use starcore::ratatui::buffer::Buffer;
use starcore::ratatui::layout::Rect;
use starcore::ratatui::style::{Modifier, Style};
use starcore::ratatui::widgets::Widget;
use starcore::theme::Theme;
use unicode_width::UnicodeWidthStr;

use super::{clock, NoWords, Transport};
use crate::config::Route;
use crate::engine::Repeat;
use crate::tunes::Tunes;

pub struct NowPlayingView<'a> {
    pub theme: &'a Theme,
    pub tunes: &'a mut Tunes,
    pub focused: bool,
}

fn put(buf: &mut Buffer, x: u16, y: u16, text: &str, width: usize, style: Style) -> u16 {
    if width == 0 {
        return 0;
    }
    let text = starcore::text::truncate(text, width);
    buf.set_string(x, y, &text, style);
    UnicodeWidthStr::width(text.as_str()) as u16
}

impl Widget for NowPlayingView<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let t = self.theme;
        let tunes = self.tunes;
        let route = tunes.route();
        let quality = tunes.now_quality();
        let detail = route.label().to_lowercase();
        let footer = if self.focused {
            Some("space play \u{b7} \u{2190}\u{2192} seek \u{b7} \u{2191}\u{2193} vol \u{b7} o route \u{b7} l love")
        } else {
            None
        };
        let body = frame::frame(
            area,
            buf,
            &Frame {
                theme: t,
                focused: self.focused,
                title: "now playing",
                detail: Some(&detail),
                heading: false,
                badge: quality.map(|q| Badge {
                    text: q,
                    tone: Tone::Accent,
                }),
                footer,
                words: &[] as &[NoWords],
            },
        );
        tunes.hits.progress = Rect::default();
        tunes.hits.route = Rect::default();
        tunes.hits.transport.clear();
        if body.width < 10 || body.height < 2 {
            return;
        }
        let x0 = body.x + 1;
        let width = body.width.saturating_sub(2) as usize;
        let right = body.x + body.width - 1;
        let mut y = body.y;
        let last = body.y + body.height;

        if !tunes.status.running {
            let msg = if tunes.status_at.is_none() {
                "connecting to Music.app\u{2026}"
            } else {
                "Music.app is not running \u{b7} space to start"
            };
            starcore::chrome::empty(body, buf, t, msg);
            return;
        }

        let status = tunes.status.clone();
        let fg = Style::default().fg(rgb(t.fg));
        let meta = Style::default().fg(rgb(t.row_meta_fg));
        let accent = Style::default().fg(rgb(t.accent));

        // Title.
        let glyph = match status.state.as_str() {
            "playing" => "\u{25b6}",
            "paused" => "\u{2759}\u{2759}",
            _ => "\u{25a0}",
        };
        match &status.track {
            Some(track) => {
                let gw = put(buf, x0, y, glyph, 3, accent);
                let heart = if track.loved { "\u{2665}" } else { "" };
                let room = width.saturating_sub(gw as usize + 1 + heart.len().min(1) * 2);
                put(
                    buf,
                    x0 + gw + 1,
                    y,
                    &track.name,
                    room,
                    Style::default()
                        .fg(rgb(t.row_playing_fg))
                        .add_modifier(Modifier::BOLD),
                );
                if !heart.is_empty() {
                    buf.set_string(right - 1, y, heart, Style::default().fg(rgb(t.error)));
                }
                y += 1;
                if y < last {
                    let sub = [track.artist.as_str(), track.album.as_str()]
                        .iter()
                        .filter(|s| !s.is_empty())
                        .copied()
                        .collect::<Vec<_>>()
                        .join(" \u{b7} ");
                    put(
                        buf,
                        x0 + gw + 1,
                        y,
                        &sub,
                        width.saturating_sub(gw as usize + 1),
                        meta,
                    );
                    y += 1;
                }
            }
            None => {
                put(buf, x0, y, &format!("{glyph} stopped"), width, meta);
                y += 2;
            }
        }

        // Progress.
        if y < last {
            let dur = status.track.as_ref().map_or(0.0, |tr| tr.duration);
            let pos = tunes.position();
            let left = clock(pos);
            let rt = clock(dur);
            let bar_x = x0 + left.len() as u16 + 1;
            let bar_w = width.saturating_sub(left.len() + rt.len() + 2) as u16;
            put(buf, x0, y, &left, width, meta);
            if bar_w > 0 {
                let filled = if dur > 0.0 {
                    ((pos / dur).clamp(0.0, 1.0) * bar_w as f64).round() as u16
                } else {
                    0
                };
                buf.set_string(bar_x, y, "\u{2501}".repeat(filled as usize), accent);
                buf.set_string(
                    bar_x + filled,
                    y,
                    "\u{2500}".repeat((bar_w - filled) as usize),
                    Style::default().fg(rgb(t.divider)),
                );
                tunes.hits.progress = Rect::new(bar_x, y, bar_w, 1);
            }
            put(buf, bar_x + bar_w + 1, y, &rt, rt.len(), meta);
            y += 1;
        }

        // Transport and modes.
        if y < last {
            let mut x = x0;
            let play = if status.playing() {
                "\u{2759}\u{2759}"
            } else {
                "\u{25b6}"
            };
            let items: [(Transport, String, Style); 5] = [
                (Transport::Previous, "|\u{25c0}".into(), fg),
                (
                    Transport::PlayPause,
                    play.into(),
                    accent.add_modifier(Modifier::BOLD),
                ),
                (Transport::Next, "\u{25b6}|".into(), fg),
                (
                    Transport::Shuffle,
                    "SHUFFLE".into(),
                    if status.shuffle { accent } else { meta },
                ),
                (
                    Transport::Repeat,
                    match status.repeat {
                        Repeat::Off => "REPEAT".into(),
                        Repeat::All => "REPEAT ALL".into(),
                        Repeat::One => "REPEAT ONE".into(),
                    },
                    if status.repeat == Repeat::Off {
                        meta
                    } else {
                        accent
                    },
                ),
            ];
            for (i, (which, label, style)) in items.into_iter().enumerate() {
                let w = UnicodeWidthStr::width(label.as_str()) as u16;
                if x + w >= right {
                    break;
                }
                buf.set_string(x, y, &label, style);
                tunes.hits.transport.push((which, Rect::new(x, y, w, 1)));
                x += w + if i == 2 { 4 } else { 2 };
            }
            let vol = format!("VOL {}", status.volume);
            if x + vol.len() as u16 + 1 < right {
                buf.set_string(x + 1, y, &vol, meta);
            }
            y += 1;
        }

        // Route.
        if y < last {
            let receiver = &tunes.cfg.airplay.name;
            let pending = tunes.pending_route.is_some();
            let (name, what) = match route {
                Route::Native => (
                    "CONNECTING",
                    "Music.app \u{2192} STAR/AMP, starting".to_string(),
                ),
                Route::Airplay => (
                    "AIRPLAY",
                    format!("\u{2192} {receiver} \u{2192} STAR/AMP \u{b7} ALAC 16/44.1"),
                ),
                Route::Stream => (
                    "STREAM",
                    "Music.app \u{2192} BlackHole \u{2192} STAR/AMP \u{b7} bit-exact".to_string(),
                ),
            };
            let lw = put(buf, x0, y, "ROUTE ", width, meta);
            let nw = put(
                buf,
                x0 + lw,
                y,
                name,
                width.saturating_sub(lw as usize),
                Style::default()
                    .fg(rgb(if pending { t.warn } else { t.ok }))
                    .add_modifier(Modifier::BOLD),
            );
            put(
                buf,
                x0 + lw + nw + 1,
                y,
                &what,
                width.saturating_sub((lw + nw + 1) as usize),
                meta,
            );
            tunes.hits.route = Rect::new(x0, y, (lw + nw).max(1), 1);
            y += 1;
        }

        // Up next.
        if y + 1 < last && !tunes.up_next.is_empty() {
            put(
                buf,
                x0,
                y,
                "UP NEXT",
                width,
                Style::default()
                    .fg(rgb(t.header_fg))
                    .add_modifier(Modifier::BOLD),
            );
            y += 1;
            for track in &tunes.up_next {
                if y >= last {
                    break;
                }
                let d = clock(track.duration_ms as f64 / 1000.0);
                let room = width.saturating_sub(d.len() + 1);
                let nw = put(
                    buf,
                    x0 + 1,
                    y,
                    &track.name,
                    room.saturating_sub(1),
                    Style::default().fg(rgb(t.row_fg)),
                );
                put(
                    buf,
                    x0 + 1 + nw,
                    y,
                    &format!(" \u{b7} {}", track.artist),
                    room.saturating_sub(nw as usize + 1),
                    meta,
                );
                buf.set_string(
                    right - d.len() as u16,
                    y,
                    &d,
                    Style::default().fg(rgb(t.row_duration_fg)),
                );
                y += 1;
            }
        }
    }
}
