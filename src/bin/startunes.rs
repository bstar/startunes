//! `startunes`: Apple Music for STAR/AMP.

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};

use startunes::api::Client;
use startunes::config::{Config, Credentials, Route, PATHS};
use startunes::engine::client::Engine;
use startunes::engine::{Device, Request, Status};

#[derive(Parser)]
#[command(name = "startunes", version, about = "Apple Music for STAR/AMP")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Record the MusicKit key from the Apple Developer portal.
    Setup {
        /// Ten-character team identifier.
        #[arg(long)]
        team_id: String,
        /// Ten-character MusicKit key identifier.
        #[arg(long)]
        key_id: String,
        /// The AuthKey_XXXXXXXXXX.p8 file.
        #[arg(long)]
        key_file: PathBuf,
    },
    /// Sign in to Apple Music in a browser and save the Music User Token.
    Login {
        /// Print the URL instead of opening a browser.
        #[arg(long)]
        no_browser: bool,
    },
    /// Check the key, the token, the Music.app helper and the receiver.
    Doctor,
    /// Search the catalog and library.
    Search { term: Vec<String> },
    /// What Music.app is playing.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Control Music.app.
    Ctl {
        #[command(subcommand)]
        action: Ctl,
    },
    /// Send Music.app's sound to the Mac's own output or to STAR/AMP.
    Route { route: RouteArg },
    /// The outputs Music.app can see.
    Devices,
    /// The Mac end: answer engine requests on stdin/stdout.
    Helper {
        #[arg(long)]
        stdio: bool,
        /// Ask macOS for permission to control Music.app, then exit.
        #[arg(long)]
        authorize: bool,
    },
    /// Run the STAR/TUNES AirPlay receiver.
    Airplay {
        /// Write the audio as an endless WAV stream to this file, FIFO, or `-`.
        #[arg(long)]
        wav: Option<String>,
    },
    /// Try opening every library playlist the way playing one does, and
    /// report the ones Apple refuses.
    #[command(hide = true)]
    ProbePlaylists,
    /// Match what Music.app is playing in the catalog and fetch its cover,
    /// the way the album panel does.
    #[command(hide = true)]
    NowArt,
    /// The Mac end of the stream route: BlackHole's sound, framed, on stdout.
    Capture,
    /// The Apple Music panels on their own, without STAR/AMP.
    Tui {
        /// A STAR/CORE theme id.
        #[arg(long)]
        theme: Option<String>,
    },
}

#[derive(Subcommand)]
enum Ctl {
    Play,
    Pause,
    Toggle,
    Stop,
    Next,
    Previous,
    Seek { seconds: f64 },
    Volume { percent: u8 },
    Shuffle { on: OnOff },
    Playlist { name: String },
}

#[derive(Clone, Copy, ValueEnum)]
enum OnOff {
    On,
    Off,
}

#[derive(Clone, Copy, ValueEnum)]
enum RouteArg {
    Airplay,
    Stream,
}

