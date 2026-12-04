// STAR/TUNES Music.app driver (JavaScript for Automation).
//
// Run as: osascript -l JavaScript -e <this> <op> <json-args>
// Prints one JSON value. Errors are thrown and reach stderr.
//
// Arguments always arrive through argv and are parsed as JSON; nothing the
// caller sends is ever spliced into script text.

const QUEUE = 'STAR/TUNES';

function music() {
  return Application('Music');
}

function safe(f, fallback) {
  try {
    const v = f();
    return v === undefined ? fallback : v;
  } catch (e) {
    return fallback;
  }
}

function trackInfo(t) {
  return {
    name: String(safe(() => t.name(), '') || ''),
    artist: String(safe(() => t.artist(), '') || ''),
    album: String(safe(() => t.album(), '') || ''),
    duration: Number(safe(() => t.duration(), 0)) || 0,
    bit_rate: Math.round(Number(safe(() => t.bitRate(), 0)) || 0),
    sample_rate: Math.round(Number(safe(() => t.sampleRate(), 0)) || 0),
    kind: String(safe(() => t.kind(), '') || ''),
    loved: safe(() => t.favorited(), safe(() => t.loved(), false)),
  };
}

function devices(M) {
  return safe(() => M.airplayDevices(), []).map((d) => ({
    name: safe(() => d.name(), ''),
    kind: safe(() => d.kind(), ''),
    available: safe(() => d.available(), false),
    selected: safe(() => d.selected(), false),
    active: safe(() => d.active(), false),
  }));
}

function status() {
  const M = music();
  if (!M.running()) {
    return { running: false };
  }
  const state = safe(() => M.playerState(), 'stopped');
  const track = state === 'stopped' ? null : safe(() => trackInfo(M.currentTrack()), null);
  return {
    running: true,
    state: state,
    track: track,
    position: Number(safe(() => M.playerPosition(), 0)) || 0,
    volume: Math.round(Number(safe(() => M.soundVolume(), 0)) || 0),
    shuffle: safe(() => M.shuffleEnabled(), false),
    repeat: safe(() => M.songRepeat(), 'off'),
    playlist: safe(() => M.currentPlaylist().name(), ''),
    outputs: devices(M).filter((d) => d.selected).map((d) => d.name),
  };
}

// Point Music.app at exactly one output: the Mac itself ("computer") for
// the native route, or the named AirPlay receiver.
function route(args) {
  const M = music();
  // A receiver that has just started takes a few seconds to be announced
  // over Bonjour, so an AirPlay target is waited for rather than refused.
  const local = args.route === 'native' || args.route === 'stream';
  const wait = local ? 0 : (args.wait || 20);
  let all = [];
  let target = null;
  for (let tried = 0; ; tried++) {
    all = M.airplayDevices();
    for (const d of all) {
      const kind = safe(() => d.kind(), '');
      const name = safe(() => d.name(), '');
      if (local ? kind === 'computer' : name === args.receiver) {
        target = d;
        break;
      }
    }
    if (target || tried >= wait) break;
    delay(1);
  }
  if (!target) {
    if (local) throw new Error('Music.app lists no local output');
    const seen = all.map((d) => safe(() => d.name(), '?')).join(', ');
    throw new Error(`AirPlay receiver "${args.receiver}" is not visible to Music.app (sees: ${seen})`);
  }
  if (!safe(() => target.available(), true)) {
    throw new Error(`"${safe(() => target.name(), '?')}" is listed but not available`);
  }
  // Select the target before deselecting the rest: Music.app refuses to
  // leave no output selected.
  target.selected = true;
  for (const d of all) {
    if (safe(() => d.name(), '') !== safe(() => target.name(), '')) {
      safe(() => {
        d.selected = false;
      });
    }
  }
  // On the stream route the volume is STAR/AMP's: Music.app's must be
  // unity, or every sample it sends is scaled.
  // Music.app's own EQ would alter it too.
  if (args.route === 'stream') {
    safe(() => { M.soundVolume = 100; });
    safe(() => { if (M.eqEnabled()) M.eqEnabled = false; });
  }
  return devices(M).filter((d) => d.selected).map((d) => d.name);
}

