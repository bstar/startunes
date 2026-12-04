//! `startunes helper --stdio`: the Mac end of the engine protocol.
//!
//! Each request runs on its own thread, so a status poll is answered while a
//! long queue build is still adding tracks. Replies carry the request's id
//! and may arrive out of order. The helper exits when its input closes, which
//! is what an SSH disconnect looks like from here.

use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use serde_json::Value;

use super::{Envelope, Reply, Request};

pub fn serve<R, W, F>(input: R, output: W, exec: F) -> Result<()>
where
    R: BufRead,
    W: Write + Send + 'static,
    F: Fn(&Request) -> Result<Value> + Send + Sync + 'static,
{
    let output = Arc::new(Mutex::new(output));
    let exec = Arc::new(exec);
    let mut workers = Vec::new();
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let env: Envelope = match serde_json::from_str(&line) {
            Ok(e) => e,
            Err(e) => {
                // An id is still worth echoing if one can be found, so the
                // caller's request does not hang.
                let id = serde_json::from_str::<Value>(&line)
                    .ok()
                    .and_then(|v| v.get("id").and_then(Value::as_u64))
                    .unwrap_or(0);
                write_reply(
                    &output,
                    &Reply {
                        id,
                        ok: false,
                        result: Value::Null,
                        error: format!("bad request: {e}"),
                    },
                );
                continue;
            }
        };
        let output = Arc::clone(&output);
        let exec = Arc::clone(&exec);
        workers.push(std::thread::spawn(move || {
            let op = env.request.op();
            let started = std::time::Instant::now();
            let reply = match exec(&env.request) {
                Ok(result) => Reply {
                    id: env.id,
                    ok: true,
                    result,
                    error: String::new(),
                },
                Err(e) => Reply {
                    id: env.id,
                    ok: false,
                    result: Value::Null,
                    error: format!("{e:#}"),
                },
            };
            if reply.ok {
                if !matches!(op, "status" | "up_next" | "devices" | "output") {
                    log(&format!("{op}: ok in {:.1?}", started.elapsed()));
                }
            } else {
                log(&format!("{op}: ERROR {}", reply.error));
            }
            write_reply(&output, &reply);
        }));
        workers.retain(|w| !w.is_finished());
    }
    for w in workers {
        let _ = w.join();
    }
    Ok(())
}

/// Append a line to the helper's own log on the Mac, `helper.log` in the
/// startunes log directory. Best effort: logging never fails a request.
pub fn log(line: &str) {
    use std::io::Write as _;
    static LOCK: Mutex<()> = Mutex::new(());
    let Ok(dir) = crate::config::PATHS.log_dir() else {
        return;
    };
    let _g = LOCK.lock();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("helper.log");
    // Keep it from growing without bound: start over past 4 MiB.
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 4 << 20) {
        let _ = std::fs::rename(&path, dir.join("helper.log.1"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(f, "{} {line}", utc(now));
    }
}

/// `2026-12-03T22:20:40Z` from Unix seconds (days-to-civil, Hinnant).
fn utc(secs: u64) -> String {
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

fn write_reply<W: Write>(out: &Mutex<W>, reply: &Reply) {
    if let Ok(mut out) = out.lock() {
        if let Ok(text) = serde_json::to_string(reply) {
            let _ = writeln!(out, "{text}");
            let _ = out.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);
    impl Write for Shared {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn utc_formats_a_known_instant() {
        assert_eq!(utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc(1_796_336_440), "2026-12-03T22:20:40Z");
    }

    #[test]
    fn every_request_gets_a_reply_with_its_id() {
        let input = Cursor::new(
            "{\"id\":1,\"op\":\"status\"}\n\n{\"id\":2,\"op\":\"volume\",\"percent\":40}\n{\"id\":3,\"op\":\"nope\"}\n",
        );
        let out = Shared::default();
        serve(input, out.clone(), |req| match req {
            Request::Status => Ok(serde_json::json!({"running": false})),
            Request::Volume { percent } => anyhow::bail!("refused {percent}"),
            _ => Ok(Value::Null),
        })
        .unwrap();
        let text = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
        let mut replies: Vec<Reply> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        replies.sort_by_key(|r| r.id);
        assert_eq!(replies.len(), 3);
        assert!(replies[0].ok);
        assert_eq!(replies[0].result["running"], false);
        assert!(!replies[1].ok);
        assert_eq!(replies[1].error, "refused 40");
        assert!(!replies[2].ok);
        assert!(replies[2].error.starts_with("bad request"));
    }
}