fn main() {
    if let Err(e) = run() {
        eprintln!("startunes: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Setup {
            team_id,
            key_id,
            key_file,
        } => setup(team_id, key_id, key_file),
        Cmd::Login { no_browser } => login(no_browser),
        Cmd::Doctor => doctor(),
        Cmd::Search { term } => search(&term.join(" ")),
        Cmd::Status { json } => status(json),
        Cmd::Ctl { action } => ctl(action),
        Cmd::Route { route } => {
            let cfg = Config::load()?;
            let route = match route {
                RouteArg::Airplay => Route::Airplay,
                RouteArg::Stream => Route::Stream,
            };
            let engine = Engine::new(&cfg.engine);
            let outputs: Vec<String> = engine.call_as(Request::Route {
                route,
                receiver: cfg.airplay.name.clone(),
            })?;
            println!("Music.app now plays to: {}", outputs.join(", "));
            Ok(())
        }
        Cmd::Devices => {
            let cfg = Config::load()?;
            let devices: Vec<Device> = Engine::new(&cfg.engine).call_as(Request::Devices)?;
            for d in devices {
                println!(
                    "{} {:<32} {:<16} {}",
                    if d.selected { "*" } else { " " },
                    d.name,
                    d.kind,
                    if d.available { "" } else { "(unavailable)" }
                );
            }
            Ok(())
        }
        Cmd::Helper { stdio, authorize } => {
            if authorize {
                let s = startunes::engine::music_app::execute(&Request::Status)?;
                println!("Music.app answered: {s}");
                return Ok(());
            }
            if !stdio {
                bail!("the helper speaks only --stdio; it is started by the other end over SSH");
            }
            startunes::engine::server::log(&format!(
                "helper {} started",
                env!("CARGO_PKG_VERSION")
            ));
            let stdin = std::io::stdin();
            startunes::engine::server::serve(
                stdin.lock(),
                std::io::stdout(),
                startunes::engine::music_app::execute,
            )
        }
        Cmd::Airplay { wav } => airplay(wav),
        Cmd::NowArt => {
            let cfg = Config::load()?;
            let s: startunes::engine::Status = Engine::new(&cfg.engine).call_as(Request::Status)?;
            let t = s.track.context("nothing playing")?;
            println!("playing: {} / {} / {}", t.name, t.artist, t.album);
            let mut client = Client::new(&Credentials::load()?, &cfg.catalog.storefront)?;
            let item = client.match_song(&t.name, &t.artist, &t.album)?;
            let Some(item) = item else {
                bail!("no catalog match")
            };
            println!(
                "match: {} / {} / {} ({})",
                item.name, item.artist, item.album, item.year
            );
            let url = item.artwork_url(600).context("match has no artwork")?;
            println!("art: {url}");
            println!("image: {} bytes", client.image(&url)?.len());
            Ok(())
        }
        Cmd::ProbePlaylists => {
            let cfg = Config::load()?;
            let mut client = Client::new(&Credentials::load()?, &cfg.catalog.storefront)?;
            let lists = client.library_playlists()?;
            println!("{} library playlists", lists.len());
            for p in lists {
                match client.children(&p) {
                    Ok(songs) => println!("  ok   {:>4} songs  {} ({})", songs.len(), p.name, p.id),
                    Err(e) => println!("  FAIL {} ({}): {e:#}", p.name, p.id),
                }
            }
            Ok(())
        }
        Cmd::Capture => {
            startunes::engine::server::log(&format!(
                "capture {} started",
                env!("CARGO_PKG_VERSION")
            ));
            startunes::capture::relay()
        }
        Cmd::Tui { theme } => tui::run(theme),
    }
}

fn setup(team_id: String, key_id: String, key_file: PathBuf) -> Result<()> {
    let key_file = std::fs::canonicalize(&key_file)
        .with_context(|| format!("finding {}", key_file.display()))?;
    // Fail now rather than at first use.
    startunes::token::DeveloperToken::from_file(&key_file, &team_id, &key_id)?;
    let mut creds = Credentials::load()?;
    creds.team_id = team_id;
    creds.key_id = key_id;
    creds.key_file = key_file;
    creds.save()?;
    println!(
        "Saved to {}. Next: startunes login",
        PATHS.credentials_file()?.display()
    );
    Ok(())
}

fn login(no_browser: bool) -> Result<()> {
    let mut creds = Credentials::load()?;
    let mut client = Client::new(&creds, "")?;
    let login = startunes::login::Login::new(&client.developer_token())?;
    let url = login.url()?;
    if no_browser || !startunes::login::open_browser(&url) {
        println!("Open this in a browser on this machine:\n  {url}");
    } else {
        println!("Signing in through your browser ({url})");
    }
    let token = login.wait(Duration::from_secs(600))?;
    creds.music_user_token = token;
    creds.save()?;
    let mut client = Client::new(&creds, "")?;
    let sf = client.resolve_storefront()?.to_string();
    println!("Signed in. Storefront: {sf}");
    Ok(())
}

fn doctor() -> Result<()> {
    let cfg = Config::load()?;
    let creds = Credentials::load()?;
    let mut ok = true;
    let mut check = |name: &str, r: Result<String>| match r {
        Ok(detail) => println!("  ok    {name}: {detail}"),
        Err(e) => {
            ok = false;
            println!("  FAIL  {name}: {e:#}");
        }
    };
    println!("STAR/TUNES {}", env!("CARGO_PKG_VERSION"));
    let client = Client::new(&creds, &cfg.catalog.storefront);
    check(
        "MusicKit key",
        client
            .as_ref()
            .map(|_| format!("team {} key {}", creds.team_id, creds.key_id))
            .map_err(|e| anyhow::anyhow!("{e:#}")),
    );
    if let Ok(mut c) = client {
        check(
            "catalog API",
            c.get("/v1/storefronts/us", &[])
                .map(|_| "developer token accepted".into()),
        );
        check(
            "Music User Token",
            c.resolve_storefront()
                .map(|s| format!("signed in, storefront {s}")),
        );
    }
    let engine = Engine::new(&cfg.engine);
    check(
        "Music.app helper",
        engine
            .call(Request::Hello)
            .map(|v| format!("{} via {}", v, engine.describe())),
    );
    check(
        "Music.app",
        engine.call_as::<Status>(Request::Status).map(|s| {
            if s.running {
                format!("{} \u{b7} outputs: {}", s.state, s.outputs.join(", "))
            } else {
                "not running (it starts on first play)".into()
            }
        }),
    );
    check(
        "AirPlay receiver",
        which(&cfg.airplay.shairport).map(|p| {
            format!(
                "{} (Music.app lists it as \"{}\" while `startunes airplay` runs)",
                p.display(),
                cfg.airplay.name
            )
        }),
    );
    if !ok {
        bail!("some checks failed");
    }
    Ok(())
}

