//! The imperative shell: TCP accept loop, one thread per session, and the
//! per-connection read/tick/write loop.
//!
//! All decisions are delegated to [`crate::session`]; this module only
//! moves bytes and keeps time.
//!
//! - [`serve`] accepts connections forever. It keeps the join handles of
//!   running sessions (a plain `Vec`, owned by the accept loop; no shared
//!   counter), drops finished ones before each accept decision, and answers
//!   `503` once `Config::max_sessions` are running.
//! - A connection first reads the upgrade request, with a
//!   [`HANDSHAKE_TIMEOUT`], and writes the response from
//!   `session::handshake` (101, or an HTTP error followed by close; an
//!   Origin outside the allowlist is `403`). The buffer stays below
//!   `MAX_HANDSHAKE_LEN` plus one read chunk, because `session::handshake`
//!   rejects a request with `400` once `MAX_HANDSHAKE_LEN` bytes are
//!   buffered without a complete header block.
//! - After the `Hello`, it waits for client data with a read timeout equal
//!   to the time left until the next 10 ms tick, so ticks keep their
//!   schedule whether or not the client talks. If the host falls behind by
//!   more than a tick, the schedule restarts from now instead of bursting
//!   (`session::next_tick`, `session::read_wait`).
//!   Writes have a [`WRITE_TIMEOUT`], so a client that stops reading ends
//!   its session instead of blocking it forever.
//!
//! # Traceability
//! - REQ-LNK-023: rejected origins get 403 and no Hello
//! - REQ-LNK-034: link served over a real WebSocket on localhost

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::args::Config;
use crate::session::{self, Handshake, Outgoing, Rejection, Session, TICK};

/// Time allowed for the client to send its upgrade request.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Time allowed for one write before the session is dropped.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(1);

/// Accepts connections on `listener` and runs each session on its own
/// thread. Returns only if the listener fails.
///
/// # Errors
/// The listener's error if `accept` fails in a way that will not recover
/// (per-connection errors are logged and the loop continues).
pub fn serve(listener: TcpListener, cfg: Config) -> io::Result<()> {
    let mut sessions: Vec<JoinHandle<()>> = Vec::new();
    loop {
        let (mut stream, peer) = match listener.accept() {
            Ok(conn) => conn,
            Err(e) if session::is_transient_accept_error(e.kind()) => continue,
            Err(e) => return Err(e),
        };
        sessions.retain(|h| !h.is_finished());
        if sessions.len() >= cfg.max_sessions {
            eprintln!(
                "device-sim: {peer}: refused, {} sessions running",
                sessions.len()
            );
            refuse(&mut stream, Rejection::Busy);
            continue;
        }
        let cfg = cfg.clone();
        let spawned = thread::Builder::new()
            .name(format!("session {peer}"))
            .spawn(move || match run_connection(stream, &cfg) {
                Ok(()) => eprintln!("device-sim: {peer}: session ended"),
                Err(e) => eprintln!("device-sim: {peer}: {e}"),
            });
        match spawned {
            Ok(handle) => sessions.push(handle),
            Err(e) => eprintln!("device-sim: {peer}: cannot start session: {e}"),
        }
    }
}

/// Writes the HTTP error for `reason` and closes, ignoring failures (the
/// client is being turned away either way).
fn refuse(stream: &mut TcpStream, reason: Rejection) {
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let _ = stream.write_all(&reason.response());
    let _ = stream.shutdown(Shutdown::Both);
}

/// Runs one connection from handshake to close.
fn run_connection(mut stream: TcpStream, cfg: &Config) -> io::Result<()> {
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;

    let Some(mut rx) = read_handshake(&mut stream, cfg)? else {
        return Ok(());
    };

    let mut seq: u16 = 0;
    send(&mut stream, &mut seq, &[Session::greeting(cfg.fw)])?;

    let period = Duration::from_millis(u64::from(TICK.0));
    let mut session = Session::new(cfg.decimate);
    let mut next_tick = Instant::now() + period;
    let mut chunk = [0u8; 512];

    let (s, out) = session::drain_frames(session, &mut rx);
    session = s;
    send(&mut stream, &mut seq, &out)?;

    while !session.is_closed() {
        let now = Instant::now();
        if now >= next_tick {
            let (s, out) = session.on_tick();
            session = s;
            send(&mut stream, &mut seq, &out)?;
            next_tick = session::next_tick(next_tick, now, period);
            continue;
        }
        stream.set_read_timeout(Some(session::read_wait(now, next_tick)))?;
        match stream.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                rx.extend_from_slice(chunk.get(..n).unwrap_or(&[]));
                let (s, out) = session::drain_frames(session, &mut rx);
                session = s;
                send(&mut stream, &mut seq, &out)?;
            }
            Err(e) if session::is_read_timeout(e.kind()) => {}
            Err(e) => return Err(e),
        }
    }
    let _ = stream.shutdown(Shutdown::Both);
    Ok(())
}

/// Reads and answers the upgrade request. Returns the bytes received after
/// it (already WebSocket data) on success, `None` if the client was turned
/// away or left.
fn read_handshake(stream: &mut TcpStream, cfg: &Config) -> io::Result<Option<Vec<u8>>> {
    let origins = cfg.origin_list();
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 512];
    loop {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(chunk.get(..n).unwrap_or(&[]));
        match session::handshake(&buf, &origins) {
            Handshake::Incomplete => {}
            Handshake::Reject { reason, .. } => {
                eprintln!("device-sim: handshake refused: {reason:?}");
                refuse(stream, reason);
                return Ok(None);
            }
            Handshake::Accept { response, consumed } => {
                stream.write_all(&response)?;
                buf.drain(..consumed.min(buf.len()));
                return Ok(Some(buf));
            }
        }
    }
}

/// Encodes and writes `frames`, giving each link message the next header
/// sequence number.
fn send(stream: &mut TcpStream, seq: &mut u16, frames: &[Outgoing]) -> io::Result<()> {
    for frame in frames {
        let bytes = session::encode(*seq, frame)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{e:?}")))?;
        if matches!(frame, Outgoing::Link(_)) {
            *seq = seq.wrapping_add(1);
        }
        stream.write_all(&bytes)?;
    }
    Ok(())
}
