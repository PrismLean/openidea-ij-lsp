//! LSP frame codec.
//!
//! A frame is `Content-Length: N\r\n` (plus any other headers) `\r\n` and `N`
//! bytes of JSON. Headers are kept verbatim so a frame we do not understand can
//! still be forwarded unchanged — the proxy must never be the reason a client
//! and the server disagree about framing.

use std::io::{self, BufRead};

/// One frame as it came off the wire, plus where its JSON body starts.
pub struct Frame {
    pub raw: Vec<u8>,
    body_at: usize,
}

impl Frame {
    pub fn body(&self) -> &[u8] {
        &self.raw[self.body_at..]
    }
}

/// Reads one frame. `Ok(None)` means the peer closed the stream.
pub fn read<R: BufRead>(reader: &mut R) -> io::Result<Option<Frame>> {
    let mut raw = Vec::with_capacity(1024);
    let mut length: Option<usize> = None;

    loop {
        let mut line = Vec::new();
        // `read_until` returns 0 only at EOF; a stream that ends between frames
        // is a normal shutdown, one that ends mid-header is not.
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 {
            return Ok(None);
        }
        raw.extend_from_slice(&line);

        let mut trimmed = line.as_slice();
        if let Some(rest) = trimmed.strip_suffix(b"\n") {
            trimmed = rest;
        }
        if let Some(rest) = trimmed.strip_suffix(b"\r") {
            trimmed = rest;
        }
        if trimmed.is_empty() {
            break;
        }
        const NAME: &[u8] = b"content-length:";
        if trimmed.len() >= NAME.len() && trimmed[..NAME.len()].eq_ignore_ascii_case(NAME) {
            let value = String::from_utf8_lossy(&trimmed[NAME.len()..]);
            length = value.trim().parse().ok();
        }
    }

    let body_at = raw.len();
    if let Some(length) = length {
        let mut body = vec![0u8; length];
        reader.read_exact(&mut body)?;
        raw.extend_from_slice(&body);
    }
    Ok(Some(Frame { raw, body_at }))
}

/// Wraps a JSON body in its `Content-Length` header.
pub fn encode(body: &[u8]) -> Vec<u8> {
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    let mut out = Vec::with_capacity(header.len() + body.len());
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(body);
    out
}
