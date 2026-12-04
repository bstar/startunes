//! The AirPlay route: Music.app → STAR/TUNES receiver → STAR/AMP.
//!
//! `shairport-sync` (from the distribution, with `nqptp` for AirPlay 2) is
//! the receiver; it is the decoder of the ALAC stream Music.app sends to any
//! AirPlay speaker. It runs as this process's child with its stdout backend,
//! and its PCM is handed to STAR/AMP as a live source, so Apple Music passes
//! through STAR/AMP's EQ, ReplayGain-free volume, visualizer and SSH audio
//! like any other track.
//!
//! AirPlay delivers 16-bit/44.1 kHz stereo. That is the ceiling of this
//! route; the native route plays Hi-Res Lossless on the Mac.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use crossbeam_channel::{bounded, Receiver as Rx, RecvTimeoutError};

use crate::config::AirplayConfig;

/// What the receiver delivers. Fixed by AirPlay itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    pub rate: u32,
    pub channels: u16,
    pub bits: u16,
}

pub const FORMAT: Format = Format {
    rate: 44_100,
    channels: 2,
    bits: 16,
};

/// Interleaved frames per block handed to the consumer: about 23 ms.
pub const BLOCK_FRAMES: usize = 1024;
/// Blocks buffered between the receiver and a slow consumer (~3 s).
const QUEUE_BLOCKS: usize = 128;

pub enum Block {
    /// Interleaved signed 16-bit samples.
    Pcm(Vec<i16>),
    /// The receiver stopped; carries its last error output.
    Ended(String),
}

/// A running receiver.
pub struct Receiver {
    child: Child,
    blocks: Rx<Block>,
    _config: tempfile_like::TempConfig,
}

impl Receiver {
    pub fn start(cfg: &AirplayConfig) -> Result<Self> {
        let config = tempfile_like::TempConfig::new(&shairport_config(cfg))?;
        let mut cmd = Command::new(&cfg.shairport);
        cmd.arg("-c")
            .arg(config.path())
            .args(["-a", &cfg.name, "-o", "stdout"])
            .args(&cfg.extra_args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().with_context(|| {
            format!(
                "starting {} (install the shairport-sync and nqptp packages, and enable nqptp.service)",
                cfg.shairport
            )
        })?;
        let mut stdout = child.stdout.take().expect("piped");
        let mut stderr = child.stderr.take().expect("piped");

        let last_err = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        {
            let last_err = std::sync::Arc::clone(&last_err);
            std::thread::spawn(move || {
                let mut text = String::new();
                let _ = stderr.read_to_string(&mut text);
                for line in text.lines().filter(|l| !l.trim().is_empty()) {
                    tracing::info!(target: "startunes::airplay", "shairport-sync: {line}");
                }
                *last_err.lock().unwrap() = text.lines().last().unwrap_or_default().to_string();
            });
        }

        let (tx, rx) = bounded(QUEUE_BLOCKS);
        std::thread::spawn(move || {
            let bytes_per_block = BLOCK_FRAMES * FORMAT.channels as usize * 2;
            let mut buf = vec![0u8; bytes_per_block];
            let mut tap = Tap::open();
            loop {
                match read_full(&mut stdout, &mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        tap.write(&buf[..n - n % 4]);
                        let samples = bytes_to_i16(&buf[..n - n % 4]);
                        if tx.send(Block::Pcm(samples)).is_err() {
                            return;
                        }
                    }
                    Err(_) => break,
                }
            }
            std::thread::sleep(Duration::from_millis(100));
            let _ = tx.send(Block::Ended(last_err.lock().unwrap().clone()));
        });

        Ok(Self {
            child,
            blocks: rx,
            _config: config,
        })
    }

    pub fn format(&self) -> Format {
        FORMAT
    }

    /// The next block, or `Ok(None)` when nothing arrived within `timeout`:
    /// Music.app is paused or playing elsewhere, and the consumer should
    /// treat it as silence rather than an end.
    pub fn next_block(&self, timeout: Duration) -> Result<Option<Vec<i16>>> {
        match self.blocks.recv_timeout(timeout) {
            Ok(Block::Pcm(p)) => Ok(Some(p)),
            Ok(Block::Ended(err)) => bail!(
                "the AirPlay receiver stopped{}",
                if err.is_empty() {
                    String::new()
                } else {
                    format!(": {err}")
                }
            ),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => bail!("the AirPlay receiver stopped"),
        }
    }

