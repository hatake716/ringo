//! Minimal pure-Rust HTTP/1.1 client over loopback TCP (no TLS bloat needed for 127.0.0.1).

use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn json(&self) -> Result<Value, String> {
        serde_json::from_slice(&self.body).map_err(|e| format!("invalid JSON response: {e}"))
    }
}

/// Normalize a Strata base URL (stripping trailing `/` and `/v1`) into host:port + base path.
pub fn split_http_url(raw: &str) -> Result<(String, u16, String), String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let rest = trimmed
        .strip_prefix("http://")
        .ok_or_else(|| format!("only http:// URLs are supported for local Strata: {raw}"))?;
    let (host_port, base_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, String::new()),
    };
    let (host, port) = if let Some((h, p)) = host_port.rsplit_once(':') {
        let port: u16 = p
            .parse()
            .map_err(|_| format!("invalid port in URL: {raw}"))?;
        (h.to_string(), port)
    } else {
        (host_port.to_string(), 80)
    };
    Ok((host, port, base_path))
}

/// Send an HTTP/1.1 request to `host:port` with optional Bearer token and JSON body.
pub fn request_http(
    host: &str,
    port: u16,
    method: &str,
    path: &str,
    bearer_key: Option<&str>,
    json_body: Option<&[u8]>,
    timeout: Duration,
    max_body_bytes: usize,
) -> Result<HttpResponse, String> {
    let addr: SocketAddr = format!("{host}:{port}")
        .parse()
        .or_else(|_| {
            use std::net::ToSocketAddrs;
            (host, port)
                .to_socket_addrs()
                .map_err(|e| format!("resolve {host}:{port}: {e}"))?
                .next()
                .ok_or_else(|| format!("no address for {host}:{port}"))
        })?;

    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .map_err(|e| format!("connect {addr}: {e}"))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| format!("set read timeout: {e}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| format!("set write timeout: {e}"))?;

    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\nAccept: application/json\r\n"
    );
    if let Some(key) = bearer_key
        && !key.is_empty()
    {
        req.push_str(&format!("Authorization: Bearer {key}\r\n"));
    }
    if let Some(body) = json_body {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    req.push_str("\r\n");

    stream
        .write_all(req.as_bytes())
        .and_then(|_| {
            if let Some(body) = json_body {
                stream.write_all(body)
            } else {
                Ok(())
            }
        })
        .map_err(|e| format!("write request: {e}"))?;
    stream.flush().ok();

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader
        .read_line(&mut status_line)
        .map_err(|e| format!("read status line: {e}"))?;
    let status = parse_status_code(&status_line)?;

    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    loop {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("read header line: {e}"))?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let name_lc = name.trim().to_ascii_lowercase();
            let val = value.trim();
            if name_lc == "content-length" {
                content_length = val.parse::<usize>().ok();
            } else if name_lc == "transfer-encoding"
                && val.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            }
        }
    }

    let body = if chunked {
        read_chunked(&mut reader, max_body_bytes)?
    } else if let Some(len) = content_length {
        if len > max_body_bytes {
            return Err(format!("response body exceeds limit ({len} > {max_body_bytes})"));
        }
        let mut buf = vec![0u8; len];
        reader
            .read_exact(&mut buf)
            .map_err(|e| format!("read exact body: {e}"))?;
        buf
    } else {
        let mut buf = Vec::new();
        reader
            .take(max_body_bytes as u64)
            .read_to_end(&mut buf)
            .map_err(|e| format!("read body: {e}"))?;
        buf
    };

    Ok(HttpResponse { status, body })
}

fn parse_status_code(line: &str) -> Result<u16, String> {
    let mut parts = line.split_whitespace();
    let _proto = parts.next().ok_or_else(|| "empty HTTP status line".to_string())?;
    let code_str = parts
        .next()
        .ok_or_else(|| format!("malformed HTTP status line: {line:?}"))?;
    code_str
        .parse::<u16>()
        .map_err(|_| format!("invalid HTTP status code in {line:?}"))
}

fn read_chunked<R: BufRead>(reader: &mut R, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        reader
            .read_line(&mut size_line)
            .map_err(|e| format!("read chunk size: {e}"))?;
        let hex = size_line.trim().split(';').next().unwrap_or("").trim();
        let sz = usize::from_str_radix(hex, 16)
            .map_err(|_| format!("invalid chunk size: {size_line:?}"))?;
        if sz == 0 {
            break;
        }
        if out.len().saturating_add(sz) > max_bytes {
            return Err("chunked response exceeds limit".to_string());
        }
        let old = out.len();
        out.resize(old + sz, 0);
        reader
            .read_exact(&mut out[old..old + sz])
            .map_err(|e| format!("read chunk body: {e}"))?;
        let mut crlf = String::new();
        reader.read_line(&mut crlf).ok();
    }
    Ok(out)
}
