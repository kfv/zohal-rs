// Copyright (c) 2026 Faraz Vahedi <kfv@FreeBSD.org>
//
// SPDX-License-Identifier: BSD-2-Clause

use std::fmt;
use std::net::IpAddr;
use std::time::Duration;

use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use reqwest::{RequestBuilder, Url};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::Error;
use crate::wire::{
    DEFAULT_BASE_URL, Get, MAX_RESPONSE_BYTES, Multipart, Operation,
};

/// Whole-request timeout used when the client builds its own HTTP client.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// Connect timeout used when the client builds its own HTTP client.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

const USER_AGENT: &str = concat!("zohal/", env!("CARGO_PKG_VERSION"));

/// A Zohal API client.
///
/// Cheap to clone; clones share the connection pool.
#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base: Url,
    auth: HeaderValue,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("base_url", &self.base.as_str())
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Creates a client for the production endpoint with default settings.
    pub fn new(token: impl Into<String>) -> Result<Self, Error> {
        Self::builder(token).build()
    }

    /// Starts configuring a client.
    pub fn builder(token: impl Into<String>) -> ClientBuilder {
        ClientBuilder {
            token: token.into(),
            base_url: DEFAULT_BASE_URL.to_owned(),
            timeout: DEFAULT_TIMEOUT,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            http: None,
        }
    }

    /// The base URL requests are sent to.
    pub fn base_url(&self) -> &str {
        self.base.as_str()
    }

    /// Sends one JSON operation; see [`crate::wire`].
    pub(crate) async fn call<Req, Resp>(
        &self,
        op: &Operation<Req, Resp>,
        req: &Req,
    ) -> Result<Resp, Error>
    where
        Req: Serialize,
        Resp: DeserializeOwned,
    {
        let url = self.url(split(op.path()))?;
        let body = op.body(req)?;
        let (status, bytes) = self
            .send(
                self.http
                    .post(url)
                    .header(CONTENT_TYPE, "application/json")
                    .body(body),
            )
            .await?;
        op.decode(status, &bytes)
    }

    /// Sends one multipart operation; see [`crate::wire`].
    pub(crate) async fn call_multipart<Resp: DeserializeOwned>(
        &self,
        op: &Multipart<Resp>,
        form: reqwest::multipart::Form,
    ) -> Result<Resp, Error> {
        let url = self.url(split(op.path()))?;
        let (status, body) =
            self.send(self.http.post(url).multipart(form)).await?;
        op.decode(status, &body)
    }

    /// Sends the `GET` operation; see [`crate::wire`].
    pub(crate) async fn call_get<Resp: DeserializeOwned>(
        &self,
        op: &Get<Resp>,
    ) -> Result<Resp, Error> {
        // The path is already encoded, as the url crate would.
        let mut url = self.base.clone();
        let base = url.path().trim_end_matches('/').to_owned();
        url.set_path(&format!("{base}{}", op.path()));
        let (status, body) = self.send(self.http.get(url)).await?;
        op.decode(status, &body)
    }

    /// Appends path segments to the base URL, percent-encoding each one.
    /// An empty final segment yields a trailing slash, which some Zohal
    /// endpoints require.
    fn url<'a>(
        &self,
        segments: impl IntoIterator<Item = &'a str>,
    ) -> Result<Url, Error> {
        let mut url = self.base.clone();
        // Cannot fail: build() rejects cannot-be-a-base URLs.
        url.path_segments_mut()
            .map_err(|()| {
                Error::InvalidArgument("base URL cannot have a path")
            })?
            .pop_if_empty()
            .extend(segments);
        Ok(url)
    }

    /// Sends `req` with the client's headers; the status and at most
    /// [`MAX_RESPONSE_BYTES`] of body.
    async fn send(&self, req: RequestBuilder) -> Result<(u16, Vec<u8>), Error> {
        let mut resp = req
            .header(AUTHORIZATION, self.auth.clone())
            .header(ACCEPT, "application/json")
            .send()
            .await
            .map_err(Error::Transport)?;
        let status = resp.status().as_u16();
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(Error::Transport)? {
            if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err(Error::ResponseTooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok((status, body))
    }
}

/// Configures a [`Client`].
pub struct ClientBuilder {
    token: String,
    base_url: String,
    timeout: Duration,
    connect_timeout: Duration,
    http: Option<reqwest::Client>,
}

impl fmt::Debug for ClientBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientBuilder")
            .field("base_url", &self.base_url)
            .field("timeout", &self.timeout)
            .field("connect_timeout", &self.connect_timeout)
            .field("http", &self.http)
            .finish_non_exhaustive()
    }
}

