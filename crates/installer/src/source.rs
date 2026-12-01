//! Where releases come from: one base URL (docs/design/release-layout.md) and a way to GET from it.

use std::io::Read;

use anyhow::{Result, bail};

use crate::install::{Say, said};

/// The release host: `<base>/latest/download/<asset>` and `<base>/download/<tag>/<asset>`.
#[derive(Clone, Debug)]
pub struct Source {
    base: String,
}

impl Source {
    /// `https://...`, or `http://` to this PC only (a test server); never plain HTTP elsewhere,
    /// because the manifest's hashes are only as trustworthy as the connection that brought them.
    pub fn new(base: &str) -> Result<Source> {
        let base = base.trim().trim_end_matches('/');
        if base.is_empty() {
            return said(Say::NO_SOURCE, "no release URL (--source or OPENHL_RELEASE_URL)");
        }
        let u = Url::parse(&format!("{base}/"))?;
        if !u.secure && !u.loopback() {
            bail!("{base}: plain http is only allowed to this PC (127.0.0.1, localhost)");
        }
        Ok(Source { base: base.to_owned() })
    }

    pub fn latest(&self, asset: &str) -> String {
        format!("{}/latest/download/{asset}", self.base)
    }

    pub fn tagged(&self, tag: &str, asset: &str) -> String {
        format!("{}/download/{tag}/{asset}", self.base)
    }
}

/// A response body. `partial`: the server honoured the range (206).
pub struct Response {
    pub partial: bool,
    pub body: Box<dyn Read>,
}

/// GET `url`, from byte `offset` when it is above zero (a resumed download).
pub trait Fetch: Sync {
    fn get(&self, url: &str, offset: u64) -> Result<Response>;
}

/// The parts of an http(s) URL WinHTTP needs.
#[derive(Debug, PartialEq, Eq)]
pub struct Url {
    pub secure: bool,
    pub host: String,
    pub port: u16,
    /// Path and query, starting with `/`.
    pub path: String,
}

impl Url {
    pub fn parse(url: &str) -> Result<Url> {
        let (secure, rest) = if let Some(r) = url.strip_prefix("https://") {
            (true, r)
        } else if let Some(r) = url.strip_prefix("http://") {
            (false, r)
        } else {
            bail!("{url}: not an http(s) URL");
        };
        let (authority, path) = rest.find('/').map_or((rest, "/"), |i| (&rest[..i], &rest[i..]));
        if authority.is_empty() || authority.contains('@') {
            bail!("{url}: bad host");
        }
        let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
            let (h, after) = v6.split_once(']').ok_or_else(|| anyhow::anyhow!("{url}: bad host"))?;
            (format!("[{h}]"), after.strip_prefix(':'))
        } else {
            match authority.rsplit_once(':') {
                Some((h, p)) => (h.to_owned(), Some(p)),
                None => (authority.to_owned(), None),
            }
        };
        let port = match port {
            Some(p) => p.parse::<u16>().map_err(|_| anyhow::anyhow!("{url}: bad port"))?,
            None if secure => 443,
            None => 80,
        };
        if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c.is_control()) || path.chars().any(|c| c.is_whitespace() || c.is_control()) {
            bail!("{url}: bad URL");
        }
        Ok(Url { secure, host, port, path: path.to_owned() })
    }

    pub fn loopback(&self) -> bool {
        matches!(self.host.to_ascii_lowercase().as_str(), "127.0.0.1" | "localhost" | "[::1]")
    }
}

/// Reads a whole small response (the manifest, its signature), at most `max` bytes.
pub fn get_small(fetch: &dyn Fetch, url: &str, max: u64) -> Result<Vec<u8>> {
    let r = fetch.get(url, 0)?;
    let mut out = Vec::new();
    r.body.take(max + 1).read_to_end(&mut out).map_err(|e| anyhow::Error::new(e).context(Say::OFFLINE))?;
    if out.len() as u64 > max {
        bail!("{url} is larger than {max} bytes");
    }
    Ok(out)
}

/// An HTTP status the installer can't use.
pub fn status_error(url: &str, status: u32) -> anyhow::Error {
    let say = if status == 404 { Say::NOT_FOUND } else { Say::OFFLINE };
    anyhow::anyhow!("{url}: HTTP {status}").context(say)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let u = Url::parse("https://github.com/org/repo/releases/latest/download/x.json").unwrap();
        assert_eq!(u, Url { secure: true, host: "github.com".into(), port: 443, path: "/org/repo/releases/latest/download/x.json".into() });
        let u = Url::parse("http://127.0.0.1:8123/releases/download/v1.0.0/a.zip?x=1").unwrap();
        assert_eq!((u.secure, u.host.as_str(), u.port, u.path.as_str(), u.loopback()), (false, "127.0.0.1", 8123, "/releases/download/v1.0.0/a.zip?x=1", true));
        assert_eq!(Url::parse("http://[::1]:9/x").unwrap().host, "[::1]");
        assert_eq!(Url::parse("https://example.org").unwrap().path, "/");
        for bad in ["ftp://x/y", "https://", "https://user@host/x", "https://host:99999/", "https://ho st/", "file:///C:/x"] {
            assert!(Url::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn sources() {
        let s = Source::new("https://github.com/org/repo/releases/").unwrap();
        assert_eq!(s.latest("OpenHL-windows-x64.json"), "https://github.com/org/repo/releases/latest/download/OpenHL-windows-x64.json");
        assert_eq!(s.tagged("v1.0.0", "a.zip"), "https://github.com/org/repo/releases/download/v1.0.0/a.zip");
        assert!(Source::new("http://127.0.0.1:8000/releases").is_ok());
        assert!(Source::new("http://localhost:8000/releases").is_ok());
        assert!(Source::new("http://example.org/releases").is_err(), "plain http off this PC");
        assert!(Source::new("").is_err());
    }
}
