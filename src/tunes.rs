//! The Apple Music model the panels draw and the keys act on.
//!
//! Nothing here blocks a frame. Network requests and Music.app commands run
//! on short-lived threads and report back through a channel that
//! [`Tunes::poll`] drains once per frame; a background poller keeps the
//! now-playing state fresh. Results for a view the listener has already left
//! are recognised by their sequence number and dropped.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use crossbeam_channel::{unbounded, Receiver, Sender};

use crate::api::{Client, Item, Kind, Rating, Section};
use crate::config::{Config, Credentials, Route};
use crate::engine::client::Engine;
use crate::engine::{
    music_app_playlist, OutputDevice, QueueResult, Repeat, Request, Status, TrackRef,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Search,
    ForYou,
    Charts,
    Recent,
    Playlists,
    Albums,
    Artists,
    Songs,
}

impl Tab {
    pub const ALL: [Tab; 8] = [
        Tab::Search,
        Tab::ForYou,
        Tab::Charts,
        Tab::Recent,
        Tab::Playlists,
        Tab::Albums,
        Tab::Artists,
        Tab::Songs,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Tab::Search => "SEARCH",
            Tab::ForYou => "FOR YOU",
            Tab::Charts => "CHARTS",
            Tab::Recent => "RECENT",
            Tab::Playlists => "PLAYLISTS",
            Tab::Albums => "ALBUMS",
            Tab::Artists => "ARTISTS",
            Tab::Songs => "SONGS",
        }
    }

    fn index(self) -> usize {
        Tab::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    Heading(String),
    Item(Item),
}

/// What the browse list is currently for.
#[derive(Debug, Clone, PartialEq)]
pub enum Purpose {
    Browse,
    /// Choosing a library playlist to add these songs to.
    AddTo(Vec<Item>),
}

#[derive(Debug, Clone)]
pub struct Level {
    pub title: String,
    pub rows: Vec<Row>,
    pub cursor: usize,
    pub scroll: usize,
    /// The album, playlist or artist this level lists.
    pub source: Option<Item>,
    pub purpose: Purpose,
    pub loading: bool,
}

impl Level {
    fn new(title: impl Into<String>, source: Option<Item>) -> Self {
        Self {
            title: title.into(),
            rows: Vec::new(),
            cursor: 0,
            scroll: 0,
            source,
            purpose: Purpose::Browse,
            loading: true,
        }
    }

    pub fn selected(&self) -> Option<&Item> {
        match self.rows.get(self.cursor) {
            Some(Row::Item(i)) => Some(i),
            _ => None,
        }
    }

    /// The songs of this level, and where the selected one sits among them.
    pub fn songs_from_cursor(&self) -> (Vec<Item>, usize) {
        let mut songs = Vec::new();
        let mut start = 0;
        for (i, row) in self.rows.iter().enumerate() {
            if let Row::Item(item) = row {
                if item.kind().is_song() {
                    if i == self.cursor {
                        start = songs.len();
                    }
                    songs.push(item.clone());
                }
            }
        }
        (songs, start)
    }

    fn set_rows(&mut self, rows: Vec<Row>) {
        self.rows = rows;
        self.loading = false;
        self.cursor = self.first_item().unwrap_or(0);
        self.scroll = 0;
    }

    fn first_item(&self) -> Option<usize> {
        self.rows.iter().position(|r| matches!(r, Row::Item(_)))
    }

    /// Move the cursor by `delta` items, skipping headings.
    pub fn step(&mut self, delta: isize) {
        if self.rows.is_empty() {
            return;
        }
        let mut i = self.cursor as isize;
        let mut remaining = delta.unsigned_abs();
        let dir = delta.signum();
        while remaining > 0 {
            let mut j = i + dir;
            while j >= 0
                && (j as usize) < self.rows.len()
                && matches!(self.rows[j as usize], Row::Heading(_))
            {
                j += dir;
            }
            if j < 0 || j as usize >= self.rows.len() {
                break;
            }
            i = j;
            remaining -= 1;
        }
        self.cursor = i as usize;
    }

    pub fn home(&mut self) {
        self.cursor = self.first_item().unwrap_or(0);
    }

    pub fn end(&mut self) {
        self.cursor = self
            .rows
            .iter()
            .rposition(|r| matches!(r, Row::Item(_)))
            .unwrap_or(0);
    }

    /// Keep the cursor inside a window of `height` rows.
    pub fn follow(&mut self, height: usize) {
        if height == 0 {
            return;
        }
        if self.cursor < self.scroll {
            // Show the section heading above the first item too.
            self.scroll = self.cursor.saturating_sub(usize::from(
                self.cursor > 0 && matches!(self.rows.get(self.cursor - 1), Some(Row::Heading(_))),
            ));
        } else if self.cursor >= self.scroll + height {
            self.scroll = self.cursor + 1 - height;
        }
    }
}

