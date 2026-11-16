//! RFC 6455 §4 opening handshake: request/response parsing and writing.
//!
//! Server side: [`parse_upgrade_request`] reads the client's HTTP upgrade
//! request and [`write_upgrade_response`] writes the `101 Switching
//! Protocols` reply carrying the [`accept_key`]. Client side (used by the
//! simulator's test client): [`write_upgrade_request`] and
//! [`parse_upgrade_response`].
//!
//! # Accepted requests
//!
//! A request is accepted when all of these hold:
//!
//! - request line `GET <path> HTTP/1.1`, with `<path>` starting with `/`;
//! - an `Upgrade` header listing the token `websocket`;
//! - a `Connection` header listing the token `upgrade` (it may list others,
//!   such as `keep-alive`);
//! - `Sec-WebSocket-Version: 13`;
//! - exactly one `Sec-WebSocket-Key` of 24 base64 characters ending `==`
//!   (a base64-encoded 16-byte nonce).
//!
//! Header names and the `websocket`/`upgrade` tokens compare
//! case-insensitively; values are trimmed of spaces and tabs. The path is
//! returned to the caller, which decides whether it is served.
//!
//! The `Origin` header, if present, is returned too; a second `Origin` is
//! rejected with [`HandshakeError::DuplicateOrigin`]. Servers pass the
//! request to [`check_origin`] with their allowlist before replying, so a
//! page from another origin cannot open a link to the device.
//!
//! # Limits
//!
//! The header block, including its terminating blank line, must end within
//! [`MAX_HANDSHAKE_LEN`] bytes. A longer block is rejected with
//! [`HandshakeError::TooLarge`] as soon as that many bytes are buffered
//! without a terminator; a shorter unterminated block is
//! [`Parse::Incomplete`].
//!
//! # Traceability
//!
//! - REQ-LNK-020: upgrade request parse and accept key
//! - REQ-LNK-022: oversize handshakes and short output buffers are errors

use crate::cursor::{Cursor, Overflow};
use crate::ws::base64;
use crate::ws::Parse;

/// Largest accepted handshake header block, terminator included.
pub const MAX_HANDSHAKE_LEN: usize = 1024;

/// Length of a `Sec-WebSocket-Key` value.
pub const KEY_LEN: usize = 24;

/// Length of a `Sec-WebSocket-Accept` value (base64 of a 20-byte SHA-1).
pub const ACCEPT_LEN: usize = 28;

/// The RFC 6455 §1.3 GUID appended to the key before hashing.
pub const WEBSOCKET_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// Exact length of the response written by [`write_upgrade_response`].
pub const UPGRADE_RESPONSE_LEN: usize = RESPONSE_HEAD.len() + ACCEPT_LEN + RESPONSE_TAIL.len();

// The fixed key and accept lengths are the base64 lengths of a 16-byte
// nonce and a 20-byte SHA-1 digest; checked at compile time.
const _: () = assert!(matches!(base64::encoded_len(16), Some(KEY_LEN)));
const _: () = assert!(matches!(base64::encoded_len(20), Some(ACCEPT_LEN)));

const RESPONSE_HEAD: &[u8] = b"HTTP/1.1 101 Switching Protocols\r\n\
Upgrade: websocket\r\n\
Connection: Upgrade\r\n\
Sec-WebSocket-Accept: ";
const RESPONSE_TAIL: &[u8] = b"\r\n\r\n";
const HEADER_END: &[u8] = b"\r\n\r\n";

