//! Typed client for the RomM 5.4.1 API (play sessions and devices: 5.5.2). Knows nothing about ES-DE.

mod types;

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use reqwest::StatusCode;
use reqwest::blocking::{Client, RequestBuilder, Response};
use serde::de::DeserializeOwned;

use crate::APP;
use crate::config::BaseUrl;
use crate::error::transient;
pub use types::{ArchiveMember, Ingest, Platform, Rom, RomFile, RomMetadatum, SessionEntry};
use types::{DeviceCreated, Page, RomDetail, SessionResults, TokenExchange};

const DEFAULT_PAGE_SIZE: u64 = 500;
const DOWNLOAD_STALL_TIMEOUT: Duration = Duration::from_secs(60);
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// RomM answered 404. For a play-session send that means the stored device
/// id is unknown to the server.
#[derive(Debug)]
pub struct NotFound(String);

impl std::fmt::Display for NotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotFound {}

/// What a progress callback wants the download to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    Continue,
    Cancel,
}

/// How a download ended (errors are `Err`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Download {
    Complete,
    /// Stopped by the callback; the partial file is kept for a later resume.
    Cancelled,
}

pub struct Romm {
    base: BaseUrl,
    http: Client,
    /// Per-read timeout (see `DOWNLOAD_STALL_TIMEOUT`), not a total one.
    dl_http: Client,
    token: Option<String>,
    page_size: u64,
}

/// Percent-encodes one URL path segment (everything but unreserved and `()!'*`).
fn encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'.'
            | b'_'
            | b'~'
            | b'('
            | b')'
            | b'!'
            | b'\''
            | b'*' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