pub fn rows_from_sections(sections: Vec<Section>) -> Vec<Row> {
    let headed = sections.len() > 1;
    let mut rows = Vec::new();
    for s in sections {
        if headed {
            rows.push(Row::Heading(s.title));
        }
        rows.extend(s.items.into_iter().map(Row::Item));
    }
    rows
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Info,
    Error,
}

#[derive(Debug, Clone)]
pub struct Notice {
    pub text: String,
    pub severity: Severity,
    pub at: Instant,
}

enum Event {
    Rows {
        seq: u64,
        rows: Vec<Row>,
    },
    Status(Status),
    UpNext(Vec<TrackRef>),
    Notice(String, Severity),
    Busy(Option<String>),
    /// Remember what was queued so now playing can show its quality.
    Queued(Vec<Item>),
    Now(NowArt),
    Output(OutputDevice),
    /// A level opened from now playing: the playing song's album or artist.
    Push {
        seq: u64,
        level: Level,
    },
}

/// The catalog's view of what Music.app is playing.
#[derive(Debug, Clone, Default)]
pub struct NowArt {
    /// `name\u{1}artist\u{1}album` of the track this describes.
    pub key: String,
    /// The catalog (or queued) song it was matched to.
    pub item: Option<Item>,
    /// Encoded artwork, as the CDN served it.
    pub image: Option<Arc<Vec<u8>>>,
}

/// Longest edge of the artwork asked for: enough for a full-height panel
/// drawn in real pixels.
pub const ART_PX: u32 = 1000;

/// The search field.
#[derive(Debug, Clone, Default)]
pub struct Field {
    pub text: String,
    pub editing: bool,
    /// Cursor position in characters.
    pub cursor: usize,
}

impl Field {
    pub fn insert(&mut self, c: char) {
        let byte = self.byte(self.cursor);
        self.text.insert(byte, c);
        self.cursor += 1;
    }

    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            let start = self.byte(self.cursor - 1);
            let end = self.byte(self.cursor);
            self.text.replace_range(start..end, "");
            self.cursor -= 1;
        }
    }

    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.text.chars().count());
    }

    fn byte(&self, chars: usize) -> usize {
        self.text
            .char_indices()
            .nth(chars)
            .map(|(b, _)| b)
            .unwrap_or(self.text.len())
    }
}

/// Everything needed to talk to Apple and to Music.app.
struct Services {
    api: Option<Arc<Mutex<Client>>>,
    api_error: String,
    engine: Arc<Engine>,
}

pub struct Tunes {
    pub cfg: Config,
    pub tab: Tab,
    pub stack: Vec<Level>,
    pub search: Field,
    pub status: Status,
    pub status_at: Option<Instant>,
    pub up_next: Vec<TrackRef>,
    pub notice: Option<Notice>,
    /// A long-running action in progress: "adding 12 songs to your library".
    pub busy: Option<String>,
    /// Items most recently queued, for now-playing's quality badge.
    pub queued: Vec<Item>,
    /// Route requested and not yet confirmed by a status poll.
    pub pending_route: Option<Route>,
    /// Naming a new playlist made from the current list.
    pub prompt: Option<Field>,
    /// Where the last frame drew things, for the mouse.
    pub hits: crate::panels::Hits,
    /// Artwork and catalog match for what is playing.
    pub now: NowArt,
    /// Where the Mac's native output goes.
    pub output: Option<OutputDevice>,
    services: Services,
    tx: Sender<Event>,
    rx: Receiver<Event>,
    seq: Arc<std::sync::atomic::AtomicU64>,
    poller: Option<std::thread::JoinHandle<()>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for Tunes {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(p) = self.poller.take() {
            let _ = p.join();
        }
    }
}

impl Tunes {
    pub fn new(cfg: Config, creds: &Credentials) -> Self {
        let (api, api_error) = match Client::new(creds, &cfg.catalog.storefront) {
            Ok(c) => (Some(Arc::new(Mutex::new(c))), String::new()),
            Err(e) => (None, format!("{e:#}")),
        };
        let engine = Arc::new(Engine::new(&cfg.engine));
        let (tx, rx) = unbounded();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let poller = {
            let engine = Arc::clone(&engine);
            let tx = tx.clone();
            let stop = Arc::clone(&stop);
            Some(std::thread::spawn(move || poll_loop(engine, tx, stop)))
        };
        let mut t = Self {
            cfg,
            tab: Tab::Search,
            stack: vec![Level {
                loading: false,
                ..Level::new("Search", None)
            }],
            search: Field::default(),
            status: Status::default(),
            status_at: None,
            up_next: Vec::new(),
            notice: None,
            busy: None,
            queued: Vec::new(),
            pending_route: None,
            prompt: None,
            hits: Default::default(),
            now: NowArt::default(),
            output: None,
            services: Services {
                api,
                api_error,
                engine,
            },
            tx,
            rx,
            seq: Arc::default(),
            poller,
            stop,
        };
        if !t.services.api_error.is_empty() {
            let e = t.services.api_error.clone();
            t.note(e, Severity::Error);
        }
        t
    }

