//! What the panels deal in, and how Apple's resources become it.
//!
//! The REST API returns a different resource type for every combination of
//! catalog/library and song/album/playlist/artist, each with its own subset
//! of attributes. Everything above this file sees one [`Item`] with a
//! [`Kind`], so a panel row, a queue entry and a Music.app lookup all read the
//! same fields whichever endpoint the row came from.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Kind {
    Song,
    Album,
    Playlist,
    Artist,
    Station,
    LibrarySong,
    LibraryAlbum,
    LibraryPlaylist,
    LibraryArtist,
}

impl Kind {
    pub fn from_type(t: &str) -> Option<Kind> {
        Some(match t {
            "songs" => Kind::Song,
            "albums" => Kind::Album,
            "playlists" => Kind::Playlist,
            "artists" => Kind::Artist,
            "stations" => Kind::Station,
            "library-songs" => Kind::LibrarySong,
            "library-albums" => Kind::LibraryAlbum,
            "library-playlists" => Kind::LibraryPlaylist,
            "library-artists" => Kind::LibraryArtist,
            _ => return None,
        })
    }

    pub fn api_type(self) -> &'static str {
        match self {
            Kind::Song => "songs",
            Kind::Album => "albums",
            Kind::Playlist => "playlists",
            Kind::Artist => "artists",
            Kind::Station => "stations",
            Kind::LibrarySong => "library-songs",
            Kind::LibraryAlbum => "library-albums",
            Kind::LibraryPlaylist => "library-playlists",
            Kind::LibraryArtist => "library-artists",
        }
    }

    pub fn is_library(self) -> bool {
        matches!(
            self,
            Kind::LibrarySong | Kind::LibraryAlbum | Kind::LibraryPlaylist | Kind::LibraryArtist
        )
    }

    pub fn is_song(self) -> bool {
        matches!(self, Kind::Song | Kind::LibrarySong)
    }

    /// Opening it lists something: an album's tracks, an artist's albums.
    pub fn is_container(self) -> bool {
        !self.is_song() && self != Kind::Station
    }

    /// The short tag drawn at the right of a row.
    pub fn tag(self) -> &'static str {
        match self {
            Kind::Song | Kind::LibrarySong => "song",
            Kind::Album | Kind::LibraryAlbum => "album",
            Kind::Playlist | Kind::LibraryPlaylist => "playlist",
            Kind::Artist | Kind::LibraryArtist => "artist",
            Kind::Station => "station",
        }
    }
}

/// One row: a song, album, playlist, artist or station.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    pub kind: Option<Kind>,
    pub name: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
    pub track_number: u32,
    pub disc_number: u32,
    pub track_count: u32,
    pub year: String,
    /// `lossless`, `hi-res-lossless`, `atmos`, `spatial`, `lossy-stereo`.
    pub audio_traits: Vec<String>,
    /// The catalog identifier behind a library item, when Apple gives one.
    pub catalog_id: Option<String>,
    /// Width/height template, `{w}x{h}`.
    pub artwork: Option<String>,
    pub explicit: bool,
}

impl Item {
    pub fn kind(&self) -> Kind {
        self.kind.unwrap_or(Kind::Song)
    }

    /// The best quality the item is offered in, as a badge.
    pub fn quality(&self) -> Option<&'static str> {
        let has = |t: &str| self.audio_traits.iter().any(|x| x == t);
        if has("hi-res-lossless") {
            Some("HI-RES")
        } else if has("lossless") {
            Some("LOSSLESS")
        } else if has("atmos") || has("spatial") {
            Some("ATMOS")
        } else {
            None
        }
    }

    /// The identifier to add to a library: a catalog item's own, or a library
    /// item's catalog twin.
    pub fn catalog_ref(&self) -> Option<&str> {
        if self.kind().is_library() {
            self.catalog_id.as_deref()
        } else {
            Some(&self.id)
        }
    }

    /// The second line of a row: who, and from what.
    pub fn subtitle(&self) -> String {
        match self.kind() {
            Kind::Song | Kind::LibrarySong => join(&[&self.artist, &self.album]),
            Kind::Album | Kind::LibraryAlbum => join(&[&self.artist, &self.year]),
            Kind::Playlist | Kind::LibraryPlaylist | Kind::Station => self.artist.clone(),
            Kind::Artist | Kind::LibraryArtist => String::new(),
        }
    }

    pub fn artwork_url(&self, px: u32) -> Option<String> {
        self.artwork.as_ref().map(|t| {
            t.replace("{w}", &px.to_string())
                .replace("{h}", &px.to_string())
        })
    }
}

fn join(parts: &[&str]) -> String {
    parts
        .iter()
        .filter(|p| !p.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" \u{b7} ")
}