/// Handshake failures. Each one means the connection should be refused.
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandshakeError {
    /// No header terminator within [`MAX_HANDSHAKE_LEN`] bytes.
    TooLarge,
    /// The request method is not `GET`.
    NotGet,
    /// The request line is not `GET <path> HTTP/1.1` with an absolute path.
    BadRequestLine,
    /// A header line has no `:` or an empty or space-containing name.
    MalformedHeader,
    /// No `Upgrade` header listing `websocket`.
    MissingUpgrade,
    /// No `Connection` header listing `upgrade`.
    MissingConnectionUpgrade,
    /// `Sec-WebSocket-Version` is absent or not `13`.
    UnsupportedVersion,
    /// No `Sec-WebSocket-Key` header.
    MissingKey,
    /// The key is not 24 base64 characters ending in `==`, or appears twice.
    InvalidKey,
    /// The output buffer cannot hold the message being written.
    BufferTooSmall,
    /// A host or path to be written contains a space or control character,
    /// or the path does not start with `/`.
    InvalidTarget,
    /// The server's status line is not `HTTP/1.1 101`.
    BadStatus,
    /// The server sent no `Sec-WebSocket-Accept`.
    MissingAccept,
    /// The server's accept key does not match the one expected for our key.
    AcceptMismatch,
    /// The request carries more than one `Origin` header.
    DuplicateOrigin,
    /// The request's `Origin` is not in the server's allowlist
    /// (see [`check_origin`]).
    ForbiddenOrigin,
}

impl From<Overflow> for HandshakeError {
    fn from(_: Overflow) -> Self {
        HandshakeError::BufferTooSmall
    }
}

/// A validated `Sec-WebSocket-Key`: 24 base64 characters ending `==`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebSocketKey([u8; KEY_LEN]);

impl WebSocketKey {
    /// Validates a key value as received in a request header.
    ///
    /// # Errors
    ///
    /// [`HandshakeError::InvalidKey`] unless `value` is 22 base64 symbols
    /// followed by `==`.
    pub fn parse(value: &[u8]) -> Result<Self, HandshakeError> {
        let key: [u8; KEY_LEN] = value.try_into().map_err(|_| HandshakeError::InvalidKey)?;
        let (symbols, pad) = key.split_at(KEY_LEN - 2);
        if pad != b"==" || !symbols.iter().all(|b| base64::is_symbol(*b)) {
            return Err(HandshakeError::InvalidKey);
        }
        Ok(Self(key))
    }

    /// Builds the key a client sends from its 16-byte random nonce.
    /// The caller supplies the randomness; this crate has no entropy source.
    pub fn from_nonce(nonce: [u8; 16]) -> Self {
        let mut key = [0u8; KEY_LEN];
        // 16 bytes always encode to exactly 24 characters (checked above),
        // so the encoder cannot overflow and its length is not needed.
        let _ = base64::encode(&nonce, &mut key);
        Self(key)
    }

    /// The key characters.
    pub fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }
}

/// A `Sec-WebSocket-Accept` value: base64(SHA-1(key + GUID)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AcceptKey([u8; ACCEPT_LEN]);

impl AcceptKey {
    /// The accept key characters.
    pub fn as_bytes(&self) -> &[u8; ACCEPT_LEN] {
        &self.0
    }
}

/// Computes the accept key for `key` (RFC 6455 §4.2.2 step 5.4).
pub fn accept_key(key: &WebSocketKey) -> AcceptKey {
    let mut sha1 = sha1_smol::Sha1::new();
    sha1.update(key.as_bytes());
    sha1.update(WEBSOCKET_GUID);
    let digest = sha1.digest().bytes();
    let mut out = [0u8; ACCEPT_LEN];
    // 20 bytes always encode to exactly 28 characters (checked above).
    let _ = base64::encode(&digest, &mut out);
    AcceptKey(out)
}

/// A parsed, valid upgrade request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpgradeRequest<'a> {
    /// Request target, starting with `/`.
    pub path: &'a str,
    /// The client's key.
    pub key: WebSocketKey,
    /// The `Origin` header value, if the client sent one. Browsers always
    /// send it on a WebSocket upgrade; non-browser clients usually do not.
    pub origin: Option<&'a [u8]>,
}

/// Checks the request's `Origin` against `allowed`, which lists exact
/// origins such as `http://127.0.0.1:8080`.
///
/// A browser attaches `Origin` to every WebSocket upgrade and a page cannot
/// forge it, so this check stops an unrelated page open in the same browser
/// from connecting to a device or simulator on the local network
/// (cross-site WebSocket hijacking). A request without `Origin` comes from a
/// non-browser client, which could set any header anyway, and is allowed.
/// Comparison is exact and byte-wise, except that ASCII case is ignored.
///
/// # Errors
///
/// [`HandshakeError::ForbiddenOrigin`] when an `Origin` is present and
/// matches no entry of `allowed`.
pub fn check_origin(request: &UpgradeRequest<'_>, allowed: &[&[u8]]) -> Result<(), HandshakeError> {
    match request.origin {
        None => Ok(()),
        Some(origin) if allowed.iter().any(|a| a.eq_ignore_ascii_case(origin)) => Ok(()),
        Some(_) => Err(HandshakeError::ForbiddenOrigin),
    }
}

