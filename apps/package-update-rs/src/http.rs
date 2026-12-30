use std::future::Future;
use std::io::{Read, Write};
use std::path::Path;
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::time::Duration;

use reqwest::header::{ACCEPT, AUTHORIZATION, USER_AGENT};
use reqwest::redirect::Policy;
use url::Url;

use crate::model::{https_url, UpdateError};

pub const METADATA_LIMIT: usize = 8 * 1024 * 1024;
pub const DEFAULT_BINARY_LIMIT: usize = 32 * 1024 * 1024;
pub const MIN_BINARY_BYTES: usize = 100_000;

pub fn github_api_token_for_url(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    if parsed.scheme() != "https" || parsed.host_str() != Some("api.github.com") {
        return None;
    }
    for key in ["GITHUB_TOKEN", "GH_TOKEN"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

pub fn decode_maybe_gzip(data: &[u8]) -> Result<String, UpdateError> {
    if !data.starts_with(&[0x1f, 0x8b]) {
        return String::from_utf8(data.to_vec()).map_err(|err| UpdateError::new(err.to_string()));
    }
    let mut child = Command::new("gzip")
        .args(["-dc"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| UpdateError::new(format!("Failed to launch gzip: {err}")))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| UpdateError::new("Failed to open gzip stdin"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| UpdateError::new("Failed to open gzip stdout"))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| UpdateError::new("Failed to open gzip stderr"))?;

    let (decompressed, err_bytes) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || -> std::io::Result<()> {
            let res = stdin.write_all(data);
            drop(stdin);
            res
        });
        let err_reader = scope.spawn(move || -> Vec<u8> {
            let mut buf = Vec::new();
            let _ = (&mut stderr).take(16 * 1024).read_to_end(&mut buf);
            buf
        });

        let mut out = Vec::new();
        let mut limited = stdout.take((METADATA_LIMIT + 1) as u64);
        let read_res = limited.read_to_end(&mut out);
        drop(limited);
        let _ = writer.join();
        let err_buf = err_reader.join().unwrap_or_default();
        (read_res.map(|_| out), err_buf)
    });

    let out = decompressed.map_err(|err| UpdateError::new(format!("Failed reading gzip output: {err}")))?;
    if out.len() > METADATA_LIMIT {
        let _ = child.kill();
        let _ = child.wait();
        return Err(UpdateError::new("Decompressed metadata exceeds 8 MiB"));
    }
    let status = child
        .wait()
        .map_err(|err| UpdateError::new(format!("Failed waiting for gzip: {err}")))?;
    if !status.success() {
        let detail = String::from_utf8_lossy(&err_bytes).into_owned();
        return Err(UpdateError::with_detail(
            "Failed to decompress gzip metadata",
            detail,
        ));
    }
    String::from_utf8(out).map_err(|err| UpdateError::new(err.to_string()))
}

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
            let mut req = self
                .client
                .get(valid)
                .header(USER_AGENT, "nixos-custom-package-update/1")
                .header(
                    ACCEPT,
                    "application/json, text/plain, application/octet-stream, */*;q=0.5",
                )
                .timeout(Duration::from_secs(30));
            if let Some(token) = github_api_token_for_url(valid) {
                req = req
                    .header(AUTHORIZATION, format!("Bearer {token}"))
                    .header("X-GitHub-Api-Version", "2022-11-28");
            }
            let response = req
                .send()
                .await
                .map_err(|err| UpdateError::new(err.to_string()))?
                .error_for_status()
                .map_err(|err| UpdateError::new(err.to_string()))?;
            let data =
                Self::read_limited(response, METADATA_LIMIT, "Upstream metadata exceeds 8 MiB")
                    .await?;
            decode_maybe_gzip(&data)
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

    #[test]
    fn decode_maybe_gzip_handles_plain_valid_and_corrupt_inputs() {
        assert_eq!(decode_maybe_gzip(b"Package: chatgpt\n").unwrap(), "Package: chatgpt\n");

        let mut child = Command::new("gzip")
            .args(["-c"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"Package: chatgpt\nVersion: 1.0\n")
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        assert_eq!(
            decode_maybe_gzip(&output.stdout).unwrap(),
            "Package: chatgpt\nVersion: 1.0\n"
        );

        let err = decode_maybe_gzip(&[0x1f, 0x8b, 0x08, 0x00, 0xff, 0xff]).unwrap_err();
        assert!(err.message.contains("gzip"));
    }

    #[test]
    fn github_api_token_only_applies_to_api_github_com() {
        std::env::set_var("GITHUB_TOKEN", "test-secret-token");
        assert_eq!(
            github_api_token_for_url("https://api.github.com/repos/openai/codex/releases/latest")
                .as_deref(),
            Some("test-secret-token")
        );
        assert_eq!(
            github_api_token_for_url("https://example.com/repos/openai/codex/releases/latest"),
            None
        );
        assert_eq!(
            github_api_token_for_url("http://api.github.com/repos/openai/codex/releases/latest"),
            None
        );
        std::env::remove_var("GITHUB_TOKEN");
    }
}
