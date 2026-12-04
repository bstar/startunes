//! Settings and secrets.
//!
//! Two files, kept apart for the same reason STAR/AMP keeps them apart:
//! `config.toml` is ordinary preferences that can be shared or committed to a
//! dotfiles repository, and `credentials.toml` holds the MusicKit key
//! location and the Music User Token, written mode 0600 and never logged.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use starcore::paths::Paths;

pub const PATHS: Paths = Paths::new("startunes", "STARTUNES_DIR", "STARTUNES_CONFIG_DIR");

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    pub engine: EngineConfig,
    pub airplay: AirplayConfig,
    pub catalog: CatalogConfig,
}

/// Where Music.app runs and how to reach it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct EngineConfig {
    /// SSH destination of the Mac that runs Music.app, exactly as `ssh`
    /// accepts it (a `~/.ssh/config` alias is best). Empty means this
    /// machine, which is only meaningful on macOS.
    pub host: String,
    /// The `startunes` executable on that machine. Non-interactive SSH
    /// shells rarely have `~/.cargo/bin` or a checkout on `PATH`.
    pub executable: String,
    /// Alternative SSH configuration file, as `ssh -F`.
    pub ssh_config: Option<PathBuf>,
    /// How Music.app's sound reaches STAR/AMP: `stream` (the default) or
    /// `airplay`. Playing on the Mac's own output is not offered: Apple
    /// Music always plays through STAR/AMP, so an old `native` reads as
    /// `stream`.
    #[serde(deserialize_with = "here_only")]
    pub route: Route,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            host: String::new(),
            executable: "startunes".into(),
            ssh_config: None,
            route: Route::Stream,
        }
    }
}

/// Reads a configured route, never the Mac's own output.
fn here_only<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Route, D::Error> {
    Ok(match Route::deserialize(d)? {
        Route::Native => Route::Stream,
        r => r,
    })
}

/// Where Music.app sends its sound.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Route {
    /// Music.app's own output on the Mac. Never chosen: this is what the
    /// Mac reports before the stream takes over, and where Music.app is
    /// left (paused) when STAR/AMP closes.
    Native,
    /// Music.app's AirPlay output, pointed at the STAR/TUNES receiver on the
    /// STAR/AMP host. ALAC at 16-bit/44.1 kHz, through STAR/AMP's own EQ,
    /// visualizer and SSH audio.
    Airplay,
    /// Music.app's own output on the Mac, pointed at the BlackHole virtual
    /// device and captured by `startunes capture`, which sends it over SSH
    /// to STAR/AMP bit for bit, at the track's own rate.
    #[default]
    Stream,
}

impl Route {
    pub fn label(self) -> &'static str {
        match self {
            Route::Native => "NATIVE",
            Route::Airplay => "AIRPLAY",
            Route::Stream => "STREAM",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AirplayConfig {
    /// The name Music.app lists the receiver under.
    pub name: String,
    /// The receiver program. `shairport-sync` from the distribution, which
    /// also needs `nqptp` running for AirPlay 2.
    pub shairport: String,
    /// Extra arguments, appended after the ones startunes needs.
    pub extra_args: Vec<String>,
}

impl Default for AirplayConfig {
    fn default() -> Self {
        Self {
            name: "STAR/TUNES".into(),
            shairport: "shairport-sync".into(),
            extra_args: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CatalogConfig {
    /// Two-letter storefront. Empty asks the API for the account's own.
    pub storefront: String,
    /// Results per search category.
    pub search_limit: u32,
    /// Music.app can play only what is in the library, so playing a catalog
    /// item adds it first. Off means catalog items are browse-only.
    pub add_to_library_on_play: bool,
    /// How long to wait for an added item to sync into Music.app.
    pub sync_wait_secs: u64,
}

impl Default for CatalogConfig {
    fn default() -> Self {
        Self {
            storefront: String::new(),
            search_limit: 15,
            add_to_library_on_play: true,
            sync_wait_secs: 45,
        }
    }
}

/// Everything secret. Never `Debug`-printed in full.
#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Credentials {
    /// Apple Developer team identifier (ten characters).
    pub team_id: String,
    /// The MusicKit key's identifier (ten characters).
    pub key_id: String,
    /// The `AuthKey_XXXXXXXXXX.p8` file Apple issued. The key itself stays
    /// in that file rather than being copied in here.
    pub key_file: PathBuf,
    /// The listener's Music User Token, from `startunes login`.
    pub music_user_token: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("team_id", &self.team_id)
            .field("key_id", &self.key_id)
            .field("key_file", &self.key_file)
            .field(
                "music_user_token",
                &if self.music_user_token.is_empty() {
                    "<none>"
                } else {
                    "<set>"
                },
            )
            .finish()
    }
}

impl Credentials {
    pub fn has_developer_key(&self) -> bool {
        !self.team_id.is_empty() && !self.key_id.is_empty() && !self.key_file.as_os_str().is_empty()
    }
}

fn read_toml<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> Result<T> {
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).with_context(|| format!("reading {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

impl Config {
    pub fn load() -> Result<Self> {
        read_toml(&PATHS.config_file()?)
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        read_toml(path)
    }
}

impl Credentials {
    pub fn load() -> Result<Self> {
        Self::load_from(&PATHS.credentials_file()?)
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        read_toml(path)
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&PATHS.credentials_file()?)
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = toml::to_string(self)?;
        starcore::fs::write_private(path, text.as_bytes())
            .with_context(|| format!("writing {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_files_give_defaults() {
        let c: Config = toml::from_str("").unwrap();
        assert_eq!(c, Config::default());
        assert_eq!(c.engine.route, Route::Stream);
        assert!(c.catalog.add_to_library_on_play);
    }

    #[test]
    fn native_is_not_a_choice() {
        let c: Config = toml::from_str("[engine]\nroute = \"native\"\n").unwrap();
        assert_eq!(c.engine.route, Route::Stream);
    }

    #[test]
    fn route_is_lowercase_in_toml() {
        let c: Config = toml::from_str("[engine]\nhost = \"mac\"\nroute = \"airplay\"\n").unwrap();
        assert_eq!(c.engine.host, "mac");
        assert_eq!(c.engine.route, Route::Airplay);
    }

    #[test]
    fn credentials_are_private_and_round_trip() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.toml");
        let creds = Credentials {
            team_id: "TEAM123456".into(),
            key_id: "KEY1234567".into(),
            key_file: "/k/AuthKey.p8".into(),
            music_user_token: "secret".into(),
        };
        creds.save_to(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(Credentials::load_from(&path).unwrap(), creds);
        assert!(!format!("{creds:?}").contains("secret"));
    }
}
