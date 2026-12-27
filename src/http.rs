//! A small HTTP/1.1 server: enough to answer browsers, beacons and report readers behind a
//! reverse proxy. Each connection carries one request and is closed after the response.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

/// The largest request head (request line and headers) accepted, in bytes.
pub const MAX_HEAD_BYTES: usize = 16 * 1024;

/// The largest request body read, in bytes. Routes may accept less.
pub const MAX_BODY_BYTES: usize = 64 * 1024;

/// How long a connection may sit idle while it is read or written.
pub const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// One HTTP request: its method, the path and raw query string of its target, its headers
/// (names lowercased) and its body.
#[derive(Clone, Debug, Default)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    /// A request for `target`, such as `/api/report?from=2026-12-01`.
    pub fn new(method: &str, target: &str) -> Request {
        let (path, query) = match target.split_once('?') {
            Some((p, q)) => (p, q),
            None => (target, ""),
        };
        Request {
            method: method.to_string(),
            path: path.to_string(),
            query: query.to_string(),
            ..Request::default()
        }
    }

    pub fn with_header(mut self, name: &str, value: &str) -> Request {
        self.headers.push((name.to_ascii_lowercase(), value.to_string()));
        self
    }

    pub fn with_body(mut self, body: impl Into<Vec<u8>>) -> Request {
        self.body = body.into();
        self
    }

    /// The first header called `name`, ignoring case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The token of an `Authorization: Bearer <token>` header.
    pub fn bearer(&self) -> Option<&str> {
        let value = self.header("authorization")?.trim();
        let (scheme, token) = value.split_once(' ')?;
        if scheme.eq_ignore_ascii_case("bearer") {
            Some(token.trim())
        } else {
            None
        }
    }
}

/// One HTTP response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    /// A response with `status` and an empty body.
    pub fn status(status: u16) -> Response {
        Response {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    /// `204 No Content`.
    pub fn no_content() -> Response {
        Response::status(204)
    }

    /// A response with `body` of type `content_type`.
    pub fn text(status: u16, content_type: &str, body: impl Into<Vec<u8>>) -> Response {
        Response {
            status,
            headers: vec![("content-type".into(), content_type.into())],
            body: body.into(),
        }
    }

    /// `value` as a JSON body.
    pub fn json<T: serde::Serialize>(status: u16, value: &T) -> Response {
        let body = serde_json::to_vec(value).expect("report types always serialize");
        Response::text(status, "application/json; charset=utf-8", body)
    }

    pub fn with_header(mut self, name: &str, value: &str) -> Response {
        self.headers.push((name.to_ascii_lowercase(), value.to_string()));
        self
    }

    /// The first header called `name`, ignoring case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The body as text, or "" when it is not UTF-8.
    pub fn body_text(&self) -> &str {
        std::str::from_utf8(&self.body).unwrap_or("")
    }
}

/// The standard reason phrase for the statuses this server sends.
fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        411 => "Length Required",
        413 => "Content Too Large",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        505 => "HTTP Version Not Supported",
        _ => "",
    }
}

/// Reads one request from `r`. A request that cannot be served gives the error response to send.
pub fn read_request(r: impl Read) -> Result<Request, Response> {
    let mut reader = BufReader::new(r);
    let mut head_bytes = 0usize;
    let mut read_line = |reader: &mut BufReader<_>| -> Result<String, Response> {
        let mut line = Vec::new();
        let limit = (MAX_HEAD_BYTES - head_bytes + 1) as u64;
        let n = reader
            .by_ref()
            .take(limit)
            .read_until(b'\n', &mut line)
            .map_err(io_status)?;
        head_bytes += n;
        if head_bytes > MAX_HEAD_BYTES {
            return Err(Response::status(431));
        }
        if n == 0 || !line.ends_with(b"\n") {
            return Err(Response::status(400));
        }
        let text = String::from_utf8(line).map_err(|_| Response::status(400))?;
        Ok(text.trim_end_matches(['\r', '\n']).to_string())
    };

    let request_line = read_line(&mut reader)?;
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(Response::status(400));
    };
    if !version.starts_with("HTTP/1.") {
        return Err(Response::status(505));
    }
    if method.is_empty() || !method.bytes().all(|b| b.is_ascii_uppercase()) || !target.starts_with('/') {
        return Err(Response::status(400));
    }
    let mut req = Request::new(method, target);

    loop {
        let line = read_line(&mut reader)?;
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(Response::status(400));
        };
        if name.is_empty() || name.contains([' ', '\t']) {
            return Err(Response::status(400));
        }
        req = req.with_header(name, value.trim());
    }

    if req.header("transfer-encoding").is_some() {
        return Err(Response::status(411));
    }
    let length = match req.header("content-length") {
        None => 0,
        Some(v) => v.parse::<usize>().map_err(|_| Response::status(400))?,
    };
    if length > MAX_BODY_BYTES {
        return Err(Response::status(413));
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).map_err(io_status)?;
    req.body = body;
    Ok(req)
}

fn io_status(e: io::Error) -> Response {
    match e.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => Response::status(408),
        _ => Response::status(400),
    }
}

/// Writes `resp` to `w`; with `head_only` (a `HEAD` request) the body is left out.
pub fn write_response(mut w: impl Write, resp: &Response, head_only: bool) -> io::Result<()> {
    let mut out = format!("HTTP/1.1 {} {}\r\n", resp.status, reason(resp.status)).into_bytes();
    for (name, value) in &resp.headers {
        out.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
    }
    if resp.status != 204 {
        out.extend_from_slice(format!("content-length: {}\r\n", resp.body.len()).as_bytes());
    }
    out.extend_from_slice(b"connection: close\r\n\r\n");
    if !head_only && resp.status != 204 {
        out.extend_from_slice(&resp.body);
    }
    w.write_all(&out)?;
    w.flush()
}