/// Parses an HTTP upgrade request from the bytes received so far.
///
/// Returns [`Parse::Incomplete`] until the blank line ending the headers
/// arrives, then the request and the number of bytes it occupied (any
/// bytes after that are already WebSocket frames).
///
/// # Errors
///
/// [`HandshakeError::TooLarge`] when [`MAX_HANDSHAKE_LEN`] bytes are
/// buffered without a terminator, otherwise the first failed check listed
/// in the module documentation.
pub fn parse_upgrade_request(buf: &[u8]) -> Result<Parse<UpgradeRequest<'_>>, HandshakeError> {
    let (head, consumed) = match split_head(buf)? {
        Parse::Incomplete => return Ok(Parse::Incomplete),
        Parse::Complete { value, consumed } => (value, consumed),
    };
    let mut lines = lines(head);
    let path = parse_request_line(lines.next().unwrap_or_default())?;

    let mut upgrade = false;
    let mut connection = false;
    let mut version = false;
    let mut key = None;
    let mut origin = None;
    for line in lines {
        let (name, value) = split_header(line)?;
        if name.eq_ignore_ascii_case(b"upgrade") {
            upgrade |= has_token(value, b"websocket");
        } else if name.eq_ignore_ascii_case(b"connection") {
            connection |= has_token(value, b"upgrade");
        } else if name.eq_ignore_ascii_case(b"sec-websocket-version") {
            version = value == b"13";
        } else if name.eq_ignore_ascii_case(b"sec-websocket-key") {
            if key.is_some() {
                return Err(HandshakeError::InvalidKey);
            }
            key = Some(WebSocketKey::parse(value)?);
        } else if name.eq_ignore_ascii_case(b"origin") {
            if origin.is_some() {
                return Err(HandshakeError::DuplicateOrigin);
            }
            origin = Some(value);
        }
    }
    if !upgrade {
        return Err(HandshakeError::MissingUpgrade);
    }
    if !connection {
        return Err(HandshakeError::MissingConnectionUpgrade);
    }
    if !version {
        return Err(HandshakeError::UnsupportedVersion);
    }
    let key = key.ok_or(HandshakeError::MissingKey)?;
    Ok(Parse::Complete {
        value: UpgradeRequest { path, key, origin },
        consumed,
    })
}

/// Writes the `101 Switching Protocols` response for `key` into `out`.
///
/// Returns the number of bytes written, always [`UPGRADE_RESPONSE_LEN`].
///
/// # Errors
///
/// [`HandshakeError::BufferTooSmall`] if `out` is shorter than
/// [`UPGRADE_RESPONSE_LEN`].
pub fn write_upgrade_response(key: &WebSocketKey, out: &mut [u8]) -> Result<usize, HandshakeError> {
    let mut cursor = Cursor::new(out);
    cursor.put(RESPONSE_HEAD)?;
    cursor.put(accept_key(key).as_bytes())?;
    cursor.put(RESPONSE_TAIL)?;
    Ok(cursor.position())
}

/// Writes a client upgrade request for `path` on `host` into `out`.
///
/// Returns the number of bytes written.
///
/// # Errors
///
/// - [`HandshakeError::InvalidTarget`] if `path` does not start with `/`,
///   or `host` or `path` is empty or contains a space or control character
///   (which would let it inject headers).
/// - [`HandshakeError::BufferTooSmall`] if `out` is too short.
pub fn write_upgrade_request(
    host: &str,
    path: &str,
    key: &WebSocketKey,
    out: &mut [u8],
) -> Result<usize, HandshakeError> {
    if !path.starts_with('/') || !is_plain_token(host) || !is_plain_token(path) {
        return Err(HandshakeError::InvalidTarget);
    }
    let mut cursor = Cursor::new(out);
    for part in [
        b"GET ".as_slice(),
        path.as_bytes(),
        b" HTTP/1.1\r\nHost: ",
        host.as_bytes(),
        b"\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: ",
        key.as_bytes(),
        b"\r\nSec-WebSocket-Version: 13\r\n\r\n",
    ] {
        cursor.put(part)?;
    }
    Ok(cursor.position())
}

