//! Music.app as the playback engine.
//!
//! Apple Music audio is FairPlay-protected and only Apple's own player can
//! decode it, so startunes never touches the audio itself. It drives
//! Music.app on the Mac, which plays at whatever quality Music is set to
//! (Lossless, Hi-Res Lossless), and chooses where Music sends the sound:
//! the Mac's own output, or the STAR/TUNES AirPlay receiver beside STAR/AMP.
//!
//! The protocol is one JSON object per line in each direction:
//!
//! ```text
//! -> {"id":1,"op":"status"}
//! <- {"id":1,"ok":true,"result":{...}}
//! ```
//!
//! `startunes helper --stdio` answers it on the Mac; [`client::Engine`] speaks
//! it, locally or through `ssh mac startunes helper --stdio`.

pub mod client;
pub mod music_app;
pub mod server;

use serde::{Deserialize, Serialize};

use crate::api::{Item, Kind};
use crate::config::Route;

/// What Music.app needs to find a track in its library.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackRef {
    pub name: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
}

impl From<&Item> for TrackRef {
    fn from(i: &Item) -> Self {
        Self {
            name: i.name.clone(),
            artist: i.artist.clone(),
            album: i.album.clone(),
            duration_ms: i.duration_ms,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Repeat {
    #[default]
    Off,
    One,
    All,
}

impl Repeat {
    pub fn next(self) -> Repeat {
        match self {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Hello,
    Status,
    Devices,
    Play,
    Pause,
    PlayPause,
    Stop,
    Next,
    Previous,
    Seek {
        seconds: f64,
    },
    Volume {
        percent: u8,
    },
    Shuffle {
        on: bool,
    },
    Repeat {
        mode: Repeat,
    },
    Love {
        on: bool,
    },
    Route {
        route: Route,
        receiver: String,
    },
    /// Which of these are in Music.app's library yet.
    Resolve {
        tracks: Vec<TrackRef>,
    },
    /// Rebuild the STAR/TUNES playlist from these and play from `start`.
    Queue {
        tracks: Vec<TrackRef>,
        start: usize,
    },
    /// Play one of the listener's own playlists by name.
    PlayPlaylist {
        name: String,
        start: usize,
    },
    UpNext {
        limit: usize,
    },
    /// The songs of one of the listener's own playlists, from Music.app.
    PlaylistTracks {
        name: String,
    },
    /// The Mac's default sound output: what native playback actually
    /// reaches, which is where lossless survives or does not.
    Output,
}

impl Request {
    /// The operation name the JXA driver dispatches on.
    pub fn op(&self) -> &'static str {
        match self {
            Request::Hello => "hello",
            Request::Status => "status",
            Request::Devices => "devices",
            Request::Play => "play",
            Request::Pause => "pause",
            Request::PlayPause => "play_pause",
            Request::Stop => "stop",
            Request::Next => "next",
            Request::Previous => "previous",
            Request::Seek { .. } => "seek",
            Request::Volume { .. } => "volume",
            Request::Shuffle { .. } => "shuffle",
            Request::Repeat { .. } => "repeat",
            Request::Love { .. } => "love",
            Request::Route { .. } => "route",
            Request::Resolve { .. } => "resolve",
            Request::Queue { .. } => "queue",
            Request::PlayPlaylist { .. } => "play_playlist",
            Request::UpNext { .. } => "up_next",
            Request::PlaylistTracks { .. } => "playlist_tracks",
            Request::Output => "output",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope {
    pub id: u64,
    #[serde(flatten)]
    pub request: Request,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reply {
    pub id: u64,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub result: serde_json::Value,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// A field Music.app may report as `null` (it does, for tracks it does not
/// describe): the type's default, rather than a failed status.
fn lenient<'de, D, T>(d: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NowTrack {
    #[serde(deserialize_with = "lenient")]
    pub name: String,
    #[serde(deserialize_with = "lenient")]
    pub artist: String,
    #[serde(deserialize_with = "lenient")]
    pub album: String,
    /// Seconds.
    #[serde(deserialize_with = "lenient")]
    pub duration: f64,
    /// kbps, as Music.app reports it; zero for streams it does not describe.
    #[serde(deserialize_with = "lenient")]
    pub bit_rate: u32,
    #[serde(deserialize_with = "lenient")]
    pub sample_rate: u32,
    #[serde(deserialize_with = "lenient")]
    pub kind: String,
    #[serde(deserialize_with = "lenient")]
    pub loved: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    #[serde(deserialize_with = "lenient")]
    pub running: bool,
    /// `playing`, `paused`, `stopped`, `fast forwarding`, `rewinding`.
    #[serde(deserialize_with = "lenient")]
    pub state: String,
    pub track: Option<NowTrack>,
    #[serde(deserialize_with = "lenient")]
    pub position: f64,
    #[serde(deserialize_with = "lenient")]
    pub volume: u8,
    #[serde(deserialize_with = "lenient")]
    pub shuffle: bool,
    #[serde(deserialize_with = "lenient")]
    pub repeat: Repeat,
    #[serde(deserialize_with = "lenient")]
    pub playlist: String,
    /// The AirPlay devices Music.app is playing to.
    #[serde(deserialize_with = "lenient")]
    pub outputs: Vec<String>,
    /// The Mac is streaming its output here (`startunes capture` runs).
    #[serde(deserialize_with = "lenient")]
    pub capturing: bool,
}

impl Status {
    pub fn playing(&self) -> bool {
        self.state == "playing"
    }

    /// Which route the selected outputs amount to, given the receiver name.
    pub fn route(&self, receiver: &str) -> Option<Route> {
        if self.outputs.iter().any(|o| o == receiver) {
            Some(Route::Airplay)
        } else if self.capturing {
            Some(Route::Stream)
        } else if self.outputs.is_empty() {
            None
        } else {
            Some(Route::Native)
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Device {
    pub name: String,
    pub kind: String,
    pub available: bool,
    pub selected: bool,
    pub active: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QueueResult {
    pub added: usize,
    /// Indexes of references Music.app could not find in its library.
    pub missing: Vec<usize>,
    pub playing: bool,
}

/// The Mac's default output device, as Core Audio describes it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputDevice {
    pub name: String,
    /// `builtin`, `usb`, `bluetooth`, `hdmi`, `displayport`, `airplay`,
    /// `virtual`, ...
    pub transport: String,
    /// The device's current nominal rate, in Hz.
    pub sample_rate: u32,
}

impl OutputDevice {
    /// Whether lossless audio reaches this device intact.
    ///
    /// Bluetooth re-encodes everything (AAC, SBC, at best aptX Lossless on
    /// hardware a Mac does not speak) and AirPlay from the Mac carries 16/44.1
    /// ALAC; everything wired passes Music.app's output as it is.
    pub fn lossless(&self) -> bool {
        !matches!(self.transport.as_str(), "bluetooth" | "airplay")
    }

    /// Whether the device runs above CD rate, so Hi-Res reaches it as Hi-Res.
    pub fn hi_res(&self) -> bool {
        self.lossless() && self.sample_rate > 48_000
    }

    /// `HDB 630 · Bluetooth · 44.1 kHz`.
    pub fn describe(&self) -> String {
        let transport = match self.transport.as_str() {
            "builtin" => "built-in",
            "usb" => "USB",
            "bluetooth" => "Bluetooth",
            "hdmi" => "HDMI",
            "displayport" => "DisplayPort",
            "airplay" => "AirPlay",
            "thunderbolt" => "Thunderbolt",
            "virtual" => "virtual",
            "" => "",
            other => other,
        };
        let mut parts = vec![self.name.clone()];
        if !transport.is_empty() {
            parts.push(transport.to_string());
        }
        if self.sample_rate > 0 {
            parts.push(khz(self.sample_rate));
        }
        parts.join(" \u{b7} ")
    }

    /// Read the default output from `system_profiler SPAudioDataType -json`.
    pub fn from_profiler(body: &serde_json::Value) -> Option<Self> {
        let items = body
            .pointer("/SPAudioDataType/0/_items")
            .and_then(|v| v.as_array())?;
        let d = items.iter().find(|d| {
            d.get("coreaudio_default_audio_output_device")
                .and_then(|v| v.as_str())
                == Some("spaudio_yes")
        })?;
        let transport = d
            .get("coreaudio_device_transport")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim_start_matches("coreaudio_device_type_")
            .to_string();
        Some(Self {
            name: d
                .get("_name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            transport,
            sample_rate: d
                .get("coreaudio_device_srate")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32,
        })
    }
}

/// `44.1 kHz`, `96 kHz`.
pub fn khz(hz: u32) -> String {
    if hz.is_multiple_of(1000) {
        format!("{} kHz", hz / 1000)
    } else {
        format!("{:.1} kHz", hz as f64 / 1000.0)
    }
}

/// What a library playlist is called in Music.app: the API's name.
pub fn music_app_playlist(item: &Item) -> Option<&str> {
    (item.kind() == Kind::LibraryPlaylist).then_some(item.name.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nulls_from_music_app_are_defaults() {
        let s: Status = serde_json::from_str(
            r#"{"running":true,"state":"paused","volume":null,"track":{"name":"We Belong","bit_rate":null,"sample_rate":44100,"kind":null}}"#,
        )
        .unwrap();
        let t = s.track.unwrap();
        assert_eq!((t.bit_rate, t.sample_rate, t.kind.as_str()), (0, 44100, ""));
        assert_eq!(s.volume, 0);
    }

    #[test]
    fn the_default_output_is_found_and_judged() {
        let body = serde_json::json!({"SPAudioDataType": [{"_items": [
            {"_name": "Gigabyte M32U", "coreaudio_device_srate": 48000,
             "coreaudio_device_transport": "coreaudio_device_type_displayport"},
            {"_name": "HDB 630", "coreaudio_default_audio_output_device": "spaudio_yes",
             "coreaudio_device_srate": 44100,
             "coreaudio_device_transport": "coreaudio_device_type_bluetooth"}
        ]}]});
        let d = OutputDevice::from_profiler(&body).unwrap();
        assert_eq!(d.name, "HDB 630");
        assert!(!d.lossless());
        assert_eq!(d.describe(), "HDB 630 \u{b7} Bluetooth \u{b7} 44.1 kHz");
        let dac = OutputDevice {
            name: "DAC".into(),
            transport: "usb".into(),
            sample_rate: 96_000,
        };
        assert!(dac.lossless() && dac.hi_res());
        assert_eq!(khz(96_000), "96 kHz");
    }

    #[test]
    fn requests_are_flat_tagged_json() {
        let e = Envelope {
            id: 7,
            request: Request::Seek { seconds: 12.5 },
        };
        let text = serde_json::to_string(&e).unwrap();
        assert_eq!(text, r#"{"id":7,"op":"seek","seconds":12.5}"#);
        let back: Envelope = serde_json::from_str(&text).unwrap();
        assert_eq!(back.request, Request::Seek { seconds: 12.5 });

        let r: Envelope = serde_json::from_str(
            r#"{"id":1,"op":"route","route":"airplay","receiver":"STAR/TUNES"}"#,
        )
        .unwrap();
        assert_eq!(
            r.request,
            Request::Route {
                route: Route::Airplay,
                receiver: "STAR/TUNES".into()
            }
        );
    }

    #[test]
    fn op_names_match_serde_tags() {
        for req in [
            Request::PlayPause,
            Request::UpNext { limit: 1 },
            Request::PlayPlaylist {
                name: "x".into(),
                start: 0,
            },
            Request::Queue {
                tracks: vec![],
                start: 0,
            },
        ] {
            let v = serde_json::to_value(&req).unwrap();
            assert_eq!(v["op"], req.op());
        }
    }

    #[test]
    fn status_parses_driver_output_and_names_the_route() {
        let s: Status = serde_json::from_str(
            r#"{"running":true,"state":"playing","track":{"name":"YYZ","artist":"Rush","album":"Moving Pictures","duration":266.0,"bit_rate":0,"sample_rate":0,"kind":"","loved":false},
                "position":12.0,"volume":80,"shuffle":false,"repeat":"all","playlist":"STAR/TUNES","outputs":["STAR/TUNES"]}"#,
        )
        .unwrap();
        assert!(s.playing());
        assert_eq!(s.repeat, Repeat::All);
        assert_eq!(s.route("STAR/TUNES"), Some(Route::Airplay));
        let native = Status {
            outputs: vec!["MacBook Pro Speakers".into()],
            ..s
        };
        assert_eq!(native.route("STAR/TUNES"), Some(Route::Native));
        let stopped: Status = serde_json::from_str(r#"{"running":false}"#).unwrap();
        assert!(!stopped.running);
    }
}
