//! The capture route: Music.app → BlackHole on the Mac → SSH → STAR/AMP.
//!
//! Music.app plays to the Mac's default output, which this route points at
//! the BlackHole virtual device while it runs. `startunes capture`, on the
//! Mac, reads BlackHole's loopback input straight from the CoreAudio HAL (no
//! converter, no resampler: the device's own 32-bit float, which holds 24-bit
//! PCM exactly) and writes it to stdout in the small framed format below. On
//! this side [`Receiver`] runs that command over SSH and hands the frames to
//! STAR/AMP as a live source.
//!
//! Music.app does not switch the device's sample rate to the track's, so the
//! helper sets BlackHole's nominal rate to the playing track's rate (see
//! [`follow_rate`]) and the stream announces each change with a new format
//! frame.
//!
//! Wire format, after the 8-byte [`MAGIC`]: frames of one tag byte, then
//! - `F`: rate `u32`, channels `u16` — what the `P` frames after it carry;
//! - `P`: frame count `u32`, then that many interleaved `f32` frames;
//! - `E`: length `u32`, then UTF-8 text: why the capture stopped.
//!
//! All little-endian.

use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use crossbeam_channel::{bounded, Receiver as Rx, RecvTimeoutError, TrySendError};

pub const MAGIC: &[u8; 8] = b"STCAP01\n";

/// The capture device. BlackHole's 2-channel build.
pub const DEVICE: &str = "BlackHole 2ch";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    pub rate: u32,
    pub channels: u16,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    Format(Format),
    Pcm(Vec<f32>),
    End(String),
}

pub fn write_format(w: &mut impl Write, f: Format) -> std::io::Result<()> {
    let mut b = [0u8; 7];
    b[0] = b'F';
    b[1..5].copy_from_slice(&f.rate.to_le_bytes());
    b[5..7].copy_from_slice(&f.channels.to_le_bytes());
    w.write_all(&b)
}

pub fn write_pcm(w: &mut impl Write, channels: u16, samples: &[f32]) -> std::io::Result<()> {
    let frames = (samples.len() / usize::from(channels.max(1))) as u32;
    let mut b = Vec::with_capacity(5 + samples.len() * 4);
    b.push(b'P');
    b.extend_from_slice(&frames.to_le_bytes());
    for s in &samples[..frames as usize * usize::from(channels.max(1))] {
        b.extend_from_slice(&s.to_le_bytes());
    }
    w.write_all(&b)
}

pub fn write_end(w: &mut impl Write, why: &str) -> std::io::Result<()> {
    w.write_all(b"E")?;
    w.write_all(&(why.len() as u32).to_le_bytes())?;
    w.write_all(why.as_bytes())
}

/// Reads frames. `channels` of the last format frame sizes the PCM frames.
pub struct FrameReader<R> {
    inner: R,
    channels: u16,
}

impl<R: Read> FrameReader<R> {
    pub fn new(mut inner: R) -> Result<Self> {
        let mut magic = [0u8; 8];
        inner
            .read_exact(&mut magic)
            .context("reading the capture stream's header")?;
        if &magic != MAGIC {
            bail!(
                "not a capture stream (starts {:?})",
                String::from_utf8_lossy(&magic)
            );
        }
        Ok(Self { inner, channels: 0 })
    }

    /// The next frame, or `None` at a clean end of input.
    pub fn read_frame(&mut self) -> Result<Option<Frame>> {
        let mut tag = [0u8; 1];
        match self.inner.read(&mut tag) {
            Ok(0) => return Ok(None),
            Ok(_) => {}
            Err(e) => return Err(e.into()),
        }
        let mut u32b = [0u8; 4];
        match tag[0] {
            b'F' => {
                let mut b = [0u8; 6];
                self.inner.read_exact(&mut b)?;
                let f = Format {
                    rate: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                    channels: u16::from_le_bytes([b[4], b[5]]),
                };
                if f.channels == 0 || f.rate == 0 {
                    bail!("capture stream announced {f:?}");
                }
                self.channels = f.channels;
                Ok(Some(Frame::Format(f)))
            }
            b'P' => {
                if self.channels == 0 {
                    bail!("capture stream sent sound before its format");
                }
                self.inner.read_exact(&mut u32b)?;
                let n = u32::from_le_bytes(u32b) as usize * usize::from(self.channels);
                if n > 1 << 22 {
                    bail!("capture stream frame of {n} samples");
                }
                let mut raw = vec![0u8; n * 4];
                self.inner.read_exact(&mut raw)?;
                Ok(Some(Frame::Pcm(
                    raw.as_chunks::<4>()
                        .0
                        .iter()
                        .map(|c| f32::from_le_bytes(*c))
                        .collect(),
                )))
            }
            b'E' => {
                self.inner.read_exact(&mut u32b)?;
                let n = (u32::from_le_bytes(u32b) as usize).min(1 << 16);
                let mut text = vec![0u8; n];
                self.inner.read_exact(&mut text)?;
                Ok(Some(Frame::End(
                    String::from_utf8_lossy(&text).into_owned(),
                )))
            }
            t => bail!("capture stream: unknown frame tag {t:#x}"),
        }
    }
}

