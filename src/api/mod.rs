//! The Apple Music REST API.
//!
//! Catalog requests need only the developer token; anything under `/me`
//! also needs the listener's Music User Token. Requests are blocking and run
//! on the [`crate::tunes`] worker thread, never on a UI frame.

pub mod model;

use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use url::Url;

pub use model::{Item, Kind, Section};

use crate::config::Credentials;
use crate::token::DeveloperToken;

pub const ROOT: &str = "https://api.music.apple.com";
/// Hard ceiling on items gathered by following `next` links, so a library of
/// 80,000 songs is not fetched in full to fill one panel.
pub const PAGE_CAP: usize = 2000;

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error(
        "Apple Music refused the developer token (HTTP {0}); check team_id, key_id and the .p8 key"
    )]
    DeveloperToken(u16),
    #[error("the Music User Token is missing or expired; run `startunes login`")]
    UserToken,
    #[error("Apple Music refused {path} (HTTP {status}: {detail}); if the Music User Token expired, run `startunes login`")]
    Refused {
        path: String,
        status: u16,
        detail: String,
    },
    #[error("Apple Music returned HTTP {status}: {detail}")]
    Status { status: u16, detail: String },
}

pub struct Client {
    agent: ureq::Agent,
    root: String,
    developer: DeveloperToken,
    user_token: String,
    storefront: String,
}

/// How a song is rated in the listener's library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rating {
    Love,
    Dislike,
    Clear,
}

impl Client {
    pub fn new(creds: &Credentials, storefront: &str) -> Result<Self> {
        if !creds.has_developer_key() {
            bail!("no MusicKit key configured; run `startunes setup`");
        }
        let developer = DeveloperToken::from_file(&creds.key_file, &creds.team_id, &creds.key_id)?;
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .http_status_as_error(false)
            .user_agent(concat!("startunes/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Ok(Self {
            agent,
            root: ROOT.into(),
            developer,
            user_token: creds.music_user_token.clone(),
            storefront: storefront.into(),
        })
    }

    /// A developer token for the MusicKit JS sign-in page.
    pub fn developer_token(&mut self) -> String {
        self.developer.get().to_string()
    }

    pub fn has_user_token(&self) -> bool {
        !self.user_token.is_empty()
    }

    pub fn storefront(&self) -> &str {
        &self.storefront
    }

    /// Ask the account which storefront it belongs to, unless configured.
    pub fn resolve_storefront(&mut self) -> Result<&str> {
        if self.storefront.is_empty() {
            let body = self.get("/v1/me/storefront", &[])?;
            self.storefront = model::storefront_id(&body)
                .ok_or_else(|| anyhow!("the account has no storefront"))?;
        }
        Ok(&self.storefront)
    }

    fn url(&self, path: &str, query: &[(&str, &str)]) -> Result<Url> {
        let mut url = Url::parse(&format!("{}{}", self.root, path))
            .with_context(|| format!("bad API path {path}"))?;
        if !query.is_empty() {
            let mut q = url.query_pairs_mut();
            for (k, v) in query {
                q.append_pair(k, v);
            }
        }
        Ok(url)
    }

