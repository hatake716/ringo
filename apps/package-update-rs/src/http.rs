use std::future::Future;
use std::io::Write;
use std::path::Path;
use std::pin::Pin;
use std::time::Duration;

use reqwest::header::{ACCEPT, USER_AGENT};
use reqwest::redirect::Policy;

use crate::model::{https_url, UpdateError};

pub const METADATA_LIMIT: usize = 8 * 1024 * 1024;
pub const DEFAULT_BINARY_LIMIT: usize = 32 * 1024 * 1024;
pub const MIN_BINARY_BYTES: usize = 100_000;

pub trait UpstreamFetcher: Send + Sync {
    fn fetch_text<'a>(
        &'a self,
        url: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, UpdateError>> + Send + 'a>>;

    fn fetch_binary<'a>(
        &'a self,
        url: &'a str,
        limit: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, UpdateError>> + Send + 'a>>;
}

pub struct ReqwestFetcher {
    client: reqwest::Client,
}

impl ReqwestFetcher {
    pub fn new() -> Result<Self, UpdateError> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let redirect_policy = Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 {
                attempt.error(UpdateError::new("Too many HTTPS redirects"))
            } else if let Err(err) = https_url(attempt.url().as_str()) {
                attempt.error(err)
            } else {
                attempt.follow()
            }
        });
        let client = reqwest::Client::builder()
            .redirect(redirect_policy)
            .build()
            .map_err(|err| UpdateError::new(format!("Cannot initialize HTTPS client: {err}")))?;
        Ok(Self { client })
    }

    async fn read_limited(
        mut response: reqwest::Response,
        limit: usize,
        limit_msg: &str,
    ) -> Result<Vec<u8>, UpdateError> {
        https_url(response.url().as_str())?;
        if let Some(content_len) = response.content_length() {
            if content_len > limit as u64 {
                return Err(UpdateError::new(limit_msg));
            }
        }
        let mut data = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|err| UpdateError::new(err.to_string()))?
        {
            if data.len().saturating_add(chunk.len()) > limit {
                return Err(UpdateError::new(limit_msg));
            }
            data.extend_from_slice(&chunk);
        }
        Ok(data)
    }

    pub async fn download_to_file(
        &self,
        url: &str,
        dest: &Path,
        limit: usize,
    ) -> Result<u64, UpdateError> {
        let valid = https_url(url)?;
        let mut response = self
            .client
            .get(valid)
            .header(USER_AGENT, "nixos-custom-package-update/1")
            .timeout(Duration::from_secs(300))
            .send()
            .await
            .map_err(|err| UpdateError::new(err.to_string()))?
            .error_for_status()
            .map_err(|err| UpdateError::new(err.to_string()))?;
        https_url(response.url().as_str())?;
        if let Some(content_len) = response.content_length() {
            if content_len > limit as u64 {
                return Err(UpdateError::new(format!(
                    "Upstream archive exceeds {} MiB limit",
                    limit / (1024 * 1024)
                )));
            }
        }
        let mut file = std::fs::File::create(dest)?;
        let mut written: u64 = 0;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|err| UpdateError::new(err.to_string()))?
        {
            written = written.saturating_add(chunk.len() as u64);
            if written > limit as u64 {
                return Err(UpdateError::new(format!(
                    "Upstream archive exceeds {} MiB limit",
                    limit / (1024 * 1024)
                )));
            }
            file.write_all(&chunk)?;
        }
        file.flush()?;
        Ok(written)
    }

    pub async fn stream_to_writer<W: tokio::io::AsyncWrite + Unpin>(
        &self,
        url: &str,
        writer: &mut W,
        limit: usize,
    ) -> Result<u64, UpdateError> {
        use tokio::io::AsyncWriteExt;

        let valid = https_url(url)?;
        let mut response = self
            .client
            .get(valid)
            .header(USER_AGENT, "nixos-custom-package-update/1")
            .timeout(Duration::from_secs(300))
            .send()
            .await
            .map_err(|err| UpdateError::new(err.to_string()))?
            .error_for_status()
            .map_err(|err| UpdateError::new(err.to_string()))?;
        https_url(response.url().as_str())?;
        if let Some(content_len) = response.content_length() {
            if content_len > limit as u64 {
                return Err(UpdateError::new(format!(
                    "Upstream archive exceeds {} MiB limit",
                    limit / (1024 * 1024)
                )));
            }
        }
        let mut written: u64 = 0;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|err| UpdateError::new(err.to_string()))?
        {
            written = written.saturating_add(chunk.len() as u64);
            if written > limit as u64 {
                return Err(UpdateError::new(format!(
                    "Upstream archive exceeds {} MiB limit",
                    limit / (1024 * 1024)
                )));
            }
            writer
                .write_all(&chunk)
                .await
                .map_err(|err| UpdateError::new(err.to_string()))?;
        }
        writer
            .flush()
            .await
            .map_err(|err| UpdateError::new(err.to_string()))?;
        Ok(written)
    }
}

impl UpstreamFetcher for ReqwestFetcher {
    fn fetch_text<'a>(
        &'a self,
        url: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, UpdateError>> + Send + 'a>> {
        Box::pin(async move {
            let valid = https_url(url)?;
            let response = self
                .client
                .get(valid)
                .header(USER_AGENT, "nixos-custom-package-update/1")
                .header(ACCEPT, "application/json, text/plain")
                .timeout(Duration::from_secs(30))
                .send()
                .await
                .map_err(|err| UpdateError::new(err.to_string()))?
                .error_for_status()
                .map_err(|err| UpdateError::new(err.to_string()))?;
            let data =
                Self::read_limited(response, METADATA_LIMIT, "Upstream metadata exceeds 8 MiB")
                    .await?;
            String::from_utf8(data).map_err(|err| UpdateError::new(err.to_string()))
        })
    }

    fn fetch_binary<'a>(
        &'a self,
        url: &'a str,
        limit: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, UpdateError>> + Send + 'a>> {
        Box::pin(async move {
            let valid = https_url(url)?;
            let response = self
                .client
                .get(valid)
                .header(USER_AGENT, "nixos-custom-package-update/1")
                .timeout(Duration::from_secs(120))
                .send()
                .await
                .map_err(|err| UpdateError::new(err.to_string()))?
                .error_for_status()
                .map_err(|err| UpdateError::new(err.to_string()))?;
            let data =
                Self::read_limited(response, limit, "Upstream binary exceeds 32 MiB").await?;
            if data.len() < MIN_BINARY_BYTES {
                return Err(UpdateError::new(format!(
                    "Upstream binary is implausibly small: {} bytes",
                    data.len()
                )));
            }
            Ok(data)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn reqwest_fetcher_rejects_plain_http_before_connect() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accept_task = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 256];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                    .await;
            }
        });

        let fetcher = ReqwestFetcher::new().unwrap();
        let url = format!("http://{addr}/releases");
        let err = fetcher.fetch_text(&url).await.unwrap_err();
        assert!(err.message.contains("HTTPS"));
        accept_task.abort();
    }
}