pub enum Block {
    Format(Format),
    Pcm(Vec<f32>),
    Ended(String),
}

/// Blocks buffered between the stream and a slow consumer. The Mac sends a
/// block per HAL cycle (about 10 ms); this is several seconds of them.
const QUEUE_BLOCKS: usize = 1024;

/// `startunes capture` on the Mac, over SSH.
pub struct Receiver {
    child: Child,
    blocks: Rx<Block>,
}

impl Receiver {
    pub fn start(
        host: &str,
        executable: &str,
        ssh_config: Option<&std::path::Path>,
    ) -> Result<Self> {
        let mut cmd = Command::new("ssh");
        cmd.args(["-T", "-o", "BatchMode=yes", "-o", "ServerAliveInterval=15"]);
        // Raw PCM does not compress; skip the work.
        cmd.args(["-o", "Compression=no"]);
        if let Some(cfg) = ssh_config {
            cmd.arg("-F").arg(cfg);
        }
        cmd.arg(host)
            .arg("--")
            .arg(format!("{executable} capture"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().context("starting ssh for the capture")?;
        let stdout = child.stdout.take().expect("piped");
        let mut stderr = child.stderr.take().expect("piped");

        let last_err = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        {
            let last_err = std::sync::Arc::clone(&last_err);
            std::thread::spawn(move || {
                let mut text = String::new();
                let _ = stderr.read_to_string(&mut text);
                for line in text.lines().filter(|l| !l.trim().is_empty()) {
                    tracing::warn!(target: "startunes::capture", "capture: {line}");
                }
                *last_err.lock().unwrap() = text.lines().last().unwrap_or_default().to_string();
            });
        }

        let (tx, rx) = bounded(QUEUE_BLOCKS);
        std::thread::spawn(move || {
            let why = match pump(std::io::BufReader::with_capacity(1 << 16, stdout), &tx) {
                Ok(Some(why)) => why,
                Ok(None) => {
                    std::thread::sleep(Duration::from_millis(100));
                    let e = last_err.lock().unwrap().clone();
                    if e.is_empty() {
                        "the capture stream closed".into()
                    } else {
                        e
                    }
                }
                Err(e) => format!("{e:#}"),
            };
            tracing::warn!(target: "startunes::capture", "capture ended: {why}");
            let _ = tx.send(Block::Ended(why));
        });

        Ok(Self { child, blocks: rx })
    }

    /// The next block, or `Ok(None)` when nothing arrived within `timeout`.
    pub fn next_block(&self, timeout: Duration) -> Result<Option<Block>> {
        match self.blocks.recv_timeout(timeout) {
            Ok(Block::Ended(why)) => bail!("the Mac capture stopped: {why}"),
            Ok(b) => Ok(Some(b)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => bail!("the Mac capture stopped"),
        }
    }

    /// Blocks waiting.
    pub fn queued(&self) -> usize {
        self.blocks.len()
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Frames to blocks until the stream ends. `Some(why)` when the Mac said.
fn pump(input: impl Read, tx: &crossbeam_channel::Sender<Block>) -> Result<Option<String>> {
    let mut r = FrameReader::new(input)?;
    let mut dropped = 0u64;
    while let Some(frame) = r.read_frame()? {
        let block = match frame {
            Frame::Format(f) => {
                tracing::info!(target: "startunes::capture", "capture format: {} Hz, {} ch", f.rate, f.channels);
                // A format change must not be lost to a full queue.
                if tx.send(Block::Format(f)).is_err() {
                    return Ok(None);
                }
                continue;
            }
            Frame::Pcm(p) => Block::Pcm(p),
            Frame::End(why) => return Ok(Some(why)),
        };
        match tx.try_send(block) {
            Ok(()) => {}
            // The consumer is behind by seconds: its clock is slower than
            // the Mac's, or it is not reading. Newest sound is dropped.
            Err(TrySendError::Full(_)) => {
                dropped += 1;
                if dropped.is_power_of_two() {
                    tracing::warn!(target: "startunes::capture", "capture: consumer behind, {dropped} blocks dropped");
                }
            }
            Err(TrySendError::Disconnected(_)) => return Ok(None),
        }
    }
    Ok(None)
}

/// Point BlackHole at `rate` if the capture route is running and it differs.
/// Called by the helper with the playing track's rate. A no-op elsewhere.
pub fn follow_rate(rate: u32) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        mac::follow_rate(rate)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = rate;
        Ok(())
    }
}

/// Put back the default output a capture that died without cleaning up left
/// pointed at BlackHole. A no-op elsewhere, or when there is nothing to undo.
pub fn restore_output() -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        mac::restore_if_stale()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(())
    }
}

/// Whether a `startunes capture` is running on this machine.
pub fn running() -> bool {
    #[cfg(target_os = "macos")]
    {
        mac::capture_running()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// `startunes capture`, run over SSH: start the capture app in the Mac's
/// login session and pass its stream to stdout until stdout closes.
///
/// macOS hands silence to a recorder it has not given microphone access,
/// and a process started over SSH cannot be given it. The STAR-TUNES
/// Capture app, launched through LaunchServices, can: it asks once, on the
/// Mac's screen.
pub fn relay() -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        mac::relay()
    }
    #[cfg(not(target_os = "macos"))]
    {
        bail!("capture runs on the Mac that plays Music.app")
    }
}

/// The capture itself: stream BlackHole to `out` until it closes.
pub fn run(out: impl Write + Send + 'static) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        mac::run(out)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = out;
        bail!("capture runs on the Mac that plays Music.app")
    }
}