function norm(s) {
  return String(s || '')
    .toLowerCase()
    .normalize('NFKD')
    .replace(/[̀-ͯ]/g, '')
    .replace(/\s*[\(\[][^\)\]]*(remaster|version|edit|mono|stereo|live|feat|with|bonus)[^\)\]]*[\)\]]/g, '')
    .replace(/[^a-z0-9]+/g, ' ')
    .trim();
}

// The library track best matching a reference, or null.
//
// Exact name+artist first (fast `whose`), then Music's own search with a
// score: artist and album agreement and a duration within a few seconds.
function find(M, ref) {
  const lib = M.libraryPlaylists[0];
  const want = ref.duration_ms ? ref.duration_ms / 1000 : 0;
  const score = (t) => {
    let s = 0;
    const name = norm(safe(() => t.name(), ''));
    const artist = norm(safe(() => t.artist(), ''));
    const wantArtist = norm(ref.artist);
    if (name === norm(ref.name)) s += 4;
    if (artist === wantArtist) s += 3;
    else if (artist && wantArtist && (artist.includes(wantArtist) || wantArtist.includes(artist))) s += 2;
    if (ref.album && norm(safe(() => t.album(), '')) === norm(ref.album)) s += 2;
    if (want) {
      const d = Math.abs(safe(() => t.duration(), 0) - want);
      if (d < 3) s += 2;
      else if (d > 15) s -= 3;
    }
    return s;
  };
  const pick = (cands) => {
    let best = null;
    let bestScore = 4; // at least the name must match
    for (const t of cands) {
      const s = score(t);
      if (s > bestScore) {
        best = t;
        bestScore = s;
      }
    }
    return best;
  };
  // Only these lookup forms work in Music.app's scripting: a `whose` on more
  // than one property, and `search` with `only`, both fail with "Can't
  // convert types". Name first (fast), then Music's own search, scored.
  const tries = [
    () => lib.tracks.whose({ name: ref.name })(),
    () => lib.search({ for: `${ref.name} ${ref.artist}` }),
    () => lib.search({ for: ref.name }),
  ];
  const bare = norm(ref.name);
  if (bare && bare !== String(ref.name).toLowerCase()) {
    tries.push(() => lib.search({ for: `${bare} ${norm(ref.artist)}` }));
  }
  for (const t of tries) {
    const hit = pick(safe(t, []) || []);
    if (hit) return hit;
  }
  return null;
}

function resolve(args) {
  const M = music();
  return args.tracks.map((ref) => find(M, ref) !== null);
}

// Run one step, naming it in the error if Music.app refuses: "Can't convert
// types" alone does not say which call it was.
function step(what, f) {
  try {
    return f();
  } catch (e) {
    throw new Error(`${what}: ${e.message}`);
  }
}

function queuePlaylist(M) {
  for (const p of safe(() => M.userPlaylists.whose({ name: QUEUE })(), [])) {
    safe(() => p.delete());
  }
  // `make`, not `UserPlaylist()` + `push`: the latter fails in Music.app
  // with "Can't convert types".
  return step('creating the STAR/TUNES playlist', () =>
    M.make({ new: 'userPlaylist', withProperties: { name: QUEUE } }));
}

