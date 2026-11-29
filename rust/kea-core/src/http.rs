//! The HTTP client every source shares.

use std::time::Duration;

use crate::Error;

/// The desktop browser User-Agent the C# build sent.
pub const USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36";

/// A thin wrapper over one pooled `reqwest` client.
#[derive(Clone)]
pub struct Http {
    client: reqwest::Client,
}

impl Default for Http {
    fn default() -> Self {
        Self::new()
    }
}

/// The reason phrase .NET puts in its "status code does not indicate success" message.
fn reason(status: reqwest::StatusCode) -> String {
    status.canonical_reason().unwrap_or("").to_string()
}

fn status_error(status: reqwest::StatusCode) -> Error {
    Error::Status {
        status: status.as_u16(),
        message: format!(
            "Response status code does not indicate success: {} ({}).",
            status.as_u16(),
            reason(status)
        ),
    }
}

fn send_error(e: reqwest::Error) -> Error {
    if e.is_timeout() {
        return Error::msg("The request was canceled due to the configured HttpClient.Timeout of 100 seconds elapsing.");
    }
    let mut msg = e.to_string();
    let mut source = std::error::Error::source(&e);
    while let Some(s) = source {
        msg = format!("{msg}: {s}");
        source = s.source();
    }
    Error::Msg(msg)
}

impl Http {
    pub fn new() -> Self {
        Self::build(false)
    }

    /// A client that only speaks HTTP/1.1. Some sites' bot checks refuse HTTP/2 clients that
    /// do not look exactly like a browser, but let HTTP/1.1 through.
    pub fn http1_only() -> Self {
        Self::build(true)
    }

    fn build(http1: bool) -> Self {
        let mut builder = reqwest::Client::builder();
        if http1 {
            builder = builder.http1_only();
        }
        let client = builder
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(100))
            .pool_idle_timeout(Duration::from_secs(90))
            .redirect(reqwest::redirect::Policy::limited(50))
            .build()
            .expect("the HTTP client settings are valid");
        Http { client }
    }

    fn request(&self, url: &str, headers: &[(&str, String)]) -> reqwest::RequestBuilder {
        let mut req = self.client.get(url);
        for (k, v) in headers {
            req = req.header(*k, v);
        }
        req
    }

    /// Fetches a page as text.
    pub async fn get_text(&self, url: &str, headers: &[(&str, String)]) -> Result<String, Error> {
        let resp = self.request(url, headers).send().await.map_err(send_error)?;
        if !resp.status().is_success() {
            return Err(status_error(resp.status()));
        }
        resp.text().await.map_err(send_error)
    }

    /// Fetches bytes, with the response's media type when it gave one.
    pub async fn get_bytes(
        &self,
        url: &str,
        headers: &[(&str, String)],
    ) -> Result<(Vec<u8>, Option<String>), Error> {
        let resp = self.request(url, headers).send().await.map_err(send_error)?;
        if !resp.status().is_success() {
            return Err(status_error(resp.status()));
        }
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.split(';').next().unwrap_or("").trim().to_string())
            .filter(|v| !v.is_empty());
        let bytes = resp.bytes().await.map_err(send_error)?;
        Ok((bytes.to_vec(), content_type))
    }
}
