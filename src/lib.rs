//! STAR/TUNES: Apple Music for STAR/AMP.
//!
//! - [`api`]: the Apple Music REST API — catalog search and browsing, the
//!   listener's library, recommendations, and library management.
//! - [`engine`]: Music.app on a Mac as the playback engine, reached over SSH.
//!   Apple Music is FairPlay-protected and only Apple's player decodes it;
//!   startunes controls that player and never handles the protected stream.
//! - [`airplay`]: the AirPlay route, a `shairport-sync` receiver whose PCM
//!   STAR/AMP plays as a live source.
//! - [`tunes`] and [`panels`]: the model and the two STAR/CORE panels a host
//!   docks: BROWSE and NOW PLAYING.

pub mod airplay;
pub mod api;
pub mod capture;
pub mod config;
pub mod engine;
pub mod login;
pub mod panels;
pub mod token;
pub mod tunes;

pub use config::{Config, Credentials, Route};
pub use tunes::Tunes;
