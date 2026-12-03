//! GET over WinHTTP: the OS's own HTTPS stack, certificate store and proxy settings, so the
//! installer ships no TLS library. Redirects are followed (GitHub's asset links redirect), except
//! from https to http.

use std::io::Read;

use anyhow::{Context, Result};
use windows::Win32::Networking::WinHttp::*;
use windows::core::{HSTRING, PCWSTR};

use crate::install::Say;
use crate::source::{Fetch, Response, Url, status_error};

pub struct WinHttp;

/// A WinHTTP handle, closed on drop.
struct Handle(*mut core::ffi::c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: a handle WinHTTP returned, closed once.
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

// SAFETY: WinHTTP handles may be used from any thread; each body is read by one thread at a time.
unsafe impl Send for Handle {}

/// The open request (and the session and connection it needs), read as a stream.
struct Body {
    request: Handle,
    _connect: Handle,
    _session: Handle,
}

impl Read for Body {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut n = 0u32;
        let want = buf.len().min(u32::MAX as usize) as u32;
        // SAFETY: `buf` is valid for `want` bytes; the request handle is open.
        unsafe { WinHttpReadData(self.request.0, buf.as_mut_ptr().cast(), want, &mut n) }.map_err(std::io::Error::other)?;
        Ok(n as usize)
    }
}

fn check(h: *mut core::ffi::c_void, what: &str) -> Result<Handle> {
    if h.is_null() {
        Err(anyhow::Error::new(windows::core::Error::from_thread()).context(format!("WinHTTP {what}")))
    } else {
        Ok(Handle(h))
    }
}

impl Fetch for WinHttp {
    fn get(&self, url: &str, offset: u64) -> Result<Response> {
        let u = Url::parse(url)?;
        let agent = HSTRING::from(format!("OpenHL-Setup/{}", env!("CARGO_PKG_VERSION")));
        // SAFETY: plain WinHTTP calls on handles owned by `Handle` guards; strings outlive the calls.
        unsafe {
            let session = check(WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0), "open")?;
            let _ = WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 60_000);
            let connect = check(WinHttpConnect(session.0, &HSTRING::from(u.host.trim_start_matches('[').trim_end_matches(']')), u.port, 0), "connect")?;
            let flags = if u.secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
            let request = check(WinHttpOpenRequest(connect.0, &HSTRING::from("GET"), &HSTRING::from(u.path.as_str()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags), "request")?;
            let range: Vec<u16> = format!("Range: bytes={offset}-").encode_utf16().collect();
            let headers = (offset > 0).then_some(range.as_slice());
            WinHttpSendRequest(request.0, headers, None, 0, 0, 0)
                .and_then(|_| WinHttpReceiveResponse(request.0, std::ptr::null_mut()))
                .map_err(anyhow::Error::new)
                .with_context(|| format!("GET {url}"))
                .context(Say::OFFLINE)?;
            let status = query_number(&request, WINHTTP_QUERY_STATUS_CODE).unwrap_or(0);
            let partial = match status {
                200 => false,
                206 if offset > 0 => true,
                s => return Err(status_error(url, s)),
            };
            Ok(Response { partial, body: Box::new(Body { request, _connect: connect, _session: session }) })
        }
    }
}

/// The error reporter's POST (`bugreport`): 5 s to resolve and connect, 10 s to send and to answer.
impl bugreport::Transport for WinHttp {
    fn post(&self, url: &str, json: &[u8]) -> std::result::Result<bugreport::Reply, String> {
        post(url, json).map_err(|e| format!("{e:#}"))
    }
}

fn post(url: &str, json: &[u8]) -> Result<bugreport::Reply> {
    let u = Url::parse(url)?;
    let agent = HSTRING::from(format!("OpenHL-Setup/{}", env!("CARGO_PKG_VERSION")));
    // SAFETY: plain WinHTTP calls on handles owned by `Handle` guards; strings and `json` outlive the calls.
    unsafe {
        let session = check(WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0), "open")?;
        let _ = WinHttpSetTimeouts(session.0, 5_000, 5_000, 10_000, 10_000);
        let connect = check(WinHttpConnect(session.0, &HSTRING::from(u.host.trim_start_matches('[').trim_end_matches(']')), u.port, 0), "connect")?;
        let flags = if u.secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let request = check(WinHttpOpenRequest(connect.0, &HSTRING::from("POST"), &HSTRING::from(u.path.as_str()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags), "request")?;
        let headers: Vec<u16> = "Content-Type: application/json\r\n".encode_utf16().collect();
        let len = json.len() as u32;
        WinHttpSendRequest(request.0, Some(headers.as_slice()), Some(json.as_ptr().cast()), len, len, 0)
            .and_then(|_| WinHttpReceiveResponse(request.0, std::ptr::null_mut()))
            .map_err(anyhow::Error::new)
            .with_context(|| format!("POST {url}"))?;
        let status = query_number(&request, WINHTTP_QUERY_STATUS_CODE).unwrap_or(0) as u16;
        let retry_after = query_text(&request, WINHTTP_QUERY_RETRY_AFTER).and_then(|v| v.trim().parse::<u64>().ok());
        let mut body = Vec::new();
        let _ = (Body { request, _connect: connect, _session: session }).take(64 * 1024).read_to_end(&mut body);
        Ok(bugreport::Reply { status, retry_after, body })
    }
}

/// A response header as text (up to 255 characters).
fn query_text(request: &Handle, what: u32) -> Option<String> {
    let mut buf = [0u16; 256];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: `buf` is `size` writable bytes; WinHTTP writes at most that and says how many.
    unsafe { WinHttpQueryHeaders(request.0, what, PCWSTR::null(), Some(buf.as_mut_ptr().cast()), &mut size, std::ptr::null_mut()) }.ok()?;
    Some(String::from_utf16_lossy(&buf[..(size as usize / 2).min(buf.len())]))
}

/// A numeric response header (status code, Content-Length up to 4 GiB).
fn query_number(request: &Handle, what: u32) -> Option<u32> {
    let mut v = 0u32;
    let mut size = 4u32;
    // SAFETY: `v` is 4 writable bytes, as `size` says.
    unsafe { WinHttpQueryHeaders(request.0, what | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some((&mut v as *mut u32).cast()), &mut size, std::ptr::null_mut()) }.ok()?;
    Some(v)
}