/// Checks the server's handshake response to a request sent with `key`.
///
/// Returns [`Parse::Incomplete`] until the header block is complete, then
/// the number of bytes it occupied.
///
/// # Errors
///
/// [`HandshakeError::TooLarge`], [`HandshakeError::BadStatus`],
/// [`HandshakeError::MalformedHeader`], [`HandshakeError::MissingUpgrade`],
/// [`HandshakeError::MissingConnectionUpgrade`],
/// [`HandshakeError::MissingAccept`] or [`HandshakeError::AcceptMismatch`].
pub fn parse_upgrade_response(buf: &[u8], key: &WebSocketKey) -> Result<Parse<()>, HandshakeError> {
    let (head, consumed) = match split_head(buf)? {
        Parse::Incomplete => return Ok(Parse::Incomplete),
        Parse::Complete { value, consumed } => (value, consumed),
    };
    let mut lines = lines(head);
    let status = lines.next().unwrap_or_default();
    let mut parts = status.split(|b| *b == b' ');
    if parts.next() != Some(b"HTTP/1.1".as_slice()) || parts.next() != Some(b"101".as_slice()) {
        return Err(HandshakeError::BadStatus);
    }
    let expected = accept_key(key);
    let mut upgrade = false;
    let mut connection = false;
    let mut accept = None;
    for line in lines {
        let (name, value) = split_header(line)?;
        if name.eq_ignore_ascii_case(b"upgrade") {
            upgrade |= has_token(value, b"websocket");
        } else if name.eq_ignore_ascii_case(b"connection") {
            connection |= has_token(value, b"upgrade");
        } else if name.eq_ignore_ascii_case(b"sec-websocket-accept") {
            accept = Some(value == expected.as_bytes().as_slice());
        }
    }
    if !upgrade {
        return Err(HandshakeError::MissingUpgrade);
    }
    if !connection {
        return Err(HandshakeError::MissingConnectionUpgrade);
    }
    match accept {
        None => Err(HandshakeError::MissingAccept),
        Some(false) => Err(HandshakeError::AcceptMismatch),
        Some(true) => Ok(Parse::Complete {
            value: (),
            consumed,
        }),
    }
}

/// Finds the end of the header block within the first
/// [`MAX_HANDSHAKE_LEN`] bytes of `buf`. Returns the block without its
/// terminator and the length including it.
fn split_head(buf: &[u8]) -> Result<Parse<&[u8]>, HandshakeError> {
    let scan = buf.get(..MAX_HANDSHAKE_LEN).unwrap_or(buf);
    match scan.windows(HEADER_END.len()).position(|w| w == HEADER_END) {
        Some(end) => {
            let head = scan.get(..end).ok_or(HandshakeError::TooLarge)?;
            let consumed = end
                .checked_add(HEADER_END.len())
                .ok_or(HandshakeError::TooLarge)?;
            Ok(Parse::Complete {
                value: head,
                consumed,
            })
        }
        None if buf.len() >= MAX_HANDSHAKE_LEN => Err(HandshakeError::TooLarge),
        None => Ok(Parse::Incomplete),
    }
}