    pub fn level(&self) -> &Level {
        self.stack.last().expect("the stack always has a root")
    }

    pub fn level_mut(&mut self) -> &mut Level {
        self.stack.last_mut().expect("the stack always has a root")
    }

    pub fn breadcrumb(&self) -> String {
        let mut parts: Vec<&str> = self.stack.iter().map(|l| l.title.as_str()).collect();
        if self.tab == Tab::Search && !self.search.text.is_empty() && parts.len() == 1 {
            return format!("Search: {}", self.search.text);
        }
        parts.dedup();
        parts.join(" \u{203a} ")
    }

    pub fn note(&mut self, text: impl Into<String>, severity: Severity) {
        let text = text.into();
        match severity {
            Severity::Error => tracing::warn!(target: "startunes", "{text}"),
            Severity::Info => tracing::info!(target: "startunes", "{text}"),
        }
        self.notice = Some(Notice {
            text,
            severity,
            at: Instant::now(),
        });
    }

    /// The route Music.app is actually on, or the one just asked for.
    pub fn route(&self) -> Route {
        self.pending_route
            .or_else(|| self.status.route(&self.cfg.airplay.name))
            .unwrap_or(self.cfg.engine.route)
    }

    /// The best quality Apple offers for what is playing, if it was queued
    /// from here.
    pub fn now_quality(&self) -> Option<&'static str> {
        self.now_item().and_then(Item::quality)
    }

    /// The catalog song behind what is playing: the one queued from here,
    /// or the one matched by name.
    pub fn now_item(&self) -> Option<&Item> {
        let t = self.status.track.as_ref()?;
        self.queued
            .iter()
            .find(|i| i.name == t.name && i.artist == t.artist && !i.audio_traits.is_empty())
            .or_else(|| {
                (self.now.key == now_key(&self.status))
                    .then_some(self.now.item.as_ref())
                    .flatten()
            })
    }

    /// Artwork for what is playing, once it has arrived.
    pub fn now_image(&self) -> Option<&Arc<Vec<u8>>> {
        (self.now.key == now_key(&self.status))
            .then_some(self.now.image.as_ref())
            .flatten()
    }

    /// Look up the playing track in the catalog when it changes.
    fn follow_now(&mut self) {
        let key = now_key(&self.status);
        if key == self.now.key {
            return;
        }
        self.now = NowArt {
            key: key.clone(),
            ..NowArt::default()
        };
        let Some(track) = self.status.track.clone() else {
            return;
        };
        let Ok(api) = self.api() else { return };
        let queued = self
            .queued
            .iter()
            .find(|i| i.name == track.name && i.artist == track.artist)
            .cloned();
        let tx = self.tx.clone();
        let engine = Arc::clone(&self.services.engine);
        std::thread::spawn(move || {
            // The output can change with the track (a DAC switching rate),
            // and asking costs a second on the Mac, so once per track.
            if let Ok(o) = engine.call_as::<OutputDevice>(Request::Output) {
                let _ = tx.send(Event::Output(o));
            }
            let item = match queued.filter(|q| q.artwork.is_some()) {
                Some(q) => Some(q),
                None => api
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .match_song(&track.name, &track.artist, &track.album)
                    .ok()
                    .flatten(),
            };
            let image = item
                .as_ref()
                .and_then(|i| i.artwork_url(ART_PX))
                .and_then(|url| {
                    api.lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .image(&url)
                        .ok()
                        .map(Arc::new)
                });
            let _ = tx.send(Event::Now(NowArt { key, item, image }));
        });
    }

    /// Apply everything the background threads have reported. Call once per
    /// frame; returns whether anything changed.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok(ev) = self.rx.try_recv() {
            changed = true;
            match ev {
                Event::Rows { seq, rows } => {
                    if seq == self.seq.load(std::sync::atomic::Ordering::Relaxed) {
                        self.level_mut().set_rows(rows);
                    }
                }
                Event::Status(s) => {
                    if self
                        .pending_route
                        .is_some_and(|r| Some(r) == s.route(&self.cfg.airplay.name))
                    {
                        self.pending_route = None;
                    }
                    self.status = s;
                    self.status_at = Some(Instant::now());
                }
                Event::UpNext(u) => self.up_next = u,
                Event::Notice(text, sev) => self.note(text, sev),
                Event::Busy(b) => {
                    if let Some(what) = &b {
                        tracing::info!(target: "startunes", "{what}");
                    }
                    self.busy = b;
                }
                Event::Queued(items) => self.queued = items,
                Event::Now(now) => {
                    if now.key == self.now.key {
                        self.now = now;
                    }
                }
                Event::Output(o) => self.output = Some(o),
                Event::Push { seq, mut level } => {
                    if seq == self.seq.load(std::sync::atomic::Ordering::Relaxed) {
                        level.loading = false;
                        level.cursor = level.first_item().unwrap_or(0);
                        self.stack.push(level);
                    }
                }
            }
        }
        if self.status.running {
            self.follow_now();
        }
        if self
            .notice
            .as_ref()
            .is_some_and(|n| n.at.elapsed() > Duration::from_secs(8))
        {
            self.notice = None;
            changed = true;
        }
        changed
    }

    /// The playback position, advanced between polls while playing.
    pub fn position(&self) -> f64 {
        let base = self.status.position;
        match self.status_at {
            Some(at) if self.status.playing() => {
                let d = self.status.track.as_ref().map_or(f64::MAX, |t| t.duration);
                (base + at.elapsed().as_secs_f64()).min(d)
            }
            _ => base,
        }
    }

    // ---- navigation ------------------------------------------------------

    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    }

    fn api(&self) -> Result<Arc<Mutex<Client>>> {
        self.services
            .api
            .clone()
            .ok_or_else(|| anyhow!("{}", self.services.api_error))
    }

    /// Fetch rows for the top level on a background thread.
    fn load<F>(&mut self, fetch: F)
    where
        F: FnOnce(&mut Client) -> Result<Vec<Row>> + Send + 'static,
    {
        let seq = self.next_seq();
        self.level_mut().loading = true;
        let api = match self.api() {
            Ok(a) => a,
            Err(e) => {
                self.level_mut().loading = false;
                self.note(format!("{e:#}"), Severity::Error);
                return;
            }
        };
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = {
                let mut client = api.lock().unwrap_or_else(|p| p.into_inner());
                fetch(&mut client)
            };
            match result {
                Ok(rows) => {
                    let _ = tx.send(Event::Rows { seq, rows });
                }
                Err(e) => {
                    let _ = tx.send(Event::Rows {
                        seq,
                        rows: Vec::new(),
                    });
                    let _ = tx.send(Event::Notice(format!("{e:#}"), Severity::Error));
                }
            }
        });
    }

    pub fn set_tab(&mut self, tab: Tab) {
        self.tab = tab;
        self.stack.truncate(1);
        let root = &mut self.stack[0];
        *root = Level::new(tab.label().to_lowercase(), None);
        root.title = title_case(tab.label());
        match tab {
            Tab::Search => {
                if self.search.text.is_empty() {
                    self.level_mut().loading = false;
                    self.search.editing = true;
                } else {
                    self.run_search();
                }
            }
            Tab::ForYou => self.load(|c| c.recommendations().map(rows_from_sections)),
            Tab::Charts => self.load(|c| c.charts().map(rows_from_sections)),
            Tab::Recent => self.load(|c| c.recently_played().map(rows_from_sections)),
            Tab::Playlists => {
                self.load(|c| Ok(c.library_playlists()?.into_iter().map(Row::Item).collect()))
            }
            Tab::Albums => self.load(|c| {
                let mut a = c.library_albums()?;
                a.sort_by(|x, y| {
                    x.artist
                        .to_lowercase()
                        .cmp(&y.artist.to_lowercase())
                        .then(x.year.cmp(&y.year))
                });
                Ok(a.into_iter().map(Row::Item).collect())
            }),
            Tab::Artists => self.load(|c| {
                let mut a = c.library_artists()?;
                a.sort_by_key(|x| x.name.to_lowercase());
                Ok(a.into_iter().map(Row::Item).collect())
            }),
            Tab::Songs => {
                self.load(|c| Ok(c.library_songs()?.into_iter().map(Row::Item).collect()))
            }
        }
    }

    pub fn cycle_tab(&mut self, delta: isize) {
        let n = Tab::ALL.len() as isize;
        let i = (self.tab.index() as isize + delta).rem_euclid(n) as usize;
        self.set_tab(Tab::ALL[i]);
    }

    pub fn run_search(&mut self) {
        let term = self.search.text.trim().to_string();
        self.search.editing = false;
        if term.is_empty() {
            return;
        }
        self.tab = Tab::Search;
        self.stack.truncate(1);
        self.stack[0] = Level::new("Search", None);
        let limit = self.cfg.catalog.search_limit;
        self.load(move |c| c.search(&term, limit).map(rows_from_sections));
    }

    /// Open the selected album, playlist or artist.
    pub fn open(&mut self) {
        let Some(item) = self.level().selected().cloned() else {
            return;
        };
        if let Purpose::AddTo(songs) = self.level().purpose.clone() {
            self.stack.pop();
            self.add_songs_to_playlist(item, songs);
            return;
        }
        if !item.kind().is_container() {
            self.play_selected();
            return;
        }
        let title = item.name.clone();
        self.stack.push(Level::new(title, Some(item.clone())));
        let engine = Arc::clone(&self.services.engine);
        self.load(move |c| {
            let listed = children_rows(c, &item);
            // Apple's API will not list some of the listener's playlists
            // (smart ones, Purchased, ones holding uploads) and calls empty
            // ones missing; Music.app has them all.
            match (&listed, music_app_playlist(&item)) {
                (Ok(rows), Some(_)) if !rows.is_empty() => listed,
                (_, Some(name)) => {
                    let tracks: Vec<TrackRef> = engine.call_as(Request::PlaylistTracks {
                        name: name.to_string(),
                    })?;
                    if tracks.is_empty() {
                        return listed;
                    }
                    Ok(tracks
                        .into_iter()
                        .map(|t| {
                            Row::Item(Item {
                                kind: Some(Kind::LibrarySong),
                                name: t.name,
                                artist: t.artist,
                                album: t.album,
                                duration_ms: t.duration_ms,
                                ..Item::default()
                            })
                        })
                        .collect())
                }
                _ => listed,
            }
        });
    }

    /// Go deeper than Enter does: a song opens its album; anything else
    /// opens as it would.
    pub fn open_context(&mut self) {
        match self.level().selected().cloned() {
            Some(item) if item.kind().is_song() && self.level().purpose == Purpose::Browse => {
                self.open_song_parent(item, false)
            }
            _ => self.open(),
        }
    }

    /// Open the album (or, with `artist`, the artist) of what is playing.
    pub fn open_now(&mut self, artist: bool) {
        match self.now_item().cloned() {
            Some(item) => self.open_song_parent(item, artist),
            None => self.note("Apple Music has not placed this track yet", Severity::Info),
        }
    }

    fn open_song_parent(&mut self, song: Item, artist: bool) {
        let api = match self.api() {
            Ok(a) => a,
            Err(e) => return self.note(format!("{e:#}"), Severity::Error),
        };
        let seq = self.next_seq();
        let tx = self.tx.clone();
        self.busy = Some(format!(
            "opening {} of {}",
            if artist { "the artist" } else { "the album" },
            song.name
        ));
        std::thread::spawn(move || {
            let r = (|| -> Result<Level> {
                let mut c = api.lock().unwrap_or_else(|p| p.into_inner());
                let (album, art) = c.song_context(&song)?;
                let parent = if artist { art } else { album }.ok_or_else(|| {
                    anyhow!(
                        "Apple Music lists no {} for {}",
                        if artist { "artist" } else { "album" },
                        song.name
                    )
                })?;
                let rows = children_rows(&mut c, &parent)?;
                let mut level = Level::new(parent.name.clone(), Some(parent));
                level.rows = rows;
                Ok(level)
            })();
            let _ = tx.send(Event::Busy(None));
            match r {
                Ok(level) => {
                    let _ = tx.send(Event::Push { seq, level });
                }
                Err(e) => {
                    let _ = tx.send(Event::Notice(format!("{e:#}"), Severity::Error));
                }
            }
        });
    }

    pub fn back(&mut self) -> bool {
        if self.stack.len() > 1 {
            self.stack.pop();
            // Results for the level just left must not land on this one.
            self.next_seq();
            true
        } else {
            false
        }
    }

    // ---- playback --------------------------------------------------------

    fn engine_call(&self, req: Request) {
        let engine = Arc::clone(&self.services.engine);
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            if let Err(e) = engine.call(req) {
                let _ = tx.send(Event::Notice(format!("{e:#}"), Severity::Error));
            }
            if let Ok(s) = engine.call_as::<Status>(Request::Status) {
                let _ = tx.send(Event::Status(s));
            }
        });
    }

    /// Pause Music.app and wait for it to answer. For the moment before the
    /// Mac's speakers are given back, when an async pause could lose the race.
    pub fn pause_now(&mut self) {
        if let Err(e) = self.services.engine.call(Request::Pause) {
            tracing::warn!("Music.app pause: {e:#}");
        }
    }

    pub fn control(&mut self, req: Request) {
        // Show the effect at once; the next poll confirms it.
        match &req {
            Request::PlayPause => {
                self.status.position = self.position();
                self.status_at = Some(Instant::now());
                self.status.state = if self.status.playing() {
                    "paused"
                } else {
                    "playing"
                }
                .into();
            }
            Request::Volume { percent } => self.status.volume = *percent,
            Request::Shuffle { on } => self.status.shuffle = *on,
            Request::Repeat { mode } => self.status.repeat = *mode,
            Request::Seek { seconds } => {
                self.status.position = *seconds;
                self.status_at = Some(Instant::now());
            }
            _ => {}
        }
        self.engine_call(req);
    }

    pub fn seek_by(&mut self, delta: f64) {
        let d = self.status.track.as_ref().map_or(0.0, |t| t.duration);
        let to = (self.position() + delta).clamp(0.0, d.max(0.0));
        self.control(Request::Seek { seconds: to });
    }

    pub fn volume_by(&mut self, delta: i16) {
        let v = (self.status.volume as i16 + delta).clamp(0, 100) as u8;
        self.control(Request::Volume { percent: v });
    }

    pub fn toggle_shuffle(&mut self) {
        let on = !self.status.shuffle;
        self.control(Request::Shuffle { on });
    }

    pub fn cycle_repeat(&mut self) {
        let mode: Repeat = self.status.repeat.next();
        self.control(Request::Repeat { mode });
    }

    pub fn set_route(&mut self, route: Route) {
        self.pending_route = Some(route);
        let receiver = self.cfg.airplay.name.clone();
        self.note(
            match route {
                Route::Native => "Music.app → this Mac's output (native lossless)".to_string(),
                Route::Airplay => format!("Music.app → AirPlay \"{receiver}\" → STAR/AMP"),
                Route::Stream => "Music.app → BlackHole → SSH → STAR/AMP (lossless)".to_string(),
            },
            Severity::Info,
        );
        self.engine_call(Request::Route { route, receiver });
    }

    /// Enter on a song: play it with the rest of its list after it. On a
    /// container, play the whole thing.
    pub fn play_selected(&mut self) {
        let level = self.level().clone();
        let Some(item) = level.selected().cloned() else {
            return;
        };
        if item.kind().is_song() {
            let (songs, start) = level.songs_from_cursor();
            self.play(songs, start, level.source.clone());
        } else if item.kind().is_container() {
            self.play_container(item);
        } else {
            self.note("stations play in Music.app only", Severity::Info);
        }
    }

    fn play_container(&mut self, item: Item) {
        let api = match self.api() {
            Ok(a) => a,
            Err(e) => return self.note(format!("{e:#}"), Severity::Error),
        };
        let engine = Arc::clone(&self.services.engine);
        let tx = self.tx.clone();
        let cfg = self.cfg.clone();
        let _ = tx.send(Event::Busy(Some(format!("loading {}", item.name))));
        std::thread::spawn(move || {
            let r = (|| -> Result<()> {
                if let Some(name) = music_app_playlist(&item) {
                    // The listener's own playlist already exists in Music.app.
                    engine.call(Request::PlayPlaylist {
                        name: name.to_string(),
                        start: 0,
                    })?;
                    return Ok(());
                }
                let songs = api
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .children(&item)?;
                let songs: Vec<Item> = songs.into_iter().filter(|s| s.kind().is_song()).collect();
                play_songs(&api, &engine, &tx, &cfg, songs, 0, Some(item.clone()))
            })();
            let _ = tx.send(Event::Busy(None));
            if let Err(e) = r {
                let _ = tx.send(Event::Notice(format!("{e:#}"), Severity::Error));
            }
        });
    }

    pub fn play(&mut self, songs: Vec<Item>, start: usize, context: Option<Item>) {
        if songs.is_empty() {
            return;
        }
        // A track of one of the listener's own playlists plays in place.
        if let Some(name) = context.as_ref().and_then(music_app_playlist) {
            self.queued = songs.clone();
            self.engine_call(Request::PlayPlaylist {
                name: name.to_string(),
                start,
            });
            return;
        }
        let api = match self.api() {
            Ok(a) => a,
            Err(e) => return self.note(format!("{e:#}"), Severity::Error),
        };
        let engine = Arc::clone(&self.services.engine);
        let tx = self.tx.clone();
        let cfg = self.cfg.clone();
        std::thread::spawn(move || {
            let r = play_songs(&api, &engine, &tx, &cfg, songs, start, context);
            let _ = tx.send(Event::Busy(None));
            if let Err(e) = r {
                let _ = tx.send(Event::Notice(format!("{e:#}"), Severity::Error));
            }
        });
    }

    // ---- managing --------------------------------------------------------

    fn api_job<F>(&mut self, busy: String, job: F)
    where
        F: FnOnce(&mut Client) -> Result<String> + Send + 'static,
    {
        let api = match self.api() {
            Ok(a) => a,
            Err(e) => return self.note(format!("{e:#}"), Severity::Error),
        };
        self.busy = Some(busy);
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = job(&mut api.lock().unwrap_or_else(|p| p.into_inner()));
            let _ = tx.send(Event::Busy(None));
            let _ = tx.send(match r {
                Ok(msg) => Event::Notice(msg, Severity::Info),
                Err(e) => Event::Notice(format!("{e:#}"), Severity::Error),
            });
        });
    }

    pub fn add_selected_to_library(&mut self) {
        let Some(item) = self.level().selected().cloned() else {
            return;
        };
        if item.catalog_ref().is_none() {
            return self.note("already in your library", Severity::Info);
        }
        let name = item.name.clone();
        self.api_job(format!("adding {name}"), move |c| {
            c.add_to_library(std::slice::from_ref(&item))?;
            Ok(format!("added {name} to your library"))
        });
    }

    pub fn rate_selected(&mut self, rating: Rating) {
        let Some(item) = self.level().selected().cloned() else {
            return;
        };
        let name = item.name.clone();
        self.api_job(format!("rating {name}"), move |c| {
            c.rate(&item, rating)?;
            Ok(match rating {
                Rating::Love => format!("loved {name}"),
                Rating::Dislike => format!("suggesting less like {name}"),
                Rating::Clear => format!("cleared rating for {name}"),
            })
        });
    }

    /// Open the playlist chooser for the selected song (or a whole album's
    /// or playlist's songs).
    pub fn choose_playlist_for_selected(&mut self) {
        let level = self.level().clone();
        let Some(item) = level.selected().cloned() else {
            return;
        };
        let songs: Vec<Item> = if item.kind().is_song() {
            vec![item.clone()]
        } else if item.kind().is_container()
            && item.kind() != Kind::Artist
            && item.kind() != Kind::LibraryArtist
        {
            // Resolved when the playlist is chosen.
            vec![item.clone()]
        } else {
            return self.note("choose a song, album or playlist to add", Severity::Info);
        };
        let mut l = Level::new(format!("Add “{}” to…", item.name), None);
        l.purpose = Purpose::AddTo(songs);
        self.stack.push(l);
        self.load(|c| {
            let mut rows = vec![Row::Heading("Your playlists".into())];
            rows.extend(c.library_playlists()?.into_iter().map(Row::Item));
            Ok(rows)
        });
    }

    fn add_songs_to_playlist(&mut self, playlist: Item, items: Vec<Item>) {
        let name = playlist.name.clone();
        self.api_job(format!("adding to {name}"), move |c| {
            let mut songs = Vec::new();
            for i in items {
                if i.kind().is_song() {
                    songs.push(i);
                } else {
                    songs.extend(c.children(&i)?.into_iter().filter(|s| s.kind().is_song()));
                }
            }
            let n = songs.len();
            c.add_to_playlist(&playlist, &songs)?;
            Ok(format!(
                "added {n} song{} to {name}",
                if n == 1 { "" } else { "s" }
            ))
        });
    }

    /// Make a new library playlist from the songs of the current level.
    pub fn save_level_as_playlist(&mut self, name: String) {
        let (songs, _) = self.level().songs_from_cursor();
        if songs.is_empty() {
            return self.note("nothing here to save", Severity::Info);
        }
        self.api_job(format!("creating {name}"), move |c| {
            let n = songs.len();
            c.create_playlist(&name, "Made in STAR/TUNES", &songs)?;
            Ok(format!("created {name} with {n} songs"))
        });
    }

    pub fn refresh(&mut self) {
        if self.stack.len() == 1 {
            self.set_tab(self.tab);
        } else if let Some(source) = self.level().source.clone() {
            self.stack.pop();
            self.stack
                .push(Level::new(source.name.clone(), Some(source.clone())));
            self.load(move |c| children_rows(c, &source));
        }
    }
}

