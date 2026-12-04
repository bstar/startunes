//! The STAR-TUNES Capture app's executable: records BlackHole and writes the
//! stream to the socket `startunes capture` is waiting on. Launched by that
//! command through LaunchServices, so macOS can give it microphone access.

fn main() {
    let mut args = std::env::args().skip(1);
    let result = match (args.next().as_deref(), args.next()) {
        (Some("--connect"), Some(path)) => std::os::unix::net::UnixStream::connect(&path)
            .map_err(anyhow::Error::from)
            .and_then(|s| {
                startunes::engine::server::log(&format!(
                    "capture app {} started",
                    env!("CARGO_PKG_VERSION")
                ));
                startunes::capture::run(std::io::BufWriter::with_capacity(1 << 16, s))
            }),
        _ => Err(anyhow::anyhow!(
            "usage: startunes-capture --connect <socket>"
        )),
    };
    if let Err(e) = result {
        startunes::engine::server::log(&format!("capture app: {e:#}"));
        eprintln!("startunes-capture: {e:#}");
        std::process::exit(1);
    }
}