/// Splits a header block into lines, dropping each line's trailing `\r`.
fn lines(head: &[u8]) -> impl Iterator<Item = &[u8]> {
    head.split(|b| *b == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
}

/// Validates `GET <path> HTTP/1.1` and returns the path.
fn parse_request_line(line: &[u8]) -> Result<&str, HandshakeError> {
    let mut parts = line.split(|b| *b == b' ');
    let method = parts.next().unwrap_or_default();
    if method != b"GET" {
        return Err(if method.is_empty() {
            HandshakeError::BadRequestLine
        } else {
            HandshakeError::NotGet
        });
    }
    let target = parts.next().ok_or(HandshakeError::BadRequestLine)?;
    let version = parts.next().ok_or(HandshakeError::BadRequestLine)?;
    if version != b"HTTP/1.1" || parts.next().is_some() || !target.starts_with(b"/") {
        return Err(HandshakeError::BadRequestLine);
    }
    core::str::from_utf8(target).map_err(|_| HandshakeError::BadRequestLine)
}

/// Splits `Name: value` into the name and the trimmed value.
fn split_header(line: &[u8]) -> Result<(&[u8], &[u8]), HandshakeError> {
    let colon = line
        .iter()
        .position(|b| *b == b':')
        .ok_or(HandshakeError::MalformedHeader)?;
    let (name, rest) = line
        .split_at_checked(colon)
        .ok_or(HandshakeError::MalformedHeader)?;
    if name.is_empty()
        || name
            .iter()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err(HandshakeError::MalformedHeader);
    }
    let value = rest.get(1..).unwrap_or_default();
    Ok((name, trim(value)))
}

/// True if the comma-separated `list` contains `token`, ignoring ASCII case.
fn has_token(list: &[u8], token: &[u8]) -> bool {
    list.split(|b| *b == b',')
        .any(|t| trim(t).eq_ignore_ascii_case(token))
}

/// Trims spaces and horizontal tabs from both ends.
fn trim(bytes: &[u8]) -> &[u8] {
    let is_ws = |b: &u8| *b == b' ' || *b == b'\t';
    let start = bytes.iter().position(|b| !is_ws(b)).unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !is_ws(b))
        .map_or(start, |i| i.saturating_add(1));
    bytes.get(start..end).unwrap_or_default()
}

/// True if `s` is non-empty and has no space or control character.
fn is_plain_token(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic() || !b.is_ascii())
}