/// The identity of a playing track, for noticing that it changed.
fn now_key(status: &Status) -> String {
    status
        .track
        .as_ref()
        .map(|t| format!("{}\u{1}{}\u{1}{}", t.name, t.artist, t.album))
        .unwrap_or_default()
}

/// What opening `item` lists: an artist is a page of sections, anything
/// else its contents.
fn children_rows(c: &mut Client, item: &Item) -> Result<Vec<Row>> {
    if matches!(item.kind(), Kind::Artist | Kind::LibraryArtist) {
        return c.artist_page(item).map(rows_from_sections);
    }
    Ok(c.children(item)?.into_iter().map(Row::Item).collect())
}

/// Catalog songs reach Music.app through the library: add them, wait for
/// Music.app to see them, then queue.
fn play_songs(
    api: &Arc<Mutex<Client>>,
    engine: &Arc<Engine>,
    tx: &Sender<Event>,
    cfg: &Config,
    songs: Vec<Item>,
    start: usize,
    _context: Option<Item>,
) -> Result<()> {
    let refs: Vec<TrackRef> = songs.iter().map(TrackRef::from).collect();
    let _ = tx.send(Event::Queued(songs.clone()));

    let present: Vec<bool> = engine.call_as(Request::Resolve {
        tracks: refs.clone(),
    })?;
    let missing: Vec<Item> = songs
        .iter()
        .zip(&present)
        .filter(|(_, p)| !**p)
        .map(|(s, _)| s.clone())
        .collect();

    if !missing.is_empty() {
        if !cfg.catalog.add_to_library_on_play {
            anyhow::bail!(
                "{} song(s) are not in your library; Music.app plays only library items (enable catalog.add_to_library_on_play)",
                missing.len()
            );
        }
        let _ = tx.send(Event::Busy(Some(format!(
            "adding {} song{} to your library",
            missing.len(),
            if missing.len() == 1 { "" } else { "s" }
        ))));
        api.lock()
            .unwrap_or_else(|p| p.into_inner())
            .add_to_library(&missing)?;

        // Wait for the start track (at least) to sync into Music.app.
        let _ = tx.send(Event::Busy(Some("waiting for Music.app to sync".into())));
        let deadline = Instant::now() + Duration::from_secs(cfg.catalog.sync_wait_secs);
        let want = refs[start.min(refs.len() - 1)].clone();
        loop {
            let ok: Vec<bool> = engine.call_as(Request::Resolve {
                tracks: vec![want.clone()],
            })?;
            if ok.first().copied().unwrap_or(false) {
                break;
            }
            if Instant::now() > deadline {
                anyhow::bail!(
                    "“{}” was added to your library but has not appeared in Music.app yet; check that Sync Library is on",
                    want.name
                );
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    }

    let _ = tx.send(Event::Busy(Some(format!("queueing {} songs", refs.len()))));
    let result: QueueResult = engine.call_as(Request::Queue {
        tracks: refs,
        start,
    })?;
    if !result.missing.is_empty() {
        let _ = tx.send(Event::Notice(
            format!(
                "{} of {} songs are not in Music.app yet and were left out",
                result.missing.len(),
                songs.len()
            ),
            Severity::Info,
        ));
    }
    if let Ok(s) = engine.call_as::<Status>(Request::Status) {
        let _ = tx.send(Event::Status(s));
    }
    Ok(())
}

fn poll_loop(engine: Arc<Engine>, tx: Sender<Event>, stop: Arc<std::sync::atomic::AtomicBool>) {
    let mut tick = 0u64;
    let mut failures = 0u32;
    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
        match engine.call_as::<Status>(Request::Status) {
            Ok(s) => {
                failures = 0;
                if tx.send(Event::Status(s)).is_err() {
                    return;
                }
            }
            Err(e) => {
                failures += 1;
                if failures == 1 || failures.is_multiple_of(30) {
                    let _ = tx.send(Event::Notice(format!("Music.app: {e:#}"), Severity::Error));
                }
            }
        }
        if tick.is_multiple_of(5) && failures == 0 {
            if let Ok(u) = engine.call_as::<Vec<TrackRef>>(Request::UpNext { limit: 20 }) {
                let _ = tx.send(Event::UpNext(u));
            }
        }
        tick += 1;
        // Back off while the helper is unreachable.
        let wait = if failures > 0 { 5_000 } else { 1_000 };
        let mut slept = 0;
        while slept < wait && !stop.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
            slept += 100;
        }
    }
}