// Rebuild the STAR/TUNES playlist from references and play from `start`.
// Playback begins as soon as the starting track is in place; the rest is
// appended while it plays.
function queue(args) {
  const M = music();
  const pl = queuePlaylist(M);
  const missing = [];
  let added = 0;
  let startIndex = -1;
  let started = false;
  for (let i = 0; i < args.tracks.length; i++) {
    const t = find(M, args.tracks[i]);
    if (!t) {
      missing.push(i);
      continue;
    }
    step(`adding "${args.tracks[i].name}" to STAR/TUNES`, () => M.duplicate(t, { to: pl }));
    added++;
    if (!started && i >= args.start) {
      startIndex = added;
      step('starting playback', () => M.play(pl.tracks[startIndex - 1]));
      started = true;
    }
  }
  if (!started && added > 0) {
    step('starting playback', () => M.play(pl.tracks[0]));
    started = true;
  }
  return { added: added, missing: missing, playing: started };
}

function playPlaylist(args) {
  const M = music();
  const pl = safe(() => M.userPlaylists.whose({ name: args.name })(), [])[0];
  if (!pl) throw new Error(`no playlist named "${args.name}" in Music.app`);
  const tracks = pl.tracks;
  const n = safe(() => tracks.length, 0);
  if (n === 0) throw new Error(`playlist "${args.name}" is empty in Music.app`);
  M.play(tracks[Math.min(args.start || 0, n - 1)]);
  return { tracks: n };
}

function playlistTracks(args) {
  const M = music();
  const pl = safe(() => M.userPlaylists.whose({ name: args.name })(), [])[0];
  if (!pl) throw new Error(`no playlist named "${args.name}" in Music.app`);
  const t = pl.tracks;
  // Whole columns at once: one Apple event each, not one per track.
  const names = safe(() => t.name(), []);
  const artists = safe(() => t.artist(), []);
  const albums = safe(() => t.album(), []);
  const durations = safe(() => t.duration(), []);
  return names.map((n, i) => ({
    name: String(n || ''),
    artist: String(artists[i] || ''),
    album: String(albums[i] || ''),
    duration_ms: Math.round((Number(durations[i]) || 0) * 1000),
  }));
}

function upNext(args) {
  const M = music();
  if (!M.running()) return [];
  const pl = safe(() => M.currentPlaylist(), null);
  if (!pl) return [];
  const cur = safe(() => M.currentTrack().index(), 1);
  const tracks = safe(() => pl.tracks(), []);
  const out = [];
  for (let i = cur; i < tracks.length && out.length < (args.limit || 20); i++) {
    const t = tracks[i];
    out.push({ name: safe(() => t.name(), ''), artist: safe(() => t.artist(), ''), album: safe(() => t.album(), ''), duration_ms: Math.round(safe(() => t.duration(), 0) * 1000) });
  }
  return out;
}

function run(argv) {
  const op = argv[0];
  const args = argv.length > 1 && argv[1] ? JSON.parse(argv[1]) : {};
  const M = () => music();
  let result;
  switch (op) {
    case 'status': result = status(); break;
    case 'devices': result = M().running() ? devices(M()) : []; break;
    case 'play': M().play(); result = null; break;
    case 'pause': M().pause(); result = null; break;
    case 'play_pause': M().playpause(); result = null; break;
    case 'stop': M().stop(); result = null; break;
    case 'next': M().nextTrack(); result = null; break;
    case 'previous': M().previousTrack(); result = null; break;
    case 'seek': M().playerPosition = Math.max(0, Number(args.seconds) || 0); result = null; break;
    case 'volume': M().soundVolume = Math.max(0, Math.min(100, Math.round(Number(args.percent) || 0))); result = null; break;
    case 'shuffle': M().shuffleEnabled = !!args.on; result = null; break;
    case 'repeat': M().songRepeat = args.mode; result = null; break;
    case 'love': M().currentTrack().favorited = !!args.on; result = null; break;
    case 'route': result = route(args); break;
    case 'resolve': result = resolve(args); break;
    case 'queue': result = queue(args); break;
    case 'play_playlist': result = playPlaylist(args); break;
    case 'up_next': result = upNext(args); break;
    case 'playlist_tracks': result = playlistTracks(args); break;
    default: throw new Error(`unknown op ${op}`);
  }
  return JSON.stringify(result === undefined ? null : result);
}