/// A titled group of rows: a search category, a recommendation shelf.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Section {
    pub title: String,
    pub items: Vec<Item>,
}

fn s(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn n(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

/// One resource object, or `None` for a type nothing here draws (music
/// videos, curators, record labels).
pub fn item_from_resource(r: &Value) -> Option<Item> {
    let kind = Kind::from_type(r.get("type")?.as_str()?)?;
    let id = r.get("id")?.as_str()?.to_string();
    let empty = Value::Null;
    let a = r.get("attributes").unwrap_or(&empty);
    let play = a.get("playParams").unwrap_or(&empty);

    let artist = match kind {
        Kind::Playlist | Kind::LibraryPlaylist => {
            let curator = s(a, "curatorName");
            if curator.is_empty() {
                a.pointer("/description/short")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            } else {
                curator
            }
        }
        _ => s(a, "artistName"),
    };
    let release = s(a, "releaseDate");
    let catalog_id = match kind {
        k if k.is_library() => play
            .get("catalogId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                // `?include=catalog` attaches the twin as a relationship.
                r.pointer("/relationships/catalog/data/0/id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            }),
        _ => None,
    };
    let mut audio_traits: Vec<String> = a
        .get("audioTraits")
        .and_then(Value::as_array)
        .map(|t| {
            t.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if audio_traits.is_empty() {
        if let Some(t) = r
            .pointer("/relationships/catalog/data/0/attributes/audioTraits")
            .and_then(Value::as_array)
        {
            audio_traits = t
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
        }
    }

    Some(Item {
        id,
        kind: Some(kind),
        name: s(a, "name"),
        artist,
        album: s(a, "albumName"),
        duration_ms: n(a, "durationInMillis"),
        track_number: n(a, "trackNumber") as u32,
        disc_number: n(a, "discNumber") as u32,
        track_count: n(a, "trackCount") as u32,
        year: release.get(..4).unwrap_or_default().to_string(),
        audio_traits,
        catalog_id,
        artwork: a
            .pointer("/artwork/url")
            .and_then(Value::as_str)
            .map(str::to_string),
        explicit: s(a, "contentRating") == "explicit",
    })
}

/// Every drawable resource in a `data` array.
pub fn items_from_data(body: &Value) -> Vec<Item> {
    body.get("data")
        .and_then(Value::as_array)
        .map(|d| d.iter().filter_map(item_from_resource).collect())
        .unwrap_or_default()
}

/// The `next` page of a paged response, relative to the API root.
pub fn next_page(body: &Value) -> Option<String> {
    body.get("next").and_then(Value::as_str).map(str::to_string)
}

/// A search response, as sections in a fixed reading order.
pub fn sections_from_search(body: &Value) -> Vec<Section> {
    const ORDER: [(&str, &str); 4] = [
        ("songs", "Songs"),
        ("albums", "Albums"),
        ("artists", "Artists"),
        ("playlists", "Playlists"),
    ];
    let mut out = Vec::new();
    for (key, title) in ORDER {
        for root in ["results", "results/library"] {
            let pointer = format!("/{root}/{key}");
            let items = body
                .pointer(&pointer)
                .map(items_from_data)
                .unwrap_or_default();
            if !items.is_empty() {
                let title = if root.ends_with("library") {
                    format!("Library {title}")
                } else {
                    title.to_string()
                };
                out.push(Section { title, items });
            }
        }
    }
    out
}

/// `/v1/me/recommendations`: each recommendation is a titled shelf whose
/// contents are albums, playlists and stations.
pub fn sections_from_recommendations(body: &Value) -> Vec<Section> {
    body.get("data")
        .and_then(Value::as_array)
        .map(|recs| {
            recs.iter()
                .filter_map(|rec| {
                    let title = rec
                        .pointer("/attributes/title/stringForDisplay")
                        .and_then(Value::as_str)
                        .unwrap_or("For You")
                        .to_string();
                    let items = rec
                        .pointer("/relationships/contents")
                        .map(items_from_data)
                        .unwrap_or_default();
                    (!items.is_empty()).then_some(Section { title, items })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The views an artist page is built from, in reading order.
pub const ARTIST_VIEWS: [(&str, &str); 8] = [
    ("top-songs", "Top Songs"),
    ("latest-release", "Latest Release"),
    ("full-albums", "Albums"),
    ("singles", "Singles & EPs"),
    ("live-albums", "Live Albums"),
    ("appears-on-albums", "Appears On"),
    ("featured-playlists", "Playlists"),
    ("similar-artists", "Similar Artists"),
];

/// `/v1/catalog/{sf}/artists/{id}?views=...`: one section per non-empty
/// view, in [`ARTIST_VIEWS`] order, titled the way Apple titles it.
pub fn sections_from_artist_views(body: &Value) -> Vec<Section> {
    let Some(views) = body.pointer("/data/0/views") else {
        return Vec::new();
    };
    ARTIST_VIEWS
        .iter()
        .filter_map(|(key, fallback)| {
            let view = views.get(*key)?;
            let items = items_from_data(view);
            let title = view
                .pointer("/attributes/title")
                .and_then(Value::as_str)
                .unwrap_or(fallback)
                .to_string();
            (!items.is_empty()).then_some(Section { title, items })
        })
        .collect()
}

/// `/v1/catalog/{sf}/charts`: every chart of every requested type.
pub fn sections_from_charts(body: &Value) -> Vec<Section> {
    let mut out = Vec::new();
    for key in ["songs", "albums", "playlists"] {
        let Some(charts) = body
            .pointer(&format!("/results/{key}"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        for chart in charts {
            let items = items_from_data(chart);
            if items.is_empty() {
                continue;
            }
            out.push(Section {
                title: chart
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(key)
                    .to_string(),
                items,
            });
        }
    }
    out
}

/// The first related resource of `relation` on the first resource of a
/// response: a song's album, a library artist's catalog twin.
pub fn related(body: &Value, relation: &str) -> Option<Item> {
    body.pointer(&format!("/data/0/relationships/{relation}"))
        .map(items_from_data)
        .and_then(|v| v.into_iter().next())
}

/// Fold case and drop what Apple and Music.app disagree on: featured
/// artists, remaster notes, punctuation.
pub fn normalize(s: &str) -> String {
    let cut = s
        .find(" (")
        .or_else(|| s.find(" ["))
        .or_else(|| s.find(" - "))
        .unwrap_or(s.len());
    s[..cut]
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The catalog song that best answers to what Music.app says is playing.
pub fn best_match<'a>(
    candidates: &'a [Item],
    name: &str,
    artist: &str,
    album: &str,
) -> Option<&'a Item> {
    let (n, a, al) = (normalize(name), normalize(artist), normalize(album));
    candidates
        .iter()
        .filter(|c| c.kind().is_song())
        .map(|c| {
            let mut score = 0;
            if normalize(&c.name) == n {
                score += 4;
            }
            let ca = normalize(&c.artist);
            if ca == a {
                score += 3;
            } else if !a.is_empty() && (ca.contains(&a) || a.contains(&ca)) {
                score += 1;
            }
            if !al.is_empty() && normalize(&c.album) == al {
                score += 2;
            }
            (score, c)
        })
        .filter(|(score, _)| *score >= 5)
        .max_by_key(|(score, _)| *score)
        .map(|(_, c)| c)
}

/// The storefront identifier from `/v1/me/storefront`.
pub fn storefront_id(body: &Value) -> Option<String> {
    body.pointer("/data/0/id")
        .and_then(Value::as_str)
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn artist_views_become_sections_in_reading_order() {
        let body = json!({"data": [{"id": "1", "type": "artists", "views": {
            "similar-artists": {"attributes": {"title": "Similar Artists"},
                "data": [{"id": "9", "type": "artists", "attributes": {"name": "Yes"}}]},
            "top-songs": {"attributes": {"title": "Top Songs"},
                "data": [{"id": "5", "type": "songs", "attributes": {"name": "Tom Sawyer", "artistName": "Rush"}}]},
            "singles": {"attributes": {"title": "Singles & EPs"}, "data": []}
        }}]});
        let sections = sections_from_artist_views(&body);
        let titles: Vec<_> = sections.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Top Songs", "Similar Artists"]);
        assert_eq!(sections[1].items[0].kind(), Kind::Artist);
    }

    #[test]
    fn charts_are_named_by_apple() {
        let body = json!({"results": {
            "songs": [{"name": "Top Songs", "chart": "most-played",
                "data": [{"id": "5", "type": "songs", "attributes": {"name": "a"}}]}],
            "albums": [{"name": "Top Albums", "chart": "most-played",
                "data": [{"id": "6", "type": "albums", "attributes": {"name": "b"}}]}]
        }});
        let titles: Vec<_> = sections_from_charts(&body)
            .into_iter()
            .map(|s| s.title)
            .collect();
        assert_eq!(titles, ["Top Songs", "Top Albums"]);
    }

    #[test]
    fn now_playing_matches_through_featuring_and_remaster_noise() {
        let mk = |name: &str, artist: &str, album: &str| Item {
            kind: Some(Kind::Song),
            name: name.into(),
            artist: artist.into(),
            album: album.into(),
            ..Item::default()
        };
        let c = [
            mk("Tom Sawyer (Live)", "Rush", "Exit Stage Left"),
            mk("Tom Sawyer", "Rush", "Moving Pictures (2011 Remaster)"),
            mk("Tom Sawyer", "Deadmau5", "Tom Sawyer"),
        ];
        let m = best_match(&c, "Tom Sawyer", "Rush", "Moving Pictures").unwrap();
        assert_eq!(m.album, "Moving Pictures (2011 Remaster)");
        assert!(best_match(&c, "Limelight", "Rush", "").is_none());
    }

    fn catalog_song() -> Value {
        json!({
            "id": "1440857781",
            "type": "songs",
            "attributes": {
                "name": "Tom Sawyer",
                "artistName": "Rush",
                "albumName": "Moving Pictures",
                "durationInMillis": 276880,
                "trackNumber": 1,
                "discNumber": 1,
                "releaseDate": "1981-02-12",
                "audioTraits": ["lossless", "hi-res-lossless", "lossy-stereo"],
                "artwork": {"url": "https://is1.example/{w}x{h}bb.jpg", "width": 3000, "height": 3000},
                "playParams": {"id": "1440857781", "kind": "song"}
            }
        })
    }

    #[test]
    fn catalog_song_maps_every_field() {
        let item = item_from_resource(&catalog_song()).unwrap();
        assert_eq!(item.kind(), Kind::Song);
        assert_eq!(item.name, "Tom Sawyer");
        assert_eq!(item.artist, "Rush");
        assert_eq!(item.album, "Moving Pictures");
        assert_eq!(item.duration_ms, 276_880);
        assert_eq!(item.year, "1981");
        assert_eq!(item.quality(), Some("HI-RES"));
        assert_eq!(item.catalog_ref(), Some("1440857781"));
        assert_eq!(item.subtitle(), "Rush \u{b7} Moving Pictures");
        assert_eq!(
            item.artwork_url(300).unwrap(),
            "https://is1.example/300x300bb.jpg"
        );
    }

    #[test]
    fn library_song_carries_its_catalog_twin() {
        let r = json!({
            "id": "i.abc", "type": "library-songs",
            "attributes": {"name": "YYZ", "artistName": "Rush", "albumName": "Moving Pictures",
                "durationInMillis": 266000,
                "playParams": {"id": "i.abc", "kind": "song", "isLibrary": true, "catalogId": "1440857782"}}
        });
        let item = item_from_resource(&r).unwrap();
        assert_eq!(item.kind(), Kind::LibrarySong);
        assert_eq!(item.catalog_ref(), Some("1440857782"));

        let uploaded = json!({"id": "i.up", "type": "library-songs",
            "attributes": {"name": "Demo", "playParams": {"id": "i.up", "kind": "song", "isLibrary": true}}});
        assert_eq!(item_from_resource(&uploaded).unwrap().catalog_ref(), None);
    }

    #[test]
    fn unknown_types_are_skipped_not_errors() {
        let body = json!({"data": [catalog_song(), {"id": "1", "type": "music-videos", "attributes": {}}]});
        assert_eq!(items_from_data(&body).len(), 1);
    }

    #[test]
    fn search_sections_keep_reading_order_and_drop_empty() {
        let body = json!({"results": {
            "albums": {"data": [{"id": "a", "type": "albums", "attributes": {"name": "Moving Pictures", "artistName": "Rush", "releaseDate": "1981-02-12"}}]},
            "songs": {"data": [catalog_song()]},
            "artists": {"data": []}
        }});
        let sections = sections_from_search(&body);
        let titles: Vec<_> = sections.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Songs", "Albums"]);
        assert_eq!(sections[1].items[0].subtitle(), "Rush \u{b7} 1981");
    }

    #[test]
    fn recommendations_become_shelves() {
        let body = json!({"data": [{
            "id": "r1", "type": "personal-recommendation",
            "attributes": {"title": {"stringForDisplay": "Made for You"}},
            "relationships": {"contents": {"data": [
                {"id": "pl.1", "type": "playlists", "attributes": {"name": "Favorites Mix", "curatorName": "Apple Music"}}
            ]}}
        }, {"id": "r2", "type": "personal-recommendation", "attributes": {}, "relationships": {"contents": {"data": []}}}]});
        let shelves = sections_from_recommendations(&body);
        assert_eq!(shelves.len(), 1);
        assert_eq!(shelves[0].title, "Made for You");
        assert_eq!(shelves[0].items[0].subtitle(), "Apple Music");
    }

    #[test]
    fn paging_and_storefront() {
        assert_eq!(
            next_page(&json!({"next": "/v1/me/library/songs?offset=100"})).as_deref(),
            Some("/v1/me/library/songs?offset=100")
        );
        assert_eq!(
            storefront_id(&json!({"data": [{"id": "us"}]})).as_deref(),
            Some("us")
        );
    }
}
