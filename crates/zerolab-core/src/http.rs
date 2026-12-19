//! Bounded HTTP. The app shells out to `curl` (a static glibc binary resolves names badly on another glibc, and an unbounded
//! answer was a finding in `zerotier`); tests use a fake. Never a home-made client.
use std::process::{Command, Stdio};

/// Limits of every request.
pub const MAX_BYTES: usize = 1 << 20;
pub const TIMEOUT_S: u32 = 6;

#[derive(Debug, Clone, Default)]
pub struct Request {
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
    /// Accept a self-signed certificate (Proxmox and TrueNAS ship one).
    pub insecure: bool,
    /// Talk to this unix socket (Docker): `curl --unix-socket`.
    pub unix_socket: Option<String>,
    /// Sent as the `Cookie:` header (qBittorrent's `SID` session): `curl -b`.
    pub cookie: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Response {
    pub status: u16,
    pub body: String,
    /// Answer headers with the names as sent (`Set-Cookie`, ...): `curl -D -`. Empty for a fake.
    pub headers: Vec<(String, String)>,
}

pub trait Http: Send + Sync {
    fn send(&self, req: &Request) -> Result<Response, String>;
}

/// `curl -D -` writes the header block, a blank line, then the body. The status line is dropped and
/// every `Name: value` pair is kept, so a `Set-Cookie` can be read without a second connection.
fn split_answer(text: &str) -> (Vec<(String, String)>, &str) {
    let boundary = text.find("\r\n\r\n").map(|i| (i, 4)).or_else(|| text.find("\n\n").map(|i| (i, 2)));
    let Some((end, len)) = boundary else {
        return (Vec::new(), text);
    };
    let mut headers = Vec::new();
    for line in text[..end].lines() {
        if line.starts_with("HTTP/") {
            continue;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    (headers, &text[end + len..])
}

/// The real thing: external `curl`, size and time bounded.
pub struct Curl;

impl Http for Curl {
    fn send(&self, req: &Request) -> Result<Response, String> {
        let mut cmd = Command::new("curl");
        cmd.args(["-sS", "--max-time", &TIMEOUT_S.to_string(), "--max-filesize", &MAX_BYTES.to_string()])
            .args(["-X", if req.method.is_empty() { "GET" } else { req.method }])
            .args(["-D", "-"])
            .args(["-w", "\n%{http_code}"]);
        if let Some(s) = &req.unix_socket {
            cmd.args(["--unix-socket", s]);
        }
        if req.insecure {
            cmd.arg("-k");
        }
        for (k, v) in &req.headers {
            cmd.args(["-H", &format!("{k}: {v}")]);
        }
        if let Some(b) = &req.body {
            cmd.args(["--data-binary", b]);
        }
        if let Some(c) = &req.cookie {
            cmd.args(["-b", c]);
        }
        cmd.arg(&req.url).stdin(Stdio::null()).stderr(Stdio::piped());
        let out = cmd.output().map_err(|e| format!("curl: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        let text = String::from_utf8_lossy(&out.stdout[..out.stdout.len().min(MAX_BYTES + 8)]).into_owned();
        let (head, code) = text.rsplit_once('\n').ok_or("empty answer")?;
        let status = code.trim().parse().map_err(|_| "bad status")?;
        let (headers, body) = split_answer(head);
        Ok(Response { status, body: body.to_string(), headers })
    }
}

/// Test double: answers by URL suffix.
#[cfg(test)]
pub struct Fake(pub Vec<(&'static str, u16, &'static str)>);

#[cfg(test)]
impl Http for Fake {
    fn send(&self, req: &Request) -> Result<Response, String> {
        self.0
            .iter()
            .find(|(s, _, _)| req.url.ends_with(s))
            .map(|(_, c, b)| Response { status: *c, body: (*b).to_string(), headers: Vec::new() })
            .ok_or_else(|| "unreachable".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::split_answer;

    #[test]
    fn splits_headers_from_body() {
        let (headers, body) = split_answer("HTTP/1.1 200 OK\r\nSet-Cookie: SID=abc; HttpOnly\r\nContent-Type: text/plain\r\n\r\nOk.");
        assert_eq!(body, "Ok.");
        assert_eq!(headers.len(), 2);
        assert_eq!(headers[0], ("Set-Cookie".to_string(), "SID=abc; HttpOnly".to_string()));
        assert_eq!(headers[1], ("Content-Type".to_string(), "text/plain".to_string()));

        // A bare LF separator is accepted too, and an empty body is not an error.
        let (headers, body) = split_answer("HTTP/1.0 204 No Content\nX-Test: 1\n\n");
        assert_eq!(body, "");
        assert_eq!(headers, vec![("X-Test".to_string(), "1".to_string())]);

        // No header block at all: everything is body.
        assert_eq!(split_answer("plain"), (Vec::new(), "plain"));
    }
}