    fn check(&self, path: &str, status: u16, body: &str) -> Result<()> {
        let detail = || {
            serde_json::from_str::<Value>(body)
                .ok()
                .and_then(|v| {
                    v.pointer("/errors/0/detail")
                        .or_else(|| v.pointer("/errors/0/title"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| body.chars().take(200).collect())
        };
        match status {
            200..=299 => Ok(()),
            // Apple uses 401 and 403 for both tokens and for things a valid
            // token may not do; say which request it was and what Apple said.
            401 | 403 if path.starts_with("/v1/me") && self.has_user_token() => {
                Err(ApiError::Refused {
                    path: path.to_string(),
                    status,
                    detail: detail(),
                }
                .into())
            }
            403 if path.starts_with("/v1/me") => Err(ApiError::UserToken.into()),
            401 | 403 => Err(ApiError::DeveloperToken(status).into()),
            _ => Err(ApiError::Status {
                status,
                detail: detail(),
            }
            .into()),
        }
    }

    fn send(
        &mut self,
        method: &str,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<Value> {
        if path.starts_with("/v1/me") && !self.has_user_token() {
            return Err(ApiError::UserToken.into());
        }
        let url = self.url(path, query)?;
        let auth = format!("Bearer {}", self.developer.get());
        macro_rules! headers {
            ($req:expr) => {{
                let mut r = $req.header("Authorization", &auth);
                if !self.user_token.is_empty() {
                    r = r.header("Music-User-Token", &self.user_token);
                }
                r
            }};
        }
        let url = url.as_str();
        let mut resp = match (method, body) {
            ("GET", _) => headers!(self.agent.get(url)).call(),
            ("DELETE", _) => headers!(self.agent.delete(url)).call(),
            ("POST", Some(b)) => headers!(self.agent.post(url)).send_json(b),
            ("POST", None) => headers!(self.agent.post(url)).send_empty(),
            ("PUT", Some(b)) => headers!(self.agent.put(url)).send_json(b),
            ("PUT", None) => headers!(self.agent.put(url)).send_empty(),
            _ => bail!("unsupported method {method}"),
        }
        .with_context(|| format!("{method} {path}"))?;
        let status = resp.status().as_u16();
        let text = resp.body_mut().read_to_string().unwrap_or_default();
        self.check(path, status, &text)?;
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).with_context(|| format!("parsing {path}"))
    }

    pub fn get(&mut self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        self.send("GET", path, query, None)
    }

    /// Every item of a paged collection, up to [`PAGE_CAP`].
    pub fn get_all(&mut self, path: &str, query: &[(&str, &str)]) -> Result<Vec<Item>> {
        let mut body = self.get(path, query)?;
        let mut items = model::items_from_data(&body);
        while items.len() < PAGE_CAP {
            let Some(next) = model::next_page(&body) else {
                break;
            };
            // `next` arrives with its own query; the original filters
            // (include, limit) are not repeated in it, so carry them across.
            let (next_path, next_query) = split_next(&next);
            let mut q: Vec<(String, String)> = next_query;
            for (k, v) in query {
                if !q.iter().any(|(qk, _)| qk == k) {
                    q.push((k.to_string(), v.to_string()));
                }
            }
            let q: Vec<(&str, &str)> = q.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            body = self.get(&next_path, &q)?;
            items.extend(model::items_from_data(&body));
        }
        items.truncate(PAGE_CAP);
        Ok(items)
    }

    fn catalog(&mut self, rest: &str) -> Result<String> {
        let sf = self.resolve_storefront()?.to_string();
        Ok(format!("/v1/catalog/{sf}/{rest}"))
    }

    // ---- browsing ---------------------------------------------------------

    pub fn search(&mut self, term: &str, limit: u32) -> Result<Vec<Section>> {
        let path = self.catalog("search")?;
        let limit = limit.clamp(1, 25).to_string();
        let body = self.get(
            &path,
            &[
                ("term", term),
                ("types", "songs,albums,artists,playlists"),
                ("limit", &limit),
            ],
        )?;
        let mut sections = model::sections_from_search(&body);
        if self.has_user_token() {
            // The library is searched separately and listed after the catalog.
            if let Ok(lib) = self.get(
                "/v1/me/library/search",
                &[
                    ("term", term),
                    ("types", "library-songs,library-albums,library-playlists"),
                    ("limit", &limit),
                ],
            ) {
                for (key, title) in [
                    ("library-songs", "Library Songs"),
                    ("library-albums", "Library Albums"),
                    ("library-playlists", "Library Playlists"),
                ] {
                    let items = lib
                        .pointer(&format!("/results/{key}"))
                        .map(model::items_from_data)
                        .unwrap_or_default();
                    if !items.is_empty() {
                        sections.push(Section {
                            title: title.into(),
                            items,
                        });
                    }
                }
            }
        }
        Ok(sections)
    }

    /// What opening `item` lists.
    pub fn children(&mut self, item: &Item) -> Result<Vec<Item>> {
        let id = &item.id;
        let path = match item.kind() {
            Kind::Album => self.catalog(&format!("albums/{id}/tracks"))?,
            Kind::Playlist => self.catalog(&format!("playlists/{id}/tracks"))?,
            Kind::Artist => self.catalog(&format!("artists/{id}/albums"))?,
            Kind::LibraryAlbum => format!("/v1/me/library/albums/{id}/tracks"),
            Kind::LibraryPlaylist => format!("/v1/me/library/playlists/{id}/tracks"),
            Kind::LibraryArtist => format!("/v1/me/library/artists/{id}/albums"),
            Kind::Song | Kind::LibrarySong | Kind::Station => return Ok(Vec::new()),
        };
        let query: &[(&str, &str)] = if item.kind().is_library() {
            &[("include", "catalog")]
        } else {
            &[]
        };
        self.get_all(&path, query)
    }

    pub fn library_playlists(&mut self) -> Result<Vec<Item>> {
        self.get_all("/v1/me/library/playlists", &[("limit", "100")])
    }

    pub fn library_albums(&mut self) -> Result<Vec<Item>> {
        self.get_all("/v1/me/library/albums", &[("limit", "100")])
    }

    pub fn library_artists(&mut self) -> Result<Vec<Item>> {
        self.get_all("/v1/me/library/artists", &[("limit", "100")])
    }

    pub fn library_songs(&mut self) -> Result<Vec<Item>> {
        self.get_all("/v1/me/library/songs", &[("limit", "100")])
    }

    pub fn recently_played(&mut self) -> Result<Vec<Section>> {
        let recent = self.get("/v1/me/recent/played", &[("limit", "10")])?;
        let tracks = self.get("/v1/me/recent/played/tracks", &[("limit", "30")])?;
        let mut out = Vec::new();
        for (title, body) in [("Recently Played", &recent), ("Recent Tracks", &tracks)] {
            let items = model::items_from_data(body);
            if !items.is_empty() {
                out.push(Section {
                    title: title.into(),
                    items,
                });
            }
        }
        Ok(out)
    }

    pub fn recommendations(&mut self) -> Result<Vec<Section>> {
        let body = self.get("/v1/me/recommendations", &[("limit", "10")])?;
        let mut shelves = model::sections_from_recommendations(&body);
        if let Ok(heavy) = self.get("/v1/me/history/heavy-rotation", &[("limit", "10")]) {
            let items = model::items_from_data(&heavy);
            if !items.is_empty() {
                shelves.push(Section {
                    title: "Heavy Rotation".into(),
                    items,
                });
            }
        }
        Ok(shelves)
    }

    /// An artist's page: top songs, latest release, albums, singles,
    /// appearances, playlists and similar artists. A library artist is shown
    /// through its catalog twin, with what the listener owns first.
    pub fn artist_page(&mut self, artist: &Item) -> Result<Vec<Section>> {
        let mut sections = Vec::new();
        let catalog_id = match artist.kind() {
            Kind::Artist => Some(artist.id.clone()),
            Kind::LibraryArtist => {
                let owned = self.children(artist)?;
                if !owned.is_empty() {
                    sections.push(Section {
                        title: "In Your Library".into(),
                        items: owned,
                    });
                }
                match artist.catalog_id.clone() {
                    Some(id) => Some(id),
                    None => self
                        .get(
                            &format!("/v1/me/library/artists/{}/catalog", artist.id),
                            &[],
                        )
                        .ok()
                        .and_then(|b| model::items_from_data(&b).into_iter().next())
                        .map(|i| i.id),
                }
            }
            _ => None,
        };
        if let Some(id) = catalog_id {
            let path = self.catalog(&format!("artists/{id}"))?;
            let views = model::ARTIST_VIEWS
                .iter()
                .map(|(k, _)| *k)
                .collect::<Vec<_>>()
                .join(",");
            let body = self.get(&path, &[("views", &views)])?;
            sections.extend(model::sections_from_artist_views(&body));
        }
        Ok(sections)
    }

    /// What Apple Music is playing most in this storefront.
    pub fn charts(&mut self) -> Result<Vec<Section>> {
        let path = self.catalog("charts")?;
        let body = self.get(
            &path,
            &[("types", "songs,albums,playlists"), ("limit", "25")],
        )?;
        Ok(model::sections_from_charts(&body))
    }

    /// The catalog song Music.app is most likely playing, for its artwork,
    /// its quality and the way to its album and artist.
    pub fn match_song(&mut self, name: &str, artist: &str, album: &str) -> Result<Option<Item>> {
        let path = self.catalog("search")?;
        let term = format!("{name} {artist}");
        let body = self.get(
            &path,
            &[("term", &term), ("types", "songs"), ("limit", "10")],
        )?;
        let songs = body
            .pointer("/results/songs")
            .map(model::items_from_data)
            .unwrap_or_default();
        Ok(model::best_match(&songs, name, artist, album).cloned())
    }

    /// The album and the artist a song belongs to.
    pub fn song_context(&mut self, song: &Item) -> Result<(Option<Item>, Option<Item>)> {
        let path = match song.kind() {
            Kind::LibrarySong => format!("/v1/me/library/songs/{}", song.id),
            _ => self.catalog(&format!("songs/{}", song.id))?,
        };
        let body = self.get(&path, &[("include", "albums,artists")])?;
        Ok((
            model::related(&body, "albums"),
            model::related(&body, "artists"),
        ))
    }

    /// Artwork bytes. The CDN is public; no token is sent.
    pub fn image(&self, url: &str) -> Result<Vec<u8>> {
        const MAX: u64 = 8 * 1024 * 1024;
        let mut resp = self
            .agent
            .get(url)
            .call()
            .with_context(|| format!("GET {url}"))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            bail!("artwork: HTTP {status}");
        }
        resp.body_mut()
            .with_config()
            .limit(MAX)
            .read_to_vec()
            .context("reading artwork")
    }

    // ---- managing ---------------------------------------------------------

    /// Add catalog items to the library. Items with no catalog identity
    /// (uploads, items already in the library) are skipped.
    pub fn add_to_library(&mut self, items: &[Item]) -> Result<usize> {
        let query = library_add_query(items);
        if query.is_empty() {
            return Ok(0);
        }
        let q: Vec<(&str, &str)> = query
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        self.send("POST", "/v1/me/library", &q, None)?;
        Ok(query.iter().map(|(_, v)| v.split(',').count()).sum())
    }

    /// Create a library playlist, optionally seeded with songs.
    pub fn create_playlist(
        &mut self,
        name: &str,
        description: &str,
        songs: &[Item],
    ) -> Result<Item> {
        let body = json!({
            "attributes": {"name": name, "description": description},
            "relationships": {"tracks": {"data": track_refs(songs)}},
        });
        let resp = self.send("POST", "/v1/me/library/playlists", &[], Some(&body))?;
        model::items_from_data(&resp)
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("Apple Music created the playlist but did not return it"))
    }

    /// Append songs to a library playlist the listener owns.
    pub fn add_to_playlist(&mut self, playlist: &Item, songs: &[Item]) -> Result<()> {
        if playlist.kind() != Kind::LibraryPlaylist {
            bail!("only your own library playlists can be edited");
        }
        let data = track_refs(songs);
        if data.is_empty() {
            return Ok(());
        }
        let path = format!("/v1/me/library/playlists/{}/tracks", playlist.id);
        self.send("POST", &path, &[], Some(&json!({ "data": data })))?;
        Ok(())
    }

    pub fn rate(&mut self, item: &Item, rating: Rating) -> Result<()> {
        let (kind, id) = match item.kind() {
            Kind::Song => ("songs", item.id.clone()),
            Kind::LibrarySong => ("library-songs", item.id.clone()),
            Kind::Album => ("albums", item.id.clone()),
            Kind::LibraryAlbum => ("library-albums", item.id.clone()),
            Kind::Playlist => ("playlists", item.id.clone()),
            Kind::LibraryPlaylist => ("library-playlists", item.id.clone()),
            _ => bail!("{} cannot be rated", item.kind().tag()),
        };
        let path = format!("/v1/me/ratings/{kind}/{id}");
        match rating {
            Rating::Clear => self.send("DELETE", &path, &[], None).map(|_| ()),
            Rating::Love | Rating::Dislike => {
                let value = if rating == Rating::Love { 1 } else { -1 };
                let body = json!({"type": "rating", "attributes": {"value": value}});
                self.send("PUT", &path, &[], Some(&body)).map(|_| ())
            }
        }
    }
}

fn split_next(next: &str) -> (String, Vec<(String, String)>) {
    match Url::parse(&format!("{ROOT}{next}")) {
        Ok(u) => (
            u.path().to_string(),
            u.query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect(),
        ),
        Err(_) => (next.to_string(), Vec::new()),
    }
}

/// `ids[songs]=a,b&ids[albums]=c` for the items that have a catalog identity.
fn library_add_query(items: &[Item]) -> Vec<(String, String)> {
    let mut groups: Vec<(&'static str, Vec<String>)> = Vec::new();
    for item in items {
        let Some(id) = item.catalog_ref() else {
            continue;
        };
        let ty = match item.kind() {
            Kind::Song | Kind::LibrarySong => "songs",
            Kind::Album | Kind::LibraryAlbum => "albums",
            Kind::Playlist | Kind::LibraryPlaylist => "playlists",
            _ => continue,
        };
        match groups.iter_mut().find(|(t, _)| *t == ty) {
            Some((_, ids)) if !ids.iter().any(|x| x == id) => ids.push(id.to_string()),
            Some(_) => {}
            None => groups.push((ty, vec![id.to_string()])),
        }
    }
    groups
        .into_iter()
        .map(|(ty, ids)| (format!("ids[{ty}]"), ids.join(",")))
        .collect()
}

/// Playlist track references: library songs by library id, catalog songs by
/// catalog id, each with its own type.
fn track_refs(songs: &[Item]) -> Vec<Value> {
    songs
        .iter()
        .filter(|s| s.kind().is_song())
        .map(|s| json!({"id": s.id, "type": s.kind().api_type()}))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, kind: Kind, catalog: Option<&str>) -> Item {
        Item {
            id: id.into(),
            kind: Some(kind),
            catalog_id: catalog.map(str::to_string),
            ..Item::default()
        }
    }

    #[test]
    fn library_add_groups_by_type_and_skips_uploads() {
        let q = library_add_query(&[
            item("1", Kind::Song, None),
            item("2", Kind::Song, None),
            item("1", Kind::Song, None),
            item("a", Kind::Album, None),
            item("i.x", Kind::LibrarySong, Some("3")),
            item("i.upload", Kind::LibrarySong, None),
            item("art", Kind::Artist, None),
        ]);
        assert_eq!(
            q,
            vec![
                ("ids[songs]".to_string(), "1,2,3".to_string()),
                ("ids[albums]".to_string(), "a".to_string()),
            ]
        );
    }

    #[test]
    fn playlist_refs_keep_library_and_catalog_types() {
        let refs = track_refs(&[
            item("i.1", Kind::LibrarySong, None),
            item("9", Kind::Song, None),
            item("al", Kind::Album, None),
        ]);
        assert_eq!(
            refs,
            vec![
                json!({"id": "i.1", "type": "library-songs"}),
                json!({"id": "9", "type": "songs"}),
            ]
        );
    }

    #[test]
    fn next_links_split_into_path_and_query() {
        let (path, q) = split_next("/v1/me/library/songs?offset=100&limit=100");
        assert_eq!(path, "/v1/me/library/songs");
        assert_eq!(
            q,
            vec![
                ("offset".into(), "100".into()),
                ("limit".into(), "100".into())
            ]
        );
    }
}
