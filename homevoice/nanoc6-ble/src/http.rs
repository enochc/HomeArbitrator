//! Just enough HTTP/1.1 request parsing for the scanner's settings endpoint.
//!
//! Plain `core` only, tested on the host in `beacon-tests/`.

#[derive(Debug, PartialEq, Eq)]
pub struct Request<'a> {
    pub method: &'a str,
    pub path: &'a str,
    /// The token from `Authorization: Bearer <token>`, if any.
    pub bearer: Option<&'a str>,
    pub body: &'a [u8],
}

#[derive(Debug, PartialEq, Eq)]
pub enum Parse<'a> {
    /// Headers or body not all here yet; read more.
    Partial,
    Bad,
    Done(Request<'a>),
}

/// Parse `buf` holding the bytes read so far.
pub fn parse(buf: &[u8]) -> Parse<'_> {
    let Some(head_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Parse::Partial;
    };
    let Ok(head) = core::str::from_utf8(&buf[..head_end]) else {
        return Parse::Bad;
    };
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let (Some(method), Some(path)) = (first.next(), first.next()) else {
        return Parse::Bad;
    };
    let mut content_length = 0usize;
    let mut bearer = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            return Parse::Bad;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            let Ok(n) = value.parse() else { return Parse::Bad };
            content_length = n;
        } else if name.eq_ignore_ascii_case("authorization")
            && let Some((scheme, token)) = value.split_once(' ')
            && scheme.eq_ignore_ascii_case("bearer")
        {
            bearer = Some(token.trim());
        }
    }
    let body_start = head_end + 4;
    if buf.len() < body_start + content_length {
        return Parse::Partial;
    }
    Parse::Done(Request {
        method,
        path: path.split('?').next().unwrap_or(path),
        bearer,
        body: &buf[body_start..body_start + content_length],
    })
}

/// Compare tokens without stopping at the first difference.
pub fn token_matches(given: Option<&str>, expected: &str) -> bool {
    let Some(given) = given else { return false };
    if given.len() != expected.len() || expected.is_empty() {
        return false;
    }
    given.bytes().zip(expected.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}
