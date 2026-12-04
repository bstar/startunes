//! The caller's end of the engine protocol.
//!
//! On the Mac itself requests run in-process. Anywhere else they go through
//! one long-lived `ssh <host> startunes helper --stdio`, using the
//! listener's own SSH keys, agent and configuration, exactly as STAR/AMP's
//! remote routes do. A dead connection is re-opened on the next request.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use crossbeam_channel::{bounded, Sender};
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::{music_app, Envelope, Reply, Request};
use crate::config::EngineConfig;

type Pending = Arc<Mutex<HashMap<u64, Sender<Reply>>>>;

struct Link {
    child: Child,
    stdin: ChildStdin,
    pending: Pending,
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

enum Transport {
    Local,
    Ssh {
        host: String,
        executable: String,
        ssh_config: Option<PathBuf>,
        link: Mutex<Option<Link>>,
    },
}

pub struct Engine {
    transport: Transport,
    next_id: AtomicU64,
    last_error: Mutex<Option<String>>,
}

impl Engine {
    pub fn new(cfg: &EngineConfig) -> Self {
        let transport = if cfg.host.is_empty() {
            Transport::Local
        } else {
            Transport::Ssh {
                host: cfg.host.clone(),
                executable: cfg.executable.clone(),
                ssh_config: cfg.ssh_config.clone(),
                link: Mutex::new(None),
            }
        };
        Self {
            transport,
            next_id: AtomicU64::new(1),
            last_error: Mutex::new(None),
        }
    }

    pub fn describe(&self) -> String {
        match &self.transport {
            Transport::Local => "this Mac".into(),
            Transport::Ssh { host, .. } => format!("ssh {host}"),
        }
    }

    pub fn call(&self, req: Request) -> Result<Value> {
        let op = req.op();
        let quiet = matches!(
            req,
            Request::Status | Request::UpNext { .. } | Request::Devices | Request::Output
        );
        let res = self.call_inner(req);
        match &res {
            Err(e) => {
                let msg = format!("{op}: {e:#}");
                // A status poll that keeps failing would fill the log with
                // the same line every second: say it once per change.
                let mut last = self.last_error.lock().unwrap_or_else(|p| p.into_inner());
                if !quiet || last.as_deref() != Some(msg.as_str()) {
                    tracing::warn!(target: "startunes::engine", "{msg}");
                }
                *last = Some(msg);
            }
            Ok(_) if !quiet => tracing::info!(target: "startunes::engine", "{op}: ok"),
            Ok(_) => {}
        }
        res
    }

    fn call_inner(&self, req: Request) -> Result<Value> {
        let timeout = match req {
            Request::Queue { .. } | Request::Resolve { .. } => Duration::from_secs(600),
            Request::PlayPlaylist { .. } | Request::Route { .. } => Duration::from_secs(60),
            _ => Duration::from_secs(20),
        };
        match &self.transport {
            Transport::Local => music_app::execute(&req),
            Transport::Ssh { link, .. } => {
                let id = self.next_id.fetch_add(1, Ordering::Relaxed);
                let (tx, rx) = bounded(1);
                {
                    let mut guard = link.lock().map_err(|_| anyhow!("engine link poisoned"))?;
                    let alive = guard
                        .as_mut()
                        .is_some_and(|l| matches!(l.child.try_wait(), Ok(None)));
                    if !alive {
                        *guard = Some(self.connect()?);
                    }
                    let l = guard.as_mut().expect("connected above");
                    l.pending.lock().unwrap().insert(id, tx);
                    let line = serde_json::to_string(&Envelope { id, request: req })?;
                    if let Err(e) = writeln!(l.stdin, "{line}").and_then(|_| l.stdin.flush()) {
                        *guard = None;
                        return Err(e).context("sending to the Music.app helper");
                    }
                }
                let reply = rx.recv_timeout(timeout).map_err(|_| {
                    anyhow!("the Music.app helper did not answer ({})", self.describe())
                })?;
                if reply.ok {
                    Ok(reply.result)
                } else {
                    Err(anyhow!(reply.error))
                }
            }
        }
    }

    pub fn call_as<T: DeserializeOwned>(&self, req: Request) -> Result<T> {
        let v = self.call(req)?;
        serde_json::from_value(v).context("unexpected reply from the Music.app helper")
    }

    fn connect(&self) -> Result<Link> {
        let Transport::Ssh {
            host,
            executable,
            ssh_config,
            ..
        } = &self.transport
        else {
            bail!("not an SSH engine");
        };
        let mut cmd = Command::new("ssh");
        cmd.args(["-T", "-o", "BatchMode=yes", "-o", "ServerAliveInterval=15"]);
        if let Some(cfg) = ssh_config {
            cmd.arg("-F").arg(cfg);
        }
        // The remote command is one string to the remote shell; the
        // executable is left unquoted so a `~/...` path expands there.
        cmd.arg(host)
            .arg("--")
            .arg(format!("{executable} helper --stdio"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().context("starting ssh")?;
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let stderr = child.stderr.take().expect("piped");
        let pending: Pending = Arc::default();
        let last_err = Arc::new(Mutex::new(String::new()));

        {
            let last_err = Arc::clone(&last_err);
            std::thread::spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    tracing::warn!(target: "startunes::engine", "helper: {line}");
                    *last_err.lock().unwrap() = line;
                }
            });
        }
        {
            let pending = Arc::clone(&pending);
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    match serde_json::from_str::<Reply>(&line) {
                        Ok(reply) => {
                            if let Some(tx) = pending.lock().unwrap().remove(&reply.id) {
                                let _ = tx.send(reply);
                            }
                        }
                        Err(_) => {
                            tracing::warn!(target: "startunes::engine", "helper said: {line}")
                        }
                    }
                }
                // The link closed: fail everything still waiting rather than
                // letting each caller sit out its timeout.
                let err = last_err.lock().unwrap().clone();
                for (id, tx) in pending.lock().unwrap().drain() {
                    let _ = tx.send(Reply {
                        id,
                        ok: false,
                        result: Value::Null,
                        error: if err.is_empty() {
                            "the SSH connection to the Music.app helper closed".into()
                        } else {
                            format!("Music.app helper: {err}")
                        },
                    });
                }
            });
        }
        Ok(Link {
            child,
            stdin,
            pending,
        })
    }
}