/// Accepts connections on `listener` until it fails, answering each with `handler` on its
/// own thread.
pub fn serve<H>(listener: TcpListener, handler: H) -> io::Result<()>
where
    H: Fn(&Request) -> Response + Send + Sync + 'static,
{
    let handler = Arc::new(handler);
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(s) => s,
            // A client that gave up before it was accepted does not stop the server.
            Err(e) if e.kind() == io::ErrorKind::ConnectionAborted => continue,
            Err(e) => return Err(e),
        };
        let handler = Arc::clone(&handler);
        thread::spawn(move || {
            let _ = answer(stream, &*handler);
        });
    }
    Ok(())
}

fn answer(stream: TcpStream, handler: &(dyn Fn(&Request) -> Response + Send + Sync)) -> io::Result<()> {
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let (resp, head_only) = match read_request(&stream) {
        Ok(req) => (handler(&req), req.method == "HEAD"),
        Err(resp) => (resp, false),
    };
    write_response(&stream, &resp, head_only)?;
    stream.shutdown(std::net::Shutdown::Write)?;
    // Read what the client still sends, such as a refused body, so closing does not reset the
    // connection before the client has read the response.
    stream.set_read_timeout(Some(LINGER_TIMEOUT))?;
    io::copy(&mut (&stream).take(MAX_LINGER_BYTES), &mut io::sink()).map(|_| ())
}

/// How long, and for how many bytes, a connection is drained after its response.
const LINGER_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_LINGER_BYTES: u64 = 1024 * 1024;

/// The `key=value` pairs of a URL query or form body, with `+` and `%XX` decoded. Malformed
/// escapes are kept as they are, and bytes that are not UTF-8 become U+FFFD.
pub fn parse_form(s: &str) -> Vec<(String, String)> {
    s.split('&')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let (k, v) = part.split_once('=').unwrap_or((part, ""));
            (decode_component(k), decode_component(v))
        })
        .collect()
}

/// The value of the first pair called `key`.
pub fn form_get<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn decode_component(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => match (
                bytes.get(i + 1).and_then(|&b| hex(b)),
                bytes.get(i + 2).and_then(|&b| hex(b)),
            ) {
                (Some(hi), Some(lo)) => {
                    out.push(hi * 16 + lo);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(b: u8) -> Option<u8> {
    (b as char).to_digit(16).map(|d| d as u8)
}

/// `s` percent-encoded for a URL query value: everything but `A-Z a-z 0-9 - _ . ~` is escaped.
pub fn encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forms_decode_plus_and_percent_escapes() {
        let pairs = parse_form("a=1+2&b=%E2%9C%93&c&d=100%&e=%zz&a=second");
        assert_eq!(form_get(&pairs, "a"), Some("1 2"));
        assert_eq!(form_get(&pairs, "b"), Some("✓"));
        assert_eq!(form_get(&pairs, "c"), Some(""));
        assert_eq!(form_get(&pairs, "d"), Some("100%"));
        assert_eq!(form_get(&pairs, "e"), Some("%zz"));
        assert_eq!(form_get(&pairs, "missing"), None);
    }

    #[test]
    fn components_encode_everything_but_unreserved_characters() {
        assert_eq!(encode_component("a b&c=d/é~"), "a%20b%26c%3Dd%2F%C3%A9~");
    }

    #[test]
    fn requests_parse_target_headers_and_body() {
        let raw = "POST /e?x=1 HTTP/1.1\r\nHost: a\r\nContent-Length: 5\r\nUser-Agent: Firefox\r\n\r\nhello";
        let req = read_request(raw.as_bytes()).unwrap();
        assert_eq!(
            (req.method.as_str(), req.path.as_str(), req.query.as_str()),
            ("POST", "/e", "x=1")
        );
        assert_eq!(req.header("USER-AGENT"), Some("Firefox"));
        assert_eq!(req.body, b"hello");
    }

    #[test]
    fn bad_requests_get_an_error_status() {
        let status = |raw: &str| read_request(raw.as_bytes()).unwrap_err().status;
        assert_eq!(status(""), 400);
        assert_eq!(status("GET /\r\n\r\n"), 400);
        assert_eq!(status("GET / HTTP/2\r\n\r\n"), 505);
        assert_eq!(status("GET / HTTP/1.1\r\nno colon\r\n\r\n"), 400);
        assert_eq!(status("POST / HTTP/1.1\r\nContent-Length: x\r\n\r\n"), 400);
        assert_eq!(status("POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n"), 411);
        assert_eq!(status("POST / HTTP/1.1\r\nContent-Length: 99999999\r\n\r\n"), 413);
        assert_eq!(status("POST / HTTP/1.1\r\nContent-Length: 9\r\n\r\nshort"), 400);
        let huge = format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(MAX_HEAD_BYTES));
        assert_eq!(status(&huge), 431);
    }

    #[test]
    fn bearer_tokens_are_read_from_authorization() {
        let req = Request::new("GET", "/").with_header("Authorization", "Bearer s3cret");
        assert_eq!(req.bearer(), Some("s3cret"));
        let basic = Request::new("GET", "/").with_header("Authorization", "Basic abc");
        assert_eq!(basic.bearer(), None);
    }

    #[test]
    fn responses_are_written_with_length_and_close() {
        let mut out = Vec::new();
        write_response(&mut out, &Response::text(200, "text/plain", "hi"), false).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 2\r\nconnection: close\r\n\r\nhi"
        );
        let mut head = Vec::new();
        write_response(&mut head, &Response::no_content(), true).unwrap();
        assert_eq!(
            String::from_utf8(head).unwrap(),
            "HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n"
        );
    }
}
