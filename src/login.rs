//! `startunes login`: obtaining the listener's Music User Token.
//!
//! Apple issues the token only through MusicKit's own sign-in, which on a
//! machine without the native framework means MusicKit JS in a browser. This
//! serves a single page on loopback that signs in with Apple and posts the
//! token back, then stops. The page lives under a random path so that no
//! other local process can guess where to post a token of its own.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

const PAGE: &str = include_str!("login.html");
/// Music User Tokens are long but bounded; anything larger is not one.
const MAX_BODY: usize = 16 * 1024;

pub struct Login {
    listener: TcpListener,
    secret: String,
    page: String,
}

impl Login {
    pub fn new(developer_token: &str) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").context("binding a loopback port")?;
        let secret = random_hex(16)?;
        let page = PAGE.replace(
            "__DEVELOPER_TOKEN__",
            &serde_json::to_string(developer_token)?,
        );
        Ok(Self {
            listener,
            secret,
            page,
        })
    }

    pub fn url(&self) -> Result<String> {
        Ok(format!(
            "http://localhost:{}/{}/",
            self.listener.local_addr()?.port(),
            self.secret
        ))
    }

    /// Serve until a token arrives or `timeout` passes.
    pub fn wait(self, timeout: Duration) -> Result<String> {
        let deadline = Instant::now() + timeout;
        self.listener.set_nonblocking(true)?;
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false)?;
                    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
                    if let Some(token) = self.handle(stream)? {
                        return Ok(token);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() > deadline {
                        bail!("no sign-in arrived within {} seconds", timeout.as_secs());
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn handle(&self, mut stream: TcpStream) -> Result<Option<String>> {
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut request_line = String::new();
        reader.read_line(&mut request_line)?;
        let mut length = 0usize;
        loop {
            let mut h = String::new();
            if reader.read_line(&mut h)? == 0 || h == "\r\n" || h == "\n" {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                if k.eq_ignore_ascii_case("content-length") {
                    length = v.trim().parse().unwrap_or(0);
                }
            }
        }
        let mut parts = request_line.split_whitespace();
        let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        let base = format!("/{}/", self.secret);

        match (method, path) {
            ("GET", p) if p == base => {
                respond(
                    &mut stream,
                    "200 OK",
                    "text/html; charset=utf-8",
                    &self.page,
                )?;
                Ok(None)
            }
            ("POST", p) if p == format!("{base}token") => {
                if length == 0 || length > MAX_BODY {
                    respond(&mut stream, "400 Bad Request", "text/plain", "bad token")?;
                    return Ok(None);
                }
                let mut body = vec![0u8; length];
                reader.read_exact(&mut body)?;
                let token = String::from_utf8(body)
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if !plausible_token(&token) {
                    respond(&mut stream, "400 Bad Request", "text/plain", "bad token")?;
                    return Ok(None);
                }
                respond(&mut stream, "200 OK", "text/plain", "saved")?;
                Ok(Some(token))
            }
            _ => {
                respond(&mut stream, "404 Not Found", "text/plain", "not here")?;
                Ok(None)
            }
        }
    }
}

fn plausible_token(t: &str) -> bool {
    t.len() >= 32
        && t.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_' | b'.')
        })
}

fn respond(stream: &mut TcpStream, status: &str, ty: &str, body: &str) -> Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {ty}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()?;
    Ok(())
}

fn random_hex(bytes: usize) -> Result<String> {
    let mut buf = vec![0u8; bytes];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .context("reading /dev/urandom")?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// Open `url` in the desktop's browser, if there is one.
pub fn open_browser(url: &str) -> bool {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(opener)
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http(port: u16, req: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    }

    #[test]
    fn serves_the_page_only_under_its_secret_and_accepts_one_token() {
        let login = Login::new("dev.token.here").unwrap();
        let url = login.url().unwrap();
        let port: u16 = url
            .split(':')
            .nth(2)
            .unwrap()
            .split('/')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        let secret = login.secret.clone();
        let server = std::thread::spawn(move || login.wait(Duration::from_secs(10)));

        assert!(http(port, "GET / HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 404"));
        let page = http(port, &format!("GET /{secret}/ HTTP/1.1\r\n\r\n"));
        assert!(page.starts_with("HTTP/1.1 200"));
        assert!(page.contains("\"dev.token.here\""));
        assert!(!page.contains("__DEVELOPER_TOKEN__"));

        let bad = http(
            port,
            &format!("POST /{secret}/token HTTP/1.1\r\nContent-Length: 5\r\n\r\n<scr>"),
        );
        assert!(bad.starts_with("HTTP/1.1 400"));

        let token = "A".repeat(40) + "/+=";
        let ok = http(
            port,
            &format!(
                "POST /{secret}/token HTTP/1.1\r\nContent-Length: {}\r\n\r\n{token}",
                token.len()
            ),
        );
        assert!(ok.starts_with("HTTP/1.1 200"));
        assert_eq!(server.join().unwrap().unwrap(), token);
    }
}