fn which(prog: &str) -> Result<PathBuf> {
    if prog.contains('/') {
        return Ok(PathBuf::from(prog));
    }
    std::env::var_os("PATH")
        .and_then(|p| std::env::split_paths(&p).map(|d| d.join(prog)).find(|f| f.is_file()))
        .with_context(|| format!("{prog} is not installed (pacman -S shairport-sync nqptp; systemctl enable --now nqptp)"))
}

fn search(term: &str) -> Result<()> {
    if term.trim().is_empty() {
        bail!("search for what?");
    }
    let cfg = Config::load()?;
    let mut client = Client::new(&Credentials::load()?, &cfg.catalog.storefront)?;
    if client.storefront().is_empty() && !client.has_user_token() {
        // Without a user token the account's storefront is unknown.
        client = Client::new(&Credentials::load()?, "us")?;
    }
    for section in client.search(term, cfg.catalog.search_limit)? {
        println!("{}", section.title.to_uppercase());
        for item in section.items {
            println!(
                "  {:<40} {:<40} {:>8} {}",
                truncate(&item.name, 40),
                truncate(&item.subtitle(), 40),
                item.quality().unwrap_or(""),
                item.id
            );
        }
    }
    Ok(())
}

fn truncate(s: &str, n: usize) -> String {
    starcore::text::truncate(s, n)
}

fn status(json: bool) -> Result<()> {
    let cfg = Config::load()?;
    let s: Status = Engine::new(&cfg.engine).call_as(Request::Status)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&s)?);
        return Ok(());
    }
    if !s.running {
        println!("Music.app is not running");
        return Ok(());
    }
    match &s.track {
        Some(t) => println!(
            "{} {} \u{2014} {} ({}) {}/{}",
            s.state,
            t.name,
            t.artist,
            t.album,
            startunes::panels::clock(s.position),
            startunes::panels::clock(t.duration)
        ),
        None => println!("{}", s.state),
    }
    println!(
        "route {} \u{b7} outputs {} \u{b7} volume {}",
        s.route(&cfg.airplay.name).map_or("none", Route::label),
        s.outputs.join(", "),
        s.volume
    );
    Ok(())
}

fn ctl(action: Ctl) -> Result<()> {
    let cfg = Config::load()?;
    let req = match action {
        Ctl::Play => Request::Play,
        Ctl::Pause => Request::Pause,
        Ctl::Toggle => Request::PlayPause,
        Ctl::Stop => Request::Stop,
        Ctl::Next => Request::Next,
        Ctl::Previous => Request::Previous,
        Ctl::Seek { seconds } => Request::Seek { seconds },
        Ctl::Volume { percent } => Request::Volume {
            percent: percent.min(100),
        },
        Ctl::Shuffle { on } => Request::Shuffle {
            on: matches!(on, OnOff::On),
        },
        Ctl::Playlist { name } => Request::PlayPlaylist { name, start: 0 },
    };
    Engine::new(&cfg.engine).call(req)?;
    Ok(())
}

fn airplay(wav: Option<String>) -> Result<()> {
    let cfg = Config::load()?;
    let rx = startunes::airplay::Receiver::start(&cfg.airplay)?;
    eprintln!(
        "AirPlay receiver \"{}\" is running. Choose it in Music.app, or run `startunes route airplay`.",
        cfg.airplay.name
    );
    match wav.as_deref() {
        Some("-") => startunes::airplay::pump_wav(&rx, &mut std::io::stdout().lock()),
        Some(path) => {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(path)
                .with_context(|| format!("opening {path}"))?;
            startunes::airplay::pump_wav(&rx, &mut f)
        }
        None => {
            // Just report activity, for checking the receiver is reachable.
            let mut frames = 0u64;
            loop {
                if let Some(b) = rx.next_block(Duration::from_secs(1))? {
                    frames += b.len() as u64 / 2;
                    eprint!("\rreceived {:.1} s of audio", frames as f64 / 44_100.0);
                    let _ = std::io::stderr().flush();
                }
            }
        }
    }
}