impl Romm {
    pub fn new(base: BaseUrl, token: Option<String>) -> Result<Romm> {
        let http = Client::builder()
            .user_agent(concat!("blowcart/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build()?;
        // On a streamed blocking Response, `timeout` applies to each read
        // (fresh deadline per call), not the whole transfer; it also covers
        // the wait for headers. So a big ROM may take as long as it likes,
        // but a stalled connection errors after 60 s.
        let dl_http = Client::builder()
            .user_agent(concat!("blowcart/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .timeout(DOWNLOAD_STALL_TIMEOUT)
            .build()?;
        Ok(Romm {
            base,
            http,
            dl_http,
            token,
            page_size: DEFAULT_PAGE_SIZE,
        })
    }

    /// Replaces the download stall timeout (per read, including headers).
    pub fn with_download_timeout(mut self, t: Duration) -> Result<Romm> {
        self.dl_http = Client::builder()
            .user_agent(concat!("blowcart/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .timeout(t)
            .build()?;
        Ok(self)
    }

    /// Replaces the total timeout of API calls (and caps their connect timeout).
    pub fn with_api_timeout(mut self, t: Duration) -> Result<Romm> {
        self.http = Client::builder()
            .user_agent(concat!("blowcart/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(t.min(Duration::from_secs(10)))
            .timeout(t)
            .build()?;
        Ok(self)
    }

    pub fn with_page_size(mut self, n: u64) -> Romm {
        self.page_size = n.max(1);
        self
    }

    /// Swaps a pairing code from the RomM web UI for a client token.
    pub fn exchange_pair_code(&self, code: &str) -> Result<String> {
        let req = self
            .http
            .post(self.base.join("/api/client-tokens/exchange"))
            .json(&serde_json::json!({ "code": code.trim() }));
        let t: TokenExchange = self.json(req, "pairing code exchange")?;
        Ok(t.raw_token)
    }

    /// Reports play sessions. One result per input, in input order: RomM
    /// answers out of order and names each result by `index`.
    pub fn play_sessions(
        &self,
        device_id: Option<&str>,
        sessions: &[SessionEntry],
    ) -> Result<Vec<Ingest>> {
        let mut body = serde_json::json!({ "sessions": sessions });
        if let Some(d) = device_id {
            body["device_id"] = d.into();
        }
        let req = self
            .auth(self.http.post(self.base.join("/api/play-sessions")))
            .json(&body);
        let r: SessionResults = self.json(req, "send play sessions")?;
        let mut out: Vec<Ingest> = sessions
            .iter()
            .map(|_| Ingest::Error("RomM sent no result for this session".into()))
            .collect();
        for res in r.results {
            let Some(slot) = out.get_mut(res.index) else {
                continue;
            };
            *slot = match res.status.as_str() {
                "created" => Ingest::Created,
                "duplicate" => Ingest::Duplicate,
                other => Ingest::Error(res.detail.unwrap_or_else(|| other.to_string())),
            };
        }
        Ok(out)
    }

    /// Registers this machine with RomM and returns its device id.
    pub fn register_device(&self, name: &str) -> Result<String> {
        let req = self
            .auth(self.http.post(self.base.join("/api/devices")))
            .json(&serde_json::json!({
                "name": name,
                "client": "blowcart",
                "client_version": env!("CARGO_PKG_VERSION"),
            }));
        let d: DeviceCreated = self.json(req, "register device")?;
        Ok(d.device_id)
    }

    pub fn platforms(&self) -> Result<Vec<Platform>> {
        self.json(self.get("/api/platforms"), "list platforms")
    }

    /// Every ROM of one platform, all pages.
    pub fn roms(&self, platform_id: u64) -> Result<Vec<Rom>> {
        let mut out: Vec<Rom> = Vec::new();
        loop {
            let offset = out.len() as u64;
            let req = self.get("/api/roms").query(&[
                ("platform_ids", platform_id.to_string()),
                ("limit", self.page_size.to_string()),
                ("offset", offset.to_string()),
                ("order_by", "id".into()),
                ("order_dir", "asc".into()),
                ("with_char_index", "false".into()),
                ("with_filter_values", "false".into()),
                ("with_rom_id_index", "false".into()),
            ]);
            let page: Page<Rom> = self.json(req, "list roms")?;
            let got = page.items.len() as u64;
            out.extend(page.items);
            let done = match page.total {
                Some(total) => out.len() as u64 >= total,
                None => got < self.page_size,
            };
            if done || got == 0 {
                return Ok(out);
            }
        }
    }

    /// Downloads a cover. `path` is a ROM's `path_cover_large`.
    pub fn cover_bytes(&self, path: &str) -> Result<Vec<u8>> {
        let url = if path.starts_with('/') {
            self.base.join(path)
        } else {
            self.base.join(&format!("/assets/romm/resources/{path}"))
        };
        let resp = self.send(self.auth(self.http.get(url)), "download cover")?;
        Ok(resp.bytes()?.to_vec())
    }

    /// The files of one game (`GET /api/roms/{id}`).
    pub fn rom_files(&self, rom_id: u64) -> Result<Vec<RomFile>> {
        let d: RomDetail = self.json(self.get(&format!("/api/roms/{rom_id}")), "game details")?;
        Ok(d.files)
    }

    /// Downloads one file of a multi-file game by the file's own id; same
    /// resume behaviour as `download`.
    pub fn download_file(
        &self,
        file_id: u64,
        file_name: &str,
        dest: &Path,
        on_progress: &mut dyn FnMut(u64, Option<u64>) -> Flow,
    ) -> Result<Download> {
        let url = self.base.join(&format!(
            "/api/roms/{file_id}/files/content/{}",
            encode_segment(file_name)
        ));
        self.download_url(url, dest, on_progress)
    }

    /// Downloads a ROM file into `dest`, appending when `dest` already exists
    /// (resume via `Range`). The callback gets `(bytes in dest, total if known)`.
    pub fn download(
        &self,
        rom_id: u64,
        file_name: &str,
        dest: &Path,
        on_progress: &mut dyn FnMut(u64, Option<u64>) -> Flow,
    ) -> Result<Download> {
        let url = format!(
            "{}?purpose=play",
            self.base.join(&format!(
                "/api/roms/{rom_id}/content/{}",
                encode_segment(file_name)
            ))
        );
        self.download_url(url, dest, on_progress)
    }

    fn download_url(
        &self,
        url: String,
        dest: &Path,
        on_progress: &mut dyn FnMut(u64, Option<u64>) -> Flow,
    ) -> Result<Download> {
        let have = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
        let mut req = self.auth(self.dl_http.get(url));
        if have > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={have}-"));
        }
        let mut resp = req
            .send()
            .with_context(|| format!("download: can't reach RomM at {}", self.base))?;
        let status = resp.status();
        if status == StatusCode::RANGE_NOT_SATISFIABLE && have > 0 {
            return Ok(Download::Complete);
        }
        if status == StatusCode::NOT_FOUND {
            return Err(anyhow!(
                "download: RomM no longer has this file (404); run sync to refresh the library"
            ));
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(anyhow!(
                "download: RomM said {status}: token rejected, run login again ('{APP} login')"
            ));
        }
        if !status.is_success() {
            let e = anyhow!("download: RomM said {status}");
            return Err(if retryable_status(status) {
                transient(e)
            } else {
                e
            });
        }

        let resumed = status == StatusCode::PARTIAL_CONTENT;
        let mut file = if resumed {
            OpenOptions::new().append(true).open(dest)
        } else {
            // Server ignored the Range: start over.
            OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(dest)
        }
        .with_context(|| format!("can't open {}", dest.display()))?;
        let mut done = if resumed { have } else { 0 };
        let total = if resumed {
            resp.headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.rsplit('/').next())
                .and_then(|t| t.parse::<u64>().ok())
                .or(resp.content_length().map(|l| l + have))
        } else {
            resp.content_length()
        };

        let mut buf = vec![0u8; 64 * 1024];
        let mut last_report: Option<Instant> = None;
        loop {
            let n = resp
                .read(&mut buf)
                .map_err(|e| transient(anyhow::Error::new(e).context("download interrupted")))?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])
                .with_context(|| format!("can't write {}", dest.display()))?;
            done += n as u64;
            if last_report.is_none_or(|t| t.elapsed() >= PROGRESS_EVERY) {
                last_report = Some(Instant::now());
                if on_progress(done, total) == Flow::Cancel {
                    file.flush()?;
                    return Ok(Download::Cancelled);
                }
            }
        }
        file.flush()?;
        if let Some(t) = total
            && done < t
        {
            return Err(transient(anyhow!(
                "download ended early ({done} of {t} bytes)"
            )));
        }
        // The file is whole: a Cancel now has nothing left to stop.
        on_progress(done, total.or(Some(done)));
        Ok(Download::Complete)
    }

    fn get(&self, path: &str) -> RequestBuilder {
        self.auth(self.http.get(self.base.join(path)))
    }

    fn auth(&self, req: RequestBuilder) -> RequestBuilder {
        match &self.token {
            Some(t) => req.bearer_auth(t),
            None => req,
        }
    }

    fn send(&self, req: RequestBuilder, what: &str) -> Result<Response> {
        let resp = req
            .send()
            .with_context(|| format!("{what}: can't reach RomM at {}", self.base))?;
        match resp.status() {
            s if s.is_success() => Ok(resp),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(anyhow!(
                "{what}: RomM said {}: token rejected, run login again ('{APP} login')",
                resp.status()
            )),
            StatusCode::NOT_FOUND => Err(anyhow::Error::new(NotFound(format!(
                "{what}: RomM said 404 Not Found"
            )))),
            s => {
                let e = anyhow!("{what}: RomM said {s}");
                Err(if retryable_status(s) { transient(e) } else { e })
            }
        }
    }

    fn json<T: DeserializeOwned>(&self, req: RequestBuilder, what: &str) -> Result<T> {
        let resp = self.send(req, what)?;
        resp.json()
            .with_context(|| format!("{what}: unexpected response from RomM"))
    }
}

/// Server-side or throttling statuses a retry can outlast.
fn retryable_status(s: StatusCode) -> bool {
    s.is_server_error() || s == StatusCode::REQUEST_TIMEOUT || s == StatusCode::TOO_MANY_REQUESTS
}