#[cfg(target_os = "macos")]
mod mac {
    //! The CoreAudio HAL, declared by hand: a dozen calls, and no crate to
    //! vendor for the Mac's offline build.

    use std::collections::VecDeque;
    use std::ffi::c_void;
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Condvar, Mutex};
    use std::time::{Duration, Instant};

    use anyhow::{bail, Context, Result};

    use super::{write_end, write_format, write_pcm, Format, DEVICE, MAGIC};
    use crate::engine::server::log;
    use std::io::Read;
    use std::os::unix::net::UnixListener;
    use std::path::Path;
    use std::process::Command;

    type ObjectId = u32;

    #[repr(C)]
    struct Address {
        selector: u32,
        scope: u32,
        element: u32,
    }

    #[repr(C)]
    struct AudioBuffer {
        channels: u32,
        bytes: u32,
        data: *mut c_void,
    }

    #[repr(C)]
    struct AudioBufferList {
        count: u32,
        buffers: [AudioBuffer; 1],
    }

    type IoProc = extern "C" fn(
        ObjectId,
        *const c_void,
        *const AudioBufferList,
        *const c_void,
        *mut AudioBufferList,
        *const c_void,
        *mut c_void,
    ) -> i32;

    #[link(name = "CoreAudio", kind = "framework")]
    extern "C" {
        fn AudioObjectGetPropertyDataSize(
            obj: ObjectId,
            addr: *const Address,
            qsize: u32,
            q: *const c_void,
            size: *mut u32,
        ) -> i32;
        fn AudioObjectGetPropertyData(
            obj: ObjectId,
            addr: *const Address,
            qsize: u32,
            q: *const c_void,
            size: *mut u32,
            data: *mut c_void,
        ) -> i32;
        fn AudioObjectSetPropertyData(
            obj: ObjectId,
            addr: *const Address,
            qsize: u32,
            q: *const c_void,
            size: u32,
            data: *const c_void,
        ) -> i32;
        fn AudioDeviceCreateIOProcID(
            dev: ObjectId,
            proc_: IoProc,
            client: *mut c_void,
            id: *mut *mut c_void,
        ) -> i32;
        fn AudioDeviceDestroyIOProcID(dev: ObjectId, id: *mut c_void) -> i32;
        fn AudioDeviceStart(dev: ObjectId, id: *mut c_void) -> i32;
        fn AudioDeviceStop(dev: ObjectId, id: *mut c_void) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringGetCString(s: *const c_void, buf: *mut u8, len: isize, enc: u32) -> u8;
        fn CFRelease(o: *const c_void);
    }

    const fn fourcc(s: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*s)
    }

    const SYSTEM: ObjectId = 1;
    const GLOBAL: u32 = fourcc(b"glob");
    const INPUT: u32 = fourcc(b"inpt");
    const OUTPUT: u32 = fourcc(b"outp");
    const MAIN: u32 = 0;
    const DEVICES: u32 = fourcc(b"dev#");
    const DEFAULT_OUTPUT: u32 = fourcc(b"dOut");
    const NAME: u32 = fourcc(b"lnam");
    const UID: u32 = fourcc(b"uid ");
    const NOMINAL_RATE: u32 = fourcc(b"nsrt");
    const AVAILABLE_RATES: u32 = fourcc(b"nsr#");
    const STREAM_CONFIGURATION: u32 = fourcc(b"slay");
    const VOLUME: u32 = fourcc(b"volm");
    const UTF8: u32 = 0x0800_0100;

    fn addr(selector: u32, scope: u32) -> Address {
        Address {
            selector,
            scope,
            element: MAIN,
        }
    }

    fn get<T: Copy + Default>(obj: ObjectId, a: &Address) -> Result<T> {
        let mut v = T::default();
        let mut size = std::mem::size_of::<T>() as u32;
        let st = unsafe {
            AudioObjectGetPropertyData(
                obj,
                a,
                0,
                std::ptr::null(),
                &mut size,
                (&mut v as *mut T).cast(),
            )
        };
        if st != 0 {
            bail!("CoreAudio property {:#x} of {obj}: status {st}", a.selector);
        }
        Ok(v)
    }

    fn set<T: Copy>(obj: ObjectId, a: &Address, v: T) -> Result<()> {
        let st = unsafe {
            AudioObjectSetPropertyData(
                obj,
                a,
                0,
                std::ptr::null(),
                std::mem::size_of::<T>() as u32,
                (&v as *const T).cast(),
            )
        };
        if st != 0 {
            bail!(
                "setting CoreAudio property {:#x} of {obj}: status {st}",
                a.selector
            );
        }
        Ok(())
    }

    fn get_bytes(obj: ObjectId, a: &Address) -> Result<Vec<u8>> {
        let mut size = 0u32;
        let st = unsafe { AudioObjectGetPropertyDataSize(obj, a, 0, std::ptr::null(), &mut size) };
        if st != 0 {
            bail!(
                "CoreAudio property size {:#x} of {obj}: status {st}",
                a.selector
            );
        }
        // u64 backing keeps the buffer aligned for the structs read from it.
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let st = unsafe {
            AudioObjectGetPropertyData(
                obj,
                a,
                0,
                std::ptr::null(),
                &mut size,
                buf.as_mut_ptr().cast(),
            )
        };
        if st != 0 {
            bail!("CoreAudio property {:#x} of {obj}: status {st}", a.selector);
        }
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), size as usize) };
        Ok(bytes.to_vec())
    }

    fn string(obj: ObjectId, selector: u32) -> Result<String> {
        let s: *const c_void = {
            let mut v: *const c_void = std::ptr::null();
            let mut size = std::mem::size_of::<*const c_void>() as u32;
            let st = unsafe {
                AudioObjectGetPropertyData(
                    obj,
                    &addr(selector, GLOBAL),
                    0,
                    std::ptr::null(),
                    &mut size,
                    (&mut v as *mut *const c_void).cast(),
                )
            };
            if st != 0 || v.is_null() {
                bail!("CoreAudio string {selector:#x} of {obj}: status {st}");
            }
            v
        };
        let mut buf = [0u8; 512];
        let ok = unsafe { CFStringGetCString(s, buf.as_mut_ptr(), buf.len() as isize, UTF8) };
        unsafe { CFRelease(s) };
        if ok == 0 {
            bail!("CoreAudio string {selector:#x} of {obj} did not convert");
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        Ok(String::from_utf8_lossy(&buf[..end]).into_owned())
    }

    fn devices() -> Result<Vec<ObjectId>> {
        let b = get_bytes(SYSTEM, &addr(DEVICES, GLOBAL))?;
        Ok(b.chunks_exact(4)
            .map(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]]))
            .collect())
    }

    fn find(name: &str) -> Result<ObjectId> {
        for d in devices()? {
            if string(d, NAME).is_ok_and(|n| n == name) {
                return Ok(d);
            }
        }
        bail!("no \"{name}\" audio device on this Mac (install BlackHole 2ch)")
    }

    fn find_uid(uid: &str) -> Result<ObjectId> {
        for d in devices()? {
            if string(d, UID).is_ok_and(|u| u == uid) {
                return Ok(d);
            }
        }
        bail!("no audio device with UID {uid}")
    }

    fn input_channels(dev: ObjectId) -> Result<u16> {
        let b = get_bytes(dev, &addr(STREAM_CONFIGURATION, INPUT))?;
        // AudioBufferList: count u32, (pad), then 16-byte AudioBuffers.
        let count = u32::from_ne_bytes([b[0], b[1], b[2], b[3]]) as usize;
        let mut total = 0u32;
        for i in 0..count {
            let at = 8 + i * 16;
            if b.len() >= at + 4 {
                total += u32::from_ne_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
            }
        }
        Ok(total as u16)
    }

    fn nominal_rate(dev: ObjectId) -> Result<f64> {
        get::<f64>(dev, &addr(NOMINAL_RATE, GLOBAL))
    }

    /// The rates the device offers, as (min, max) ranges.
    fn available_rates(dev: ObjectId) -> Vec<(f64, f64)> {
        get_bytes(dev, &addr(AVAILABLE_RATES, GLOBAL))
            .map(|b| {
                b.chunks_exact(16)
                    .map(|c| {
                        (
                            f64::from_ne_bytes(c[..8].try_into().unwrap()),
                            f64::from_ne_bytes(c[8..].try_into().unwrap()),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Where the output the capture replaced is remembered, so a capture that
    /// was killed outright can still be undone.
    fn saved_path() -> Result<PathBuf> {
        Ok(crate::config::PATHS
            .log_dir()?
            .join("capture-previous-output"))
    }

    fn running_path() -> Result<PathBuf> {
        Ok(crate::config::PATHS.log_dir()?.join("capture.pid"))
    }

    pub fn capture_running() -> bool {
        let Ok(text) = running_path().and_then(|p| Ok(std::fs::read_to_string(p)?)) else {
            return false;
        };
        let Ok(pid) = text.trim().parse::<i32>() else {
            return false;
        };
        // Signal 0: does it exist.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    pub fn follow_rate(rate: u32) -> Result<()> {
        if rate == 0 || !capture_running() {
            return Ok(());
        }
        let dev = find(DEVICE)?;
        let now = nominal_rate(dev)?;
        if (now - f64::from(rate)).abs() < 0.5 {
            return Ok(());
        }
        let r = f64::from(rate);
        if !available_rates(dev)
            .iter()
            .any(|&(lo, hi)| r >= lo - 0.5 && r <= hi + 0.5)
        {
            bail!("{DEVICE} does not offer {rate} Hz");
        }
        set(dev, &addr(NOMINAL_RATE, GLOBAL), r)?;
        log(&format!(
            "capture: {DEVICE} {now} Hz -> {rate} Hz for the playing track"
        ));
        Ok(())
    }

    pub fn restore_if_stale() -> Result<()> {
        if capture_running() {
            return Ok(());
        }
        restore()
    }

    fn restore() -> Result<()> {
        let path = saved_path()?;
        let Ok(uid) = std::fs::read_to_string(&path) else {
            return Ok(());
        };
        let uid = uid.trim();
        let result = find_uid(uid).and_then(|d| set(SYSTEM, &addr(DEFAULT_OUTPUT, GLOBAL), d));
        match &result {
            Ok(()) => log(&format!("capture: default output restored to {uid}")),
            Err(e) => log(&format!(
                "capture: could not restore the default output {uid}: {e:#}"
            )),
        }
        let _ = std::fs::remove_file(&path);
        result
    }

    /// Filled by the HAL's I/O thread, emptied by the writer.
    struct Shared {
        queue: Mutex<Inbox>,
        ready: Condvar,
    }

    struct Inbox {
        samples: VecDeque<f32>,
        channels: usize,
        overflowed: u64,
    }

    /// Ten seconds of stereo at 192 kHz: the writer stalling past this
    /// means the reader is gone.
    const INBOX_MAX: usize = 192_000 * 2 * 10;

    extern "C" fn io_proc(
        _dev: ObjectId,
        _now: *const c_void,
        input: *const AudioBufferList,
        _input_time: *const c_void,
        _output: *mut AudioBufferList,
        _output_time: *const c_void,
        client: *mut c_void,
    ) -> i32 {
        if input.is_null() || client.is_null() {
            return 0;
        }
        let shared = unsafe { &*(client as *const Shared) };
        let list = unsafe { &*input };
        let buffers =
            unsafe { std::slice::from_raw_parts(list.buffers.as_ptr(), list.count as usize) };
        let Ok(mut inbox) = shared.queue.try_lock() else {
            return 0;
        };
        let channels = inbox.channels;
        if buffers.len() == 1 && buffers[0].channels as usize == channels {
            let b = &buffers[0];
            let n = b.bytes as usize / 4;
            let s = unsafe { std::slice::from_raw_parts(b.data as *const f32, n) };
            if inbox.samples.len() + n <= INBOX_MAX {
                inbox.samples.extend(s);
            } else {
                inbox.overflowed += 1;
            }
        } else if buffers.len() == channels && buffers.iter().all(|b| b.channels == 1) {
            // One buffer per channel: interleave.
            let n = buffers
                .iter()
                .map(|b| b.bytes as usize / 4)
                .min()
                .unwrap_or(0);
            if inbox.samples.len() + n * channels <= INBOX_MAX {
                let planes: Vec<&[f32]> = buffers
                    .iter()
                    .map(|b| unsafe { std::slice::from_raw_parts(b.data as *const f32, n) })
                    .collect();
                for i in 0..n {
                    for p in &planes {
                        inbox.samples.push_back(p[i]);
                    }
                }
            } else {
                inbox.overflowed += 1;
            }
        }
        drop(inbox);
        shared.ready.notify_one();
        0
    }

    const APP_NAME: &str = "STAR-TUNES Capture";
    /// Bump when the app's behaviour changes. Only then is it reinstalled,
    /// because each new binary makes macOS ask for the microphone again.
    const CAPTURE_VERSION: &str = "1";
    const APP_EXE: &str = "startunes-capture";
    const APP_ID: &str = "com.star.startunes.capture";

    fn info_plist() -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>{APP_ID}</string>
  <key>CFBundleName</key><string>{APP_NAME}</string>
  <key>CFBundleExecutable</key><string>{APP_EXE}</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>LSUIElement</key><true/>
  <key>NSMicrophoneUsageDescription</key><string>STAR/TUNES records Music.app's sound from the BlackHole device and streams it, unaltered, to STAR/AMP.</string>
</dict>
</plist>
"#
        )
    }

    /// Install or update the app from the `startunes-capture` built beside
    /// this executable, when [`CAPTURE_VERSION`] says it changed.
    fn install_app() -> Result<PathBuf> {
        let home = std::env::var_os("HOME").context("HOME is not set")?;
        let app = Path::new(&home)
            .join("Applications")
            .join(format!("{APP_NAME}.app"));
        let built = std::env::current_exe()?
            .parent()
            .context("executable has no directory")?
            .join(APP_EXE);
        let want = std::fs::read(&built)
            .with_context(|| format!("reading {} (build it beside startunes)", built.display()))?;
        let exe = app.join("Contents/MacOS").join(APP_EXE);
        let plist = app.join("Contents/Info.plist");
        let stamp = app.join("Contents/Resources/capture-version");
        // An installation from before the stamp is the first version.
        let installed = std::fs::read_to_string(&stamp).ok().or_else(|| {
            app.join("Contents/Resources/source")
                .exists()
                .then(|| "1".to_string())
        });
        if exe.exists()
            && installed.as_deref() == Some(CAPTURE_VERSION)
            && std::fs::read_to_string(&plist).is_ok_and(|p| p == info_plist())
        {
            if !stamp.exists() {
                let _ = std::fs::write(&stamp, CAPTURE_VERSION);
            }
            return Ok(app);
        }
        std::fs::create_dir_all(exe.parent().unwrap())?;
        std::fs::create_dir_all(app.join("Contents/Resources"))?;
        std::fs::write(&plist, info_plist())?;
        std::fs::write(&exe, &want)?;
        std::fs::set_permissions(&exe, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
        sign(&app)?;
        std::fs::write(&stamp, CAPTURE_VERSION)?;
        log(&format!("capture: installed {}", app.display()));
        Ok(app)
    }

    /// Sign with the Mac's Apple Development identity when there is one:
    /// macOS then keeps the microphone permission across rebuilds, where an
    /// ad-hoc signature (the fallback) asks again each time.
    fn sign(app: &Path) -> Result<()> {
        let identity = Command::new("security")
            .args(["find-identity", "-v", "-p", "codesigning"])
            .output()
            .ok()
            .and_then(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .find(|l| l.contains("\"Apple Development:"))
                    .and_then(|l| l.split_whitespace().nth(1).map(str::to_string))
            });
        if let Some(id) = &identity {
            let out = Command::new("codesign")
                .args(["--force", "--sign", id, "--identifier", APP_ID])
                .arg(app)
                .output()
                .context("running codesign")?;
            if out.status.success() {
                log(&format!("capture: signed with identity {id}"));
                return Ok(());
            }
            log(&format!(
                "capture: signing with {id} failed ({}), signing ad hoc",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let st = Command::new("codesign")
            .args(["--force", "--sign", "-", "--identifier", APP_ID])
            .arg(app)
            .status()
            .context("running codesign")?;
        if !st.success() {
            bail!("codesign of {} failed", app.display());
        }
        Ok(())
    }

    pub fn relay() -> Result<()> {
        let app = install_app()?;
        let dir = crate::config::PATHS.log_dir()?;
        std::fs::create_dir_all(&dir)?;
        let sock = dir.join(format!("capture-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock)
            .with_context(|| format!("listening on {}", sock.display()))?;
        struct Gone(PathBuf);
        impl Drop for Gone {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let _gone = Gone(sock.clone());
        let st = Command::new("open")
            .args(["-g", "-n", "-j"])
            .arg(&app)
            .arg("--args")
            .arg("--connect")
            .arg(&sock)
            .status()
            .context("running open")?;
        if !st.success() {
            bail!(
                "could not open {} (is anyone logged in on the Mac's screen?)",
                app.display()
            );
        }
        listener.set_nonblocking(true)?;
        let started = Instant::now();
        let mut stream = loop {
            match listener.accept() {
                Ok((s, _)) => break s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if started.elapsed() > Duration::from_secs(20) {
                        bail!("{APP_NAME} did not start (check the Mac's screen for a microphone prompt)");
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => return Err(e.into()),
            }
        };
        stream.set_nonblocking(false)?;
        let mut out = std::io::stdout().lock();
        let mut buf = vec![0u8; 1 << 16];
        loop {
            let n = stream.read(&mut buf)?;
            if n == 0 {
                return Ok(());
            }
            if out.write_all(&buf[..n]).and_then(|_| out.flush()).is_err() {
                // The other end hung up: dropping the stream stops the app.
                return Ok(());
            }
        }
    }

    static STOP: AtomicBool = AtomicBool::new(false);

    extern "C" fn on_signal(_: libc::c_int) {
        STOP.store(true, Ordering::SeqCst);
    }

    pub fn run(mut out: impl Write + Send + 'static) -> Result<()> {
        unsafe {
            libc::signal(
                libc::SIGTERM,
                on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t,
            );
            libc::signal(
                libc::SIGHUP,
                on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t,
            );
            libc::signal(
                libc::SIGINT,
                on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t,
            );
        }
        let dev = find(DEVICE)?;
        let channels = input_channels(dev)?;
        if channels == 0 {
            bail!("{DEVICE} has no input channels");
        }
        let rate = nominal_rate(dev)?;
        // BlackHole scales what it passes by its volume controls; anything
        // but unity changes every sample.
        for scope in [OUTPUT, INPUT] {
            let a = addr(VOLUME, scope);
            if get::<f32>(dev, &a).is_ok_and(|v| v != 1.0) {
                let was = get::<f32>(dev, &a).unwrap_or(0.0);
                match set(dev, &a, 1.0f32) {
                    Ok(()) => log(&format!("capture: {DEVICE} volume {was} -> 1.0")),
                    Err(e) => log(&format!("capture: {DEVICE} volume stays {was}: {e:#}")),
                }
            }
        }
        log(&format!(
            "capture: starting on {DEVICE} (device {dev}), {rate} Hz, {channels} ch"
        ));

        std::fs::write(running_path()?, std::process::id().to_string())?;

        let shared: &'static Shared = Box::leak(Box::new(Shared {
            queue: Mutex::new(Inbox {
                samples: VecDeque::with_capacity(1 << 16),
                channels: usize::from(channels),
                overflowed: 0,
            }),
            ready: Condvar::new(),
        }));
        let mut id: *mut c_void = std::ptr::null_mut();
        let st = unsafe {
            AudioDeviceCreateIOProcID(
                dev,
                io_proc,
                shared as *const Shared as *mut c_void,
                &mut id,
            )
        };
        if st != 0 {
            finish();
            bail!("AudioDeviceCreateIOProcID: status {st}");
        }
        let st = unsafe { AudioDeviceStart(dev, id) };
        if st != 0 {
            unsafe { AudioDeviceDestroyIOProcID(dev, id) };
            finish();
            bail!("AudioDeviceStart: status {st}");
        }

        let switched: Result<()> = (|| {
            // Only now, with the capture running, point the Mac's default
            // output at BlackHole, remembering what it was unless an earlier
            // capture already did (and never put it back).
            let default: ObjectId = get(SYSTEM, &addr(DEFAULT_OUTPUT, GLOBAL))?;
            if default != dev {
                let uid = string(default, UID).context("reading the default output's UID")?;
                let path = saved_path()?;
                if !path.exists() {
                    std::fs::write(&path, &uid)?;
                }
                set(SYSTEM, &addr(DEFAULT_OUTPUT, GLOBAL), dev)?;
                log(&format!("capture: default output {uid} -> {DEVICE}"));
            }
            Ok(())
        })();
        if let Err(e) = switched {
            unsafe {
                AudioDeviceStop(dev, id);
                AudioDeviceDestroyIOProcID(dev, id);
            }
            finish();
            return Err(e);
        }

        let result = stream(&mut out, shared, dev, channels);

        unsafe {
            AudioDeviceStop(dev, id);
            AudioDeviceDestroyIOProcID(dev, id);
        }
        finish();
        match &result {
            Ok(()) => log("capture: stopped"),
            Err(e) => {
                log(&format!("capture: stopped: {e:#}"));
                let _ = write_end(&mut out, &format!("{e:#}"));
                let _ = out.flush();
            }
        }
        // A reader that went away is an ordinary end.
        match result {
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::BrokenPipe) =>
            {
                Ok(())
            }
            r => r,
        }
    }

    fn finish() {
        let _ = restore();
        if let Ok(p) = running_path() {
            let _ = std::fs::remove_file(p);
        }
    }

    fn stream(out: &mut impl Write, shared: &Shared, dev: ObjectId, channels: u16) -> Result<()> {
        out.write_all(MAGIC)?;
        let mut rate = nominal_rate(dev)?.round() as u32;
        write_format(out, Format { rate, channels })?;
        out.flush()?;
        let mut checked = Instant::now();
        let mut last_overflow = 0;
        let mut silent_since: Option<Instant> = Some(Instant::now());
        let mut chunk: Vec<f32> = Vec::new();
        loop {
            if STOP.load(Ordering::SeqCst) {
                return Ok(());
            }
            {
                let mut inbox = shared.queue.lock().unwrap();
                if inbox.samples.is_empty() {
                    inbox = shared
                        .ready
                        .wait_timeout(inbox, Duration::from_millis(100))
                        .unwrap()
                        .0;
                }
                chunk.clear();
                let whole = inbox.samples.len() / usize::from(channels) * usize::from(channels);
                chunk.extend(inbox.samples.drain(..whole));
                if inbox.overflowed != last_overflow {
                    last_overflow = inbox.overflowed;
                    log(&format!(
                        "capture: {last_overflow} HAL buffers dropped, the reader is behind"
                    ));
                }
            }
            if checked.elapsed() >= Duration::from_millis(200) {
                checked = Instant::now();
                let now = nominal_rate(dev)?.round() as u32;
                if now != rate {
                    // What is queued was captured at the old rate.
                    if !chunk.is_empty() {
                        write_pcm(out, channels, &chunk)?;
                        chunk.clear();
                    }
                    rate = now;
                    write_format(out, Format { rate, channels })?;
                    log(&format!("capture: now {rate} Hz"));
                }
                // A default output changed behind this back (System
                // Settings, eqMac) silently empties the capture.
                if let Ok(d) = get::<ObjectId>(SYSTEM, &addr(DEFAULT_OUTPUT, GLOBAL)) {
                    if d != dev {
                        bail!(
                            "the Mac's default output was changed to \"{}\" during the capture",
                            string(d, NAME).unwrap_or_default()
                        );
                    }
                }
            }
            if chunk.is_empty() {
                continue;
            }
            match (chunk.iter().any(|s| *s != 0.0), silent_since) {
                (true, Some(_)) => {
                    silent_since = None;
                    log("capture: sound");
                }
                (false, None) => silent_since = Some(Instant::now()),
                _ => {}
            }
            write_pcm(out, channels, &chunk)?;
            out.flush()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        let mut b = MAGIC.to_vec();
        write_format(
            &mut b,
            Format {
                rate: 96_000,
                channels: 2,
            },
        )
        .unwrap();
        let pcm = vec![0.5f32, -0.25, 1.0 / 8_388_608.0, -1.0];
        write_pcm(&mut b, 2, &pcm).unwrap();
        write_end(&mut b, "bye").unwrap();
        let mut r = FrameReader::new(&b[..]).unwrap();
        assert_eq!(
            r.read_frame().unwrap(),
            Some(Frame::Format(Format {
                rate: 96_000,
                channels: 2
            }))
        );
        assert_eq!(r.read_frame().unwrap(), Some(Frame::Pcm(pcm)));
        assert_eq!(r.read_frame().unwrap(), Some(Frame::End("bye".into())));
        assert_eq!(r.read_frame().unwrap(), None);
    }

    #[test]
    fn sound_before_a_format_is_refused() {
        let mut b = MAGIC.to_vec();
        write_pcm(&mut b, 2, &[0.0, 0.0]).unwrap();
        assert!(FrameReader::new(&b[..]).unwrap().read_frame().is_err());
        assert!(FrameReader::new(&b"nope....."[..]).is_err());
    }

    #[test]
    fn a_closed_stream_ends_the_receiver_with_its_reason() {
        let mut b = MAGIC.to_vec();
        write_format(
            &mut b,
            Format {
                rate: 44_100,
                channels: 2,
            },
        )
        .unwrap();
        write_pcm(&mut b, 2, &[0.1, 0.2]).unwrap();
        write_end(&mut b, "no device").unwrap();
        let (tx, rx) = bounded(8);
        assert_eq!(pump(&b[..], &tx).unwrap(), Some("no device".into()));
        assert!(matches!(rx.try_recv(), Ok(Block::Format(_))));
        assert!(matches!(rx.try_recv(), Ok(Block::Pcm(_))));
    }
}