// test code: a panic is a test failure, which is the intended reporting mechanism
#[cfg_attr(test, allow(clippy::expect_used, clippy::panic))]
#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_KEY: &[u8] = b"dGhlIHNhbXBsZSBub25jZQ==";

    /// RFC 6455 §1.3 and §4.2.2 request, as a browser sends it.
    const BROWSER_REQUEST: &[u8] = b"GET /link HTTP/1.1\r\n\
Host: server.example.com\r\n\
Upgrade: websocket\r\n\
Connection: keep-alive, Upgrade\r\n\
Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
Origin: http://example.com\r\n\
Sec-WebSocket-Version: 13\r\n\r\n";

    fn complete<T>(p: Parse<T>) -> (T, usize) {
        match p {
            Parse::Complete { value, consumed } => (value, consumed),
            Parse::Incomplete => panic!("expected a complete parse"),
        }
    }

    fn key() -> WebSocketKey {
        WebSocketKey::parse(SAMPLE_KEY).expect("valid sample key")
    }

    /// RFC 6455 §1.3: key `dGhlIHNhbXBsZSBub25jZQ==` gives accept
    /// `s3pPLMBiTxaQ9kYGzzhZRbK+xOo=`.
    /// Verifies: REQ-LNK-020
    #[test]
    fn rfc6455_accept_key_vector() {
        assert_eq!(
            accept_key(&key()).as_bytes(),
            b"s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    /// A browser-style request parses: path, key and the consumed length
    /// (which excludes bytes after the blank line) come back.
    /// Verifies: REQ-LNK-020
    #[test]
    fn parses_browser_request() {
        let mut buf = [0u8; 512];
        let (head, tail) = buf.split_at_mut(BROWSER_REQUEST.len());
        head.copy_from_slice(BROWSER_REQUEST);
        // A frame byte already in the buffer after the request.
        *tail.first_mut().expect("room") = 0x82;
        let input = buf.get(..BROWSER_REQUEST.len() + 1).expect("room");
        let (req, consumed) = complete(parse_upgrade_request(input).expect("valid"));
        assert_eq!(req.path, "/link");
        assert_eq!(req.key, key());
        assert_eq!(consumed, BROWSER_REQUEST.len());
    }

    /// Header names and tokens match regardless of case; values are trimmed.
    /// Verifies: REQ-LNK-020
    #[test]
    fn header_matching_is_case_insensitive() {
        let req = b"GET / HTTP/1.1\r\nhOsT: x\r\nUPGRADE:WebSocket\r\n\
connection:  upgrade \r\nsec-websocket-key:\tdGhlIHNhbXBsZSBub25jZQ==\r\n\
SEC-WEBSOCKET-VERSION: 13\r\n\r\n";
        let (r, _) = complete(parse_upgrade_request(req).expect("valid"));
        assert_eq!(r.path, "/");
        assert_eq!(r.key, key());
    }

    /// Every strict prefix of a valid request is incomplete, never an error
    /// and never a premature success.
    /// Verifies: REQ-LNK-020
    #[test]
    fn partial_request_is_incomplete() {
        for cut in 0..BROWSER_REQUEST.len() {
            let got = parse_upgrade_request(BROWSER_REQUEST.get(..cut).expect("cut < len"));
            assert_eq!(got, Ok(Parse::Incomplete), "cut {cut}");
        }
    }

    /// Fault injection: each missing or wrong element is reported with its
    /// own error, including an empty method, a header name that is empty or
    /// holds whitespace or a control byte, and a correctly padded key with a
    /// non-base64 symbol.
    /// Verifies: REQ-LNK-020
    #[test]
    fn malformed_requests_are_rejected() {
        let k = "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n";
        let v = "Sec-WebSocket-Version: 13\r\n";
        let u = "Upgrade: websocket\r\n";
        let c = "Connection: Upgrade\r\n";
        let cases: [(&str, HandshakeError); 18] = [
            ("POST / HTTP/1.1\r\n", HandshakeError::NotGet),
            (" / HTTP/1.1\r\n", HandshakeError::BadRequestLine),
            ("GET / HTTP/1.1\r\n: x\r\n", HandshakeError::MalformedHeader),
            ("GET / HTTP/1.1\r\nX Y: z\r\n", HandshakeError::MalformedHeader),
            ("GET / HTTP/1.1\r\nX\x01Y: z\r\n", HandshakeError::MalformedHeader),
            ("GET / HTTP/1.1\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZ!==\r\n", HandshakeError::InvalidKey),
            ("GET / HTTP/1.0\r\n", HandshakeError::BadRequestLine),
            ("GET link HTTP/1.1\r\n", HandshakeError::BadRequestLine),
            ("GET /\r\n", HandshakeError::BadRequestLine),
            ("GET / HTTP/1.1 extra\r\n", HandshakeError::BadRequestLine),
            ("GET / HTTP/1.1\r\nNoColon\r\n", HandshakeError::MalformedHeader),
            ("GET / HTTP/1.1\r\nUpgrade: h2c\r\nConnection: Upgrade\r\n", HandshakeError::MissingUpgrade),
            ("GET / HTTP/1.1\r\nUpgrade: websocket\r\nConnection: close\r\n", HandshakeError::MissingConnectionUpgrade),
            ("GET / HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 8\r\n", HandshakeError::UnsupportedVersion),
            ("GET / HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n", HandshakeError::UnsupportedVersion),
            ("GET / HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\n", HandshakeError::MissingKey),
            ("GET / HTTP/1.1\r\nSec-WebSocket-Key: short==\r\n", HandshakeError::InvalidKey),
            ("GET / HTTP/1.1\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ*=\r\n", HandshakeError::InvalidKey),
        ];
        for (head, expected) in cases {
            let mut buf = [0u8; 512];
            let mut cursor = Cursor::new(&mut buf);
            cursor.put(head.as_bytes()).expect("fits");
            cursor.put(b"\r\n").expect("fits");
            let n = cursor.position();
            let input = buf.get(..n).expect("n <= buf");
            assert_eq!(parse_upgrade_request(input), Err(expected), "{head:?}");
        }
        // A duplicated key header is refused.
        let mut buf = [0u8; 512];
        let mut cursor = Cursor::new(&mut buf);
        for part in ["GET / HTTP/1.1\r\n", u, c, v, k, k, "\r\n"] {
            cursor.put(part.as_bytes()).expect("fits");
        }
        let n = cursor.position();
        assert_eq!(
            parse_upgrade_request(buf.get(..n).expect("n <= buf")),
            Err(HandshakeError::InvalidKey)
        );
    }

    /// Oversize: `MAX_HANDSHAKE_LEN` bytes with no terminator is rejected;
    /// one byte fewer is still incomplete; a request whose terminator ends
    /// exactly at the limit is accepted.
    /// Verifies: REQ-LNK-022
    #[test]
    fn oversize_handshake_is_rejected() {
        let mut buf = [b'a'; MAX_HANDSHAKE_LEN + 16];
        let at_limit = buf.get(..MAX_HANDSHAKE_LEN).expect("room");
        assert_eq!(
            parse_upgrade_request(at_limit),
            Err(HandshakeError::TooLarge)
        );
        let below = buf.get(..MAX_HANDSHAKE_LEN - 1).expect("room");
        assert_eq!(parse_upgrade_request(below), Ok(Parse::Incomplete));
        assert_eq!(parse_upgrade_request(&buf), Err(HandshakeError::TooLarge));

        // Pad a valid request with a long header so it ends exactly at the limit.
        let start = b"GET / HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nX-Pad: ";
        let (head, rest) = buf.split_at_mut(start.len());
        head.copy_from_slice(start);
        let pad_len = MAX_HANDSHAKE_LEN - start.len() - HEADER_END.len();
        let (_, end) = rest.split_at_mut(pad_len);
        end.get_mut(..HEADER_END.len())
            .expect("room")
            .copy_from_slice(HEADER_END);
        let exact = buf.get(..MAX_HANDSHAKE_LEN).expect("room");
        let (_, consumed) = complete(parse_upgrade_request(exact).expect("fits the limit"));
        assert_eq!(consumed, MAX_HANDSHAKE_LEN);
    }

    /// The 101 response has the exact RFC layout and length; a buffer one
    /// byte short is an error.
    /// Verifies: REQ-LNK-020, REQ-LNK-022
    #[test]
    fn writes_upgrade_response() {
        let mut out = [0u8; 256];
        let n = write_upgrade_response(&key(), &mut out).expect("fits");
        assert_eq!(n, UPGRADE_RESPONSE_LEN);
        assert_eq!(
            out.get(..n),
            Some(
                b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
Connection: Upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n"
                    .as_slice()
            )
        );
        let mut short = [0u8; UPGRADE_RESPONSE_LEN - 1];
        assert_eq!(
            write_upgrade_response(&key(), &mut short),
            Err(HandshakeError::BufferTooSmall)
        );
    }

    /// Client and server halves interoperate: the client request parses on
    /// the server, and the server's response satisfies the client check.
    /// The RFC sample nonce encodes to the RFC sample key.
    /// Verifies: REQ-LNK-020
    #[test]
    fn client_and_server_handshake_interoperate() {
        let client_key = WebSocketKey::from_nonce(*b"the sample nonce");
        assert_eq!(client_key, key());
        let mut req = [0u8; 256];
        let n =
            write_upgrade_request("127.0.0.1:8080", "/link", &client_key, &mut req).expect("fits");
        let (parsed, consumed) =
            complete(parse_upgrade_request(req.get(..n).expect("n")).expect("valid"));
        assert_eq!(
            (parsed.path, parsed.key, consumed),
            ("/link", client_key, n)
        );

        let mut resp = [0u8; 256];
        let m = write_upgrade_response(&parsed.key, &mut resp).expect("fits");
        let response = resp.get(..m).expect("m");
        assert_eq!(
            parse_upgrade_response(response, &client_key),
            Ok(Parse::Complete {
                value: (),
                consumed: m
            })
        );
        for cut in 0..m {
            let prefix = response.get(..cut).expect("cut < m");
            assert_eq!(
                parse_upgrade_response(prefix, &client_key),
                Ok(Parse::Incomplete)
            );
        }
        let other = WebSocketKey::from_nonce([0u8; 16]);
        assert_eq!(
            parse_upgrade_response(response, &other),
            Err(HandshakeError::AcceptMismatch)
        );
    }

    /// Fault injection on the client side: wrong status, missing accept,
    /// header-injecting targets and short buffers.
    /// Verifies: REQ-LNK-020, REQ-LNK-022
    #[test]
    fn client_side_rejections() {
        let k = key();
        assert_eq!(
            parse_upgrade_response(b"HTTP/1.1 200 OK\r\n\r\n", &k),
            Err(HandshakeError::BadStatus)
        );
        assert_eq!(
            parse_upgrade_response(
                b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n",
                &k
            ),
            Err(HandshakeError::MissingAccept)
        );
        let mut out = [0u8; 256];
        for (host, path) in [
            ("h", "nopath"),
            ("h", "/a b"),
            ("h\r\nX: y", "/"),
            ("", "/"),
        ] {
            assert_eq!(
                write_upgrade_request(host, path, &k, &mut out),
                Err(HandshakeError::InvalidTarget)
            );
        }
        let mut short = [0u8; 32];
        assert_eq!(
            write_upgrade_request("h", "/", &k, &mut short),
            Err(HandshakeError::BufferTooSmall)
        );
    }

    /// Fault injection on the response: a status line that is not
    /// `HTTP/1.1`, and a 101 response lacking `Upgrade: websocket` or
    /// `Connection: Upgrade`, are each rejected with their own error.
    /// Verifies: REQ-LNK-020
    #[test]
    fn response_missing_elements_are_rejected() {
        let k = key();
        let cases: [(&[u8], HandshakeError); 3] = [
            (
                b"HTTP/1.0 101 Switching Protocols\r\n\r\n",
                HandshakeError::BadStatus,
            ),
            (
                b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\n\
Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n",
                HandshakeError::MissingUpgrade,
            ),
            (
                b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n",
                HandshakeError::MissingConnectionUpgrade,
            ),
        ];
        for (response, expected) in cases {
            assert_eq!(parse_upgrade_response(response, &k), Err(expected));
        }
    }

    /// A 101 response with headers beyond the three the client checks is
    /// accepted; unrelated headers are ignored.
    /// Verifies: REQ-LNK-020
    #[test]
    fn response_with_extra_headers_is_accepted() {
        let response = b"HTTP/1.1 101 Switching Protocols\r\nServer: sim\r\n\
Upgrade: websocket\r\nConnection: Upgrade\r\n\
Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n";
        assert_eq!(
            parse_upgrade_response(response, &key()),
            Ok(Parse::Complete {
                value: (),
                consumed: response.len()
            })
        );
    }

    fn parsed(request: &[u8]) -> UpgradeRequest<'_> {
        complete(parse_upgrade_request(request).expect("valid request")).0
    }

    /// Verifies: REQ-LNK-023
    #[test]
    fn origin_is_exposed_and_checked_against_allowlist() {
        let req = parsed(BROWSER_REQUEST);
        assert_eq!(req.origin, Some(&b"http://example.com"[..]));
        assert_eq!(check_origin(&req, &[b"http://example.com"]), Ok(()));
        assert_eq!(check_origin(&req, &[b"HTTP://EXAMPLE.COM"]), Ok(()));
        assert_eq!(
            check_origin(&req, &[b"http://127.0.0.1:8080"]),
            Err(HandshakeError::ForbiddenOrigin)
        );
        assert_eq!(
            check_origin(&req, &[b"http://example.com.evil"]),
            Err(HandshakeError::ForbiddenOrigin)
        );
        assert_eq!(
            check_origin(&req, &[]),
            Err(HandshakeError::ForbiddenOrigin)
        );
    }

    /// Verifies: REQ-LNK-023
    #[test]
    fn request_without_origin_is_allowed() {
        let request = b"GET /ws HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\n\
Connection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
Sec-WebSocket-Version: 13\r\n\r\n";
        let req = parsed(request);
        assert_eq!(req.origin, None);
        assert_eq!(check_origin(&req, &[]), Ok(()));
    }

    /// Verifies: REQ-LNK-023
    #[test]
    fn duplicate_origin_is_rejected() {
        let request = b"GET /ws HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\n\
Connection: Upgrade\r\nOrigin: http://a\r\nOrigin: http://b\r\n\
Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n";
        assert_eq!(
            parse_upgrade_request(request),
            Err(HandshakeError::DuplicateOrigin)
        );
    }
}
