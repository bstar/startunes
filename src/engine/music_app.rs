//! One request, executed against Music.app through `osascript`.
//!
//! macOS only in effect: elsewhere `osascript` does not exist and the call
//! fails with a message saying where the helper has to run.

use std::process::Command;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;

use super::Request;

const DRIVER: &str = include_str!("music.js");

/// Arguments the driver receives as its second argv entry.
fn args_of(req: &Request) -> Result<String> {
    let mut v = serde_json::to_value(req)?;
    if let Some(obj) = v.as_object_mut() {
        obj.remove("op");
    }
    Ok(v.to_string())
}

pub fn execute(req: &Request) -> Result<Value> {
    if matches!(req, Request::Hello) {
        return Ok(serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "platform": std::env::consts::OS,
        }));
    }
    if !cfg!(target_os = "macos") {
        bail!("the Music.app engine runs on a Mac; set [engine] host to the Mac's SSH name");
    }
    if matches!(req, Request::Output) {
        return output();
    }
    if let Request::Route { route, .. } = req {
        if *route != crate::config::Route::Stream {
            // A capture killed outright leaves the Mac playing into
            // BlackHole; leaving the route is when to undo that.
            crate::capture::restore_output()?;
        }
    }
    let out = Command::new("osascript")
        .args(["-l", "JavaScript", "-e", DRIVER, req.op(), &args_of(req)?])
        .output()
        .context("running osascript")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(anyhow!(explain(err.trim())));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let text = text.trim();
    if text.is_empty() {
        return Ok(Value::Null);
    }
    let mut v: Value = serde_json::from_str(text)
        .with_context(|| format!("driver output for {}: {text}", req.op()))?;
    if matches!(req, Request::Status) {
        let capturing = crate::capture::running();
        if capturing {
            // Music.app plays at the device's rate and resamples anything
            // else, so the device follows the track.
            let rate = v
                .pointer("/track/sample_rate")
                .and_then(Value::as_f64)
                .unwrap_or(0.0) as u32;
            if let Err(e) = crate::capture::follow_rate(rate) {
                super::server::log(&format!("capture: following {rate} Hz: {e:#}"));
            }
        }
        if let Some(o) = v.as_object_mut() {
            o.insert("capturing".into(), Value::Bool(capturing));
        }
    }
    Ok(v)
}

/// The default output device, from Core Audio by way of `system_profiler`.
fn output() -> Result<Value> {
    let out = Command::new("system_profiler")
        .args(["SPAudioDataType", "-json"])
        .output()
        .context("running system_profiler")?;
    if !out.status.success() {
        bail!("system_profiler failed");
    }
    let body: Value = serde_json::from_slice(&out.stdout).context("system_profiler output")?;
    let device = super::OutputDevice::from_profiler(&body)
        .ok_or_else(|| anyhow!("Core Audio reports no default output"))?;
    Ok(serde_json::to_value(device)?)
}

/// Turn osascript's errors into something a listener can act on.
fn explain(err: &str) -> String {
    // osascript prefixes `execution error: ` and suffixes ` (-NNNN)`.
    let msg = err
        .split_once("execution error: ")
        .map(|(_, m)| m)
        .unwrap_or(err);
    if msg.contains("-1743") || msg.contains("Not authorized") {
        return "macOS has not allowed startunes to control Music.app: approve it under \
                System Settings > Privacy & Security > Automation, or run \
                `startunes helper --authorize` once in a terminal on the Mac"
            .into();
    }
    if msg.contains("-600") {
        return "Music.app is not running and could not be started".into();
    }
    msg.trim_end_matches(|c: char| {
        c == ')' || c.is_ascii_digit() || c == '-' || c == '(' || c == ' '
    })
    .trim()
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Route;

    #[test]
    fn driver_args_drop_the_op() {
        let a = args_of(&Request::Route {
            route: Route::Native,
            receiver: "STAR/TUNES".into(),
        })
        .unwrap();
        assert_eq!(a, r#"{"receiver":"STAR/TUNES","route":"native"}"#);
        assert_eq!(args_of(&Request::Status).unwrap(), "{}");
    }

    #[test]
    fn automation_refusal_is_explained() {
        let e = explain(
            "execution error: Error: Error: Not authorized to send Apple events to Music. (-1743)",
        );
        assert!(e.contains("Automation"));
        assert_eq!(
            explain("execution error: Error: no playlist named \"x\" in Music.app (-2700)"),
            "Error: no playlist named \"x\" in Music.app"
        );
    }

    #[test]
    fn every_op_is_dispatched_by_the_driver() {
        for op in [
            "status",
            "devices",
            "play",
            "pause",
            "play_pause",
            "stop",
            "next",
            "previous",
            "seek",
            "volume",
            "shuffle",
            "repeat",
            "love",
            "route",
            "resolve",
            "queue",
            "play_playlist",
            "up_next",
        ] {
            assert!(
                DRIVER.contains(&format!("case '{op}'")),
                "music.js does not handle {op}"
            );
        }
    }
}
