# STAR/TUNES

Apple Music for STAR/AMP: browse, search and manage the Apple Music catalog
and library from STAR/AMP's panels, and play it at the highest quality
Apple allows.

Apple Music streams are FairPlay-protected, and the only thing that may
decode them is Apple's own player. STAR/TUNES never touches the protected
stream. It drives **Music.app on the Mac** through a small helper reached
over SSH, and reads the catalog and library through the **Apple Music API**
with your MusicKit key.

## Two routes, switchable (`o` in the panels, or `startunes route`)

| Route | Path | Quality |
|---|---|---|
| **native** (default) | Music.app → the Mac's own output or DAC | Lossless up to 24/192 Hi-Res, Dolby Atmos |
| **airplay** | Music.app → AirPlay → `STAR/TUNES` receiver on the Linux host → STAR/AMP (EQ, visualizer, SSH audio) | ALAC 16/44.1 lossless (AirPlay's ceiling) |

## Setup

1. **MusicKit key.** In the Apple Developer portal, go to Certificates,
   Identifiers & Profiles → Keys and create a key with *Media Services
   (MusicKit)* enabled. Download the `.p8` file (you get only one chance)
   and note the Key ID and your Team ID.

       startunes setup --team-id ABCDE12345 --key-id XYZ9876543 --key-file ~/AuthKey_XYZ9876543.p8

   The key's path and IDs go in `credentials.toml` (mode 0600). The key
   itself stays where you put it.

2. **Sign in.** `startunes login` opens a loopback page that signs in with
   Apple through MusicKit JS and saves the Music User Token. Use
   `--no-browser` to print the URL instead.

3. **The Mac helper.** Build STAR/TUNES on the Mac, then point the Linux
   side at it in `~/.config/startunes/config.toml`:

       [engine]
       host = "mac"   # an ssh name; BatchMode, so key auth only
       executable = "~/projects/star/startunes/target/release/startunes"

   Run `startunes helper --authorize` once in a terminal on the Mac, so
   macOS asks to let it control Music.app (Privacy & Security →
   Automation).

4. **Music.app settings** (on the Mac): Settings → General → *Sync
   Library* on. Settings → Playback → Audio Quality → *Lossless* or *Hi-Res
   Lossless* for both streaming and downloads. Hi-Res above 48 kHz needs an
   external DAC, with Audio MIDI Setup set to match.

5. **AirPlay route** (Linux host, optional): `sudo pacman -S shairport-sync
   nqptp && sudo systemctl enable --now nqptp`. Then `startunes airplay`
   runs the receiver (`--wav -` streams it as WAV to stdout).

`startunes doctor` checks each step.

## Notes

- Music.app can play only what is in your library. Playing a catalog song
  or album first adds it to your library through the API, then waits for
  Music.app to sync it (`[catalog] add_to_library_on_play`,
  `sync_wait_secs`).
- The queue is a playlist named `STAR/TUNES` that STAR/TUNES rewrites each
  time it plays something.

## Building on a Mac without GitHub access

starcore and the patched crossterm are git dependencies. If the Mac cannot
fetch them, vendor them on a machine that can and copy them over:

    cargo vendor --locked vendor > cargo-vendor.toml   # strip any banner lines
    # copy vendor/ to the Mac checkout, and cargo-vendor.toml to .cargo/config.toml
    # with `directory` set to the absolute path of vendor/
    cargo build --release --offline --locked

Both paths are in `.gitignore`.