    /// Discard everything buffered, so playback resumes at the live edge.
    pub fn drain(&self) {
        while self.blocks.try_recv().is_ok() {}
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The first seconds of sound each receiver gets, exactly as shairport-sync
/// wrote it, kept as `airplay-tap.wav` in the log directory: what Music.app
/// sent, before STAR/AMP touched it, for when "it sounds wrong" needs an
/// answer. Silence before the music starts is not counted. Best effort.
struct Tap {
    file: Option<std::fs::File>,
    left: usize,
    path: PathBuf,
}

impl Tap {
    const SECONDS: usize = 20;

    fn open() -> Self {
        let path = crate::config::PATHS
            .log_dir()
            .map(|d| d.join("airplay-tap.wav"))
            .unwrap_or_default();
        Self {
            file: None,
            left: Self::SECONDS * FORMAT.rate as usize * usize::from(FORMAT.channels) * 2,
            path,
        }
    }

    fn write(&mut self, bytes: &[u8]) {
        if self.left == 0 || self.path.as_os_str().is_empty() {
            return;
        }
        if self.file.is_none() {
            if bytes.iter().all(|b| *b == 0) {
                return;
            }
            if let Some(dir) = self.path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let Ok(mut f) = std::fs::File::create(&self.path) else {
                self.left = 0;
                return;
            };
            let mut h = wav_stream_header(FORMAT);
            let data = self.left as u32;
            h[4..8].copy_from_slice(&(data + 36).to_le_bytes());
            h[40..44].copy_from_slice(&data.to_le_bytes());
            let _ = f.write_all(&h);
            self.file = Some(f);
        }
        let n = bytes.len().min(self.left);
        if let Some(f) = self.file.as_mut() {
            let _ = f.write_all(&bytes[..n]);
        }
        self.left -= n;
        if self.left == 0 {
            self.file = None;
            tracing::info!(target: "startunes::airplay", "wrote {}", self.path.display());
        }
    }
}

fn read_full(r: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

fn bytes_to_i16(b: &[u8]) -> Vec<i16> {
    b.as_chunks::<2>()
        .0
        .iter()
        .map(|c| i16::from_le_bytes(*c))
        .collect()
}

/// A shairport-sync configuration of startunes' own, so a system-wide
/// `/etc/shairport-sync.conf` (perhaps for a real speaker on this machine)
/// is never read and never changed.
pub fn shairport_config(cfg: &AirplayConfig) -> String {
    let name = cfg.name.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "// Generated by startunes; not read from or written to /etc.\n\
         general = {{\n  name = \"{name}\";\n  output_backend = \"stdout\";\n  \
         interpolation = \"soxr\";\n  ignore_volume_control = \"yes\";\n}};\n\
         sessioncontrol = {{\n  allow_session_interruption = \"yes\";\n  session_timeout = 60;\n}};\n\
         // Pinned to FORMAT: for AirPlay 2 the stdout back end otherwise\n\
         // writes S32_LE at 48 kHz, which read as 16/44.1 is static at the\n\
         // wrong speed.\n\
         stdout = {{\n  output_rate = {rate};\n  output_format = \"S16_LE\";\n}};\n",
        rate = FORMAT.rate
    )
}

/// A RIFF/WAVE header for an unbounded stream: the sizes are the largest
/// values the fields hold, which every streaming WAV reader treats as
/// "until EOF".
pub fn wav_stream_header(f: Format) -> [u8; 44] {
    let block_align = f.channels * f.bits / 8;
    let byte_rate = f.rate * block_align as u32;
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    h[8..12].copy_from_slice(b"WAVE");
    h[12..16].copy_from_slice(b"fmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes());
    h[22..24].copy_from_slice(&f.channels.to_le_bytes());
    h[24..28].copy_from_slice(&f.rate.to_le_bytes());
    h[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    h[32..34].copy_from_slice(&block_align.to_le_bytes());
    h[34..36].copy_from_slice(&f.bits.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&(u32::MAX - 36).to_le_bytes());
    h
}

/// Write the receiver's audio as one endless WAV stream, inserting silence
/// while Music.app is paused so a consumer's clock keeps running.
pub fn pump_wav(rx: &Receiver, out: &mut impl Write) -> Result<()> {
    out.write_all(&wav_stream_header(rx.format()))?;
    let silence = vec![0u8; BLOCK_FRAMES * FORMAT.channels as usize * 2];
    let block_time = Duration::from_secs_f64(BLOCK_FRAMES as f64 / FORMAT.rate as f64);
    loop {
        match rx.next_block(block_time * 4)? {
            Some(samples) => {
                let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
                out.write_all(&bytes)?;
            }
            None => out.write_all(&silence)?,
        }
        out.flush()?;
    }
}

/// The FIFO a non-integrated consumer can open, in startunes' runtime dir.
pub fn default_fifo() -> Result<PathBuf> {
    Ok(crate::config::PATHS.runtime_dir()?.join("airplay.wav"))
}

/// A private temporary file for the generated configuration.
mod tempfile_like {
    use std::path::{Path, PathBuf};

    use anyhow::Result;

    pub struct TempConfig(PathBuf);

    impl TempConfig {
        pub fn new(text: &str) -> Result<Self> {
            let dir = crate::config::PATHS
                .runtime_dir()
                .unwrap_or_else(|_| std::env::temp_dir());
            std::fs::create_dir_all(&dir)?;
            let path = dir.join(format!("shairport-{}.conf", std::process::id()));
            starcore::fs::write_private(&path, text.as_bytes())?;
            Ok(Self(path))
        }

        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempConfig {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_describes_16_bit_stereo_44k1() {
        let h = wav_stream_header(FORMAT);
        assert_eq!(&h[0..4], b"RIFF");
        assert_eq!(u16::from_le_bytes([h[22], h[23]]), 2);
        assert_eq!(u32::from_le_bytes([h[24], h[25], h[26], h[27]]), 44_100);
        assert_eq!(u32::from_le_bytes([h[28], h[29], h[30], h[31]]), 176_400);
        assert_eq!(u16::from_le_bytes([h[32], h[33]]), 4);
        assert_eq!(u16::from_le_bytes([h[34], h[35]]), 16);
    }

    #[test]
    fn generated_config_escapes_the_name_and_uses_stdout() {
        let c = shairport_config(&AirplayConfig {
            name: "My \"Den\"".into(),
            ..AirplayConfig::default()
        });
        assert!(c.contains(r#"name = "My \"Den\"";"#));
        assert!(c.contains(r#"output_backend = "stdout";"#));
        // What `FORMAT` says the bytes are, not the AirPlay 2 default.
        assert!(c.contains("output_rate = 44100;"));
        assert!(c.contains(r#"output_format = "S16_LE";"#));
    }

    #[test]
    fn pcm_is_little_endian() {
        assert_eq!(
            bytes_to_i16(&[0x01, 0x00, 0xff, 0xff, 0x00, 0x80]),
            vec![1, -1, i16::MIN]
        );
    }

    #[test]
    fn a_fake_receiver_streams_blocks_then_reports_its_end() {
        // A stand-in shairport-sync: two blocks of a ramp, then an error.
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-shairport");
        std::fs::write(
            &script,
            "#!/bin/sh\nhead -c 8192 /dev/zero\necho 'fake: receiver gone' >&2\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let rx = Receiver::start(&AirplayConfig {
            shairport: script.to_string_lossy().into(),
            ..AirplayConfig::default()
        })
        .unwrap();
        let mut samples = 0;
        let err = loop {
            match rx.next_block(Duration::from_secs(5)) {
                Ok(Some(b)) => samples += b.len(),
                Ok(None) => panic!("timed out"),
                Err(e) => break e.to_string(),
            }
        };
        assert_eq!(samples, 8192 / 2);
        assert!(err.contains("receiver gone"), "{err}");
    }
}