impl ClientBuilder {
    /// Sends requests somewhere other than [`DEFAULT_BASE_URL`].  Must be
    /// `https`, except for loopback hosts.
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = url.into();
        self
    }

    /// Whole-request timeout.  Ignored if [`http_client`](Self::http_client)
    /// is set.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Connect timeout.  Ignored if [`http_client`](Self::http_client) is
    /// set.
    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    /// Uses a preconfigured HTTP client, e.g. to set a proxy or share a
    /// connection pool.  Its timeouts apply instead of this builder's.
    pub fn http_client(mut self, client: reqwest::Client) -> Self {
        self.http = Some(client);
        self
    }

    /// Validates the settings and creates the client.
    pub fn build(self) -> Result<Client, Error> {
        let base = Url::parse(&self.base_url)
            .map_err(|_| Error::InvalidArgument("base URL does not parse"))?;
        if base.cannot_be_a_base()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(Error::InvalidArgument(
                "base URL must be a plain scheme://host[/path]",
            ));
        }
        // The token travels in a header on every request.
        match base.scheme() {
            "https" => {}
            "http" if is_loopback(&base) => {}
            _ => return Err(Error::InvalidArgument("base URL must use https")),
        }
        if self.token.is_empty() {
            return Err(Error::InvalidArgument("token is empty"));
        }
        let mut auth = HeaderValue::try_from(format!("Bearer {}", self.token))
            .map_err(|_| {
                Error::InvalidArgument("token is not a valid header value")
            })?;
        auth.set_sensitive(true);
        let http = match self.http {
            Some(http) => http,
            None => reqwest::Client::builder()
                .user_agent(USER_AGENT)
                .timeout(self.timeout)
                .connect_timeout(self.connect_timeout)
                .build()
                .map_err(Error::Transport)?,
        };
        Ok(Client { http, base, auth })
    }
}

fn is_loopback(url: &Url) -> bool {
    match url.host_str() {
        Some("localhost") => true,
        Some(h) => h
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback()),
        None => false,
    }
}

fn split(path: &'static str) -> impl Iterator<Item = &'static str> {
    path.strip_prefix('/').unwrap_or(path).split('/')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_checks() {
        let bad = |url: &str| {
            matches!(
                Client::builder("t").base_url(url).build(),
                Err(Error::InvalidArgument(_))
            )
        };
        assert!(bad("http://service.zohal.io"));
        assert!(bad("ftp://service.zohal.io"));
        assert!(bad("https://service.zohal.io/?x=1"));
        assert!(bad("mailto:x@y"));
        assert!(bad("not a url"));
        for ok in [
            "http://127.0.0.1:8080",
            "http://[::1]:1",
            "http://localhost",
        ] {
            assert!(Client::builder("t").base_url(ok).build().is_ok(), "{ok}");
        }
        assert!(matches!(Client::new(""), Err(Error::InvalidArgument(_))));
        assert!(matches!(
            Client::new("a\nb"),
            Err(Error::InvalidArgument(_))
        ));
    }

    #[test]
    fn paths() {
        let c = Client::builder("t")
            .base_url("https://example.test/proxy/")
            .build()
            .unwrap();
        let u = c.url(split("/api/v0/services/biometric/media/")).unwrap();
        assert_eq!(
            u.as_str(),
            "https://example.test/proxy/api/v0/services/biometric/media/"
        );
        let u = c.url(["s", "a/b?c", ""]).unwrap();
        assert_eq!(u.as_str(), "https://example.test/proxy/s/a%2Fb%3Fc/");
    }

    /// The wire layer encodes the path as the url crate does, so both
    /// ways of sending ask for the same thing.
    #[test]
    fn wire_paths_match_url_encoding() {
        let c = Client::builder("t")
            .base_url("https://example.test/proxy/")
            .build()
            .unwrap();
        for id in [
            "sess-1",
            "a/b?c#d",
            "50% off",
            "<>\"`{}|^[]",
            "!$&'()*+,;=:@~_.-",
            "\u{0}\u{1f}\u{7f}",
            "سلام",
            "a\\b",
        ] {
            let by_url = c
                .url([
                    "api",
                    "v0",
                    "services",
                    "biometric",
                    "session",
                    id,
                    "result",
                    "",
                ])
                .unwrap();
            let op = crate::wire::liveness_result(id).unwrap();
            assert_eq!(by_url.path(), format!("/proxy{}", op.path()), "{id:?}");
        }
    }

    #[test]
    fn token_is_not_printed() {
        let secret = "s3cr3t-t0ken";
        let b = Client::builder(secret);
        assert!(!format!("{b:?}").contains(secret));
        let c = b.build().unwrap();
        assert!(!format!("{c:?}").contains(secret));
    }
}
