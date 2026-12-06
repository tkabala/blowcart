//! Typed client for the RomM 5.4.1 API. Knows nothing about ES-DE.

mod types;

use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use reqwest::StatusCode;
use reqwest::blocking::{Client, RequestBuilder, Response};
use serde::de::DeserializeOwned;

use crate::APP;
use crate::config::BaseUrl;
use types::{Page, TokenExchange};
pub use types::{Platform, Rom, RomMetadatum};

const DEFAULT_PAGE_SIZE: u64 = 500;

pub struct Romm {
    base: BaseUrl,
    http: Client,
    token: Option<String>,
    page_size: u64,
}

impl Romm {
    pub fn new(base: BaseUrl, token: Option<String>) -> Result<Romm> {
        let http = Client::builder()
            .user_agent(concat!("blowcart/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build()?;
        Ok(Romm {
            base,
            http,
            token,
            page_size: DEFAULT_PAGE_SIZE,
        })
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
            s => Err(anyhow!("{what}: RomM said {s}")),
        }
    }

    fn json<T: DeserializeOwned>(&self, req: RequestBuilder, what: &str) -> Result<T> {
        let resp = self.send(req, what)?;
        resp.json()
            .with_context(|| format!("{what}: unexpected response from RomM"))
    }
}