fn title_case(s: &str) -> String {
    s.split(' ')
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + &c.as_str().to_lowercase(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(name: &str) -> Item {
        Item {
            id: name.into(),
            kind: Some(Kind::Song),
            name: name.into(),
            ..Item::default()
        }
    }

    fn album(name: &str) -> Item {
        Item {
            kind: Some(Kind::Album),
            ..song(name)
        }
    }

    fn level(rows: Vec<Row>) -> Level {
        let mut l = Level::new("t", None);
        l.set_rows(rows);
        l
    }

    #[test]
    fn cursor_skips_headings_and_stops_at_ends() {
        let mut l = level(rows_from_sections(vec![
            Section {
                title: "Songs".into(),
                items: vec![song("a"), song("b")],
            },
            Section {
                title: "Albums".into(),
                items: vec![album("c")],
            },
        ]));
        assert_eq!(l.cursor, 1, "starts on the first item, under its heading");
        l.step(1);
        assert_eq!(l.selected().unwrap().name, "b");
        l.step(1);
        assert_eq!(l.selected().unwrap().name, "c", "skips the Albums heading");
        l.step(5);
        assert_eq!(l.selected().unwrap().name, "c");
        l.step(-10);
        assert_eq!(l.selected().unwrap().name, "a");
        l.end();
        assert_eq!(l.selected().unwrap().name, "c");
        l.home();
        assert_eq!(l.selected().unwrap().name, "a");
    }

    #[test]
    fn a_single_section_has_no_heading() {
        let rows = rows_from_sections(vec![Section {
            title: "x".into(),
            items: vec![song("a")],
        }]);
        assert_eq!(rows, vec![Row::Item(song("a"))]);
    }

    #[test]
    fn playing_a_song_queues_its_list_from_there() {
        let mut l = level(vec![
            Row::Heading("Songs".into()),
            Row::Item(song("a")),
            Row::Item(album("x")),
            Row::Item(song("b")),
            Row::Item(song("c")),
        ]);
        l.step(2);
        assert_eq!(l.selected().unwrap().name, "b");
        let (songs, start) = l.songs_from_cursor();
        let names: Vec<_> = songs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["a", "b", "c"]);
        assert_eq!(start, 1);
    }

    #[test]
    fn follow_keeps_the_cursor_and_its_heading_visible() {
        let mut l = level(rows_from_sections(vec![
            Section {
                title: "A".into(),
                items: (0..10).map(|i| song(&i.to_string())).collect(),
            },
            Section {
                title: "B".into(),
                items: vec![song("x")],
            },
        ]));
        l.end();
        l.follow(4);
        assert_eq!(l.scroll, l.cursor + 1 - 4);
        l.home();
        l.follow(4);
        assert_eq!(l.scroll, 0, "the first heading scrolls back into view");
    }

    #[test]
    fn search_field_edits_by_character() {
        let mut f = Field::default();
        for c in "Motörhead".chars() {
            f.insert(c);
        }
        f.backspace();
        f.backspace();
        assert_eq!(f.text, "Motörhe");
        f.cursor = 4;
        f.backspace();
        assert_eq!(f.text, "Motrhe");
    }

    #[test]
    fn titles() {
        assert_eq!(title_case("FOR YOU"), "For You");
    }
}