mod tui {
    use std::time::{Duration, Instant};

    use anyhow::Result;
    use starcore::crossterm::event::{
        self, Event, KeyCode, KeyEventKind, KeyModifiers, MouseEventKind,
    };
    use starcore::crossterm::{execute, terminal};
    use starcore::ratatui::backend::CrosstermBackend;
    use starcore::ratatui::layout::{Constraint, Layout};
    use starcore::ratatui::Terminal;
    use starcore::theme::{Registry, Theme};

    use startunes::config::{Config, Credentials, PATHS};
    use startunes::panels::{self, BrowseView, NowPlayingView, Panel};
    use startunes::Tunes;

    pub fn run(theme: Option<String>) -> Result<()> {
        let registry: Registry<Theme> = Registry::new(PATHS);
        let theme = match theme {
            Some(name) => registry.resolve_named(&name).0,
            None => registry.default_theme(),
        };
        let mut tunes = Tunes::new(Config::load()?, &Credentials::load()?);

        terminal::enable_raw_mode()?;
        let mut out = std::io::stdout();
        execute!(
            out,
            terminal::EnterAlternateScreen,
            event::EnableMouseCapture
        )?;
        let result = (|| -> Result<()> {
            let mut term = Terminal::new(CrosstermBackend::new(std::io::stdout()))?;
            let mut focus = Panel::Browse;
            let mut areas = (Default::default(), Default::default());
            let mut last_draw = Instant::now() - Duration::from_secs(1);
            loop {
                let changed = tunes.poll();
                if changed || last_draw.elapsed() > Duration::from_millis(250) {
                    term.draw(|f| {
                        let [top, bottom] = Layout::vertical([
                            Constraint::Min(panels::BROWSE_MIN_ROWS),
                            Constraint::Length(panels::NOW_PLAYING_ROWS + 2),
                        ])
                        .areas(f.area());
                        areas = (top, bottom);
                        f.render_widget(
                            BrowseView {
                                theme: &theme,
                                tunes: &mut tunes,
                                focused: focus == Panel::Browse,
                            },
                            top,
                        );
                        f.render_widget(
                            NowPlayingView {
                                theme: &theme,
                                tunes: &mut tunes,
                                focused: focus == Panel::NowPlaying,
                            },
                            bottom,
                        );
                    })?;
                    last_draw = Instant::now();
                }
                if !event::poll(Duration::from_millis(50))? {
                    continue;
                }
                match event::read()? {
                    Event::Key(k) if k.kind != KeyEventKind::Release => {
                        if k.code == KeyCode::Char('c')
                            && k.modifiers.contains(KeyModifiers::CONTROL)
                        {
                            return Ok(());
                        }
                        if !panels::capturing_text(&tunes) {
                            match k.code {
                                KeyCode::Char('q') => return Ok(()),
                                KeyCode::F(6) | KeyCode::Char('w')
                                    if k.code == KeyCode::F(6)
                                        || k.modifiers.contains(KeyModifiers::CONTROL) =>
                                {
                                    focus = if focus == Panel::Browse {
                                        Panel::NowPlaying
                                    } else {
                                        Panel::Browse
                                    };
                                    continue;
                                }
                                _ => {}
                            }
                        }
                        panels::key(&mut tunes, focus, k);
                    }
                    Event::Mouse(m) => {
                        let (top, bottom): (
                            starcore::ratatui::layout::Rect,
                            starcore::ratatui::layout::Rect,
                        ) = areas;
                        let p = starcore::ratatui::layout::Position::new(m.column, m.row);
                        let target = if top.contains(p) {
                            Panel::Browse
                        } else if bottom.contains(p) {
                            Panel::NowPlaying
                        } else {
                            continue;
                        };
                        if matches!(m.kind, MouseEventKind::Down(_)) {
                            focus = target;
                        }
                        panels::mouse(&mut tunes, target, m);
                    }
                    _ => {}
                }
            }
        })();
        let _ = execute!(
            std::io::stdout(),
            event::DisableMouseCapture,
            terminal::LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
        result
    }
}
