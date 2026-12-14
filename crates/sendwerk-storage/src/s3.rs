//! Chunks in an S3 compatible bucket.
//!
//! Every chunk is an object, so the key is simply the path the filesystem
//! backend would use. Requests are signed with AWS signature version 4; the
//! only dependencies are `hmac` and `sha2`, both pure Rust, because a static
//! binary without a C toolchain is the whole point of this project.

use crate::{ChunkStore, StoreError};
use async_trait::async_trait;
use hmac::{Hmac, KeyInit, Mac};
use sendwerk_core::{FileId, TransferId};
use sha2::{Digest, Sha256};
use std::time::SystemTime;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone)]
pub struct S3Config {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub access_key: String,
    pub secret_key: String,
    pub prefix: String,
}

impl S3Config {
    pub fn from_env() -> Option<Self> {
        let bucket = std::env::var("SENDWERK_S3_BUCKET").ok()?;
        let endpoint = std::env::var("SENDWERK_S3_ENDPOINT").ok()?;
        let access_key = std::env::var("SENDWERK_S3_ACCESS_KEY").ok()?;
        let secret_key = std::env::var("SENDWERK_S3_SECRET_KEY").ok()?;
        Some(Self {
            endpoint: endpoint.trim_end_matches('/').to_string(),
            region: std::env::var("SENDWERK_S3_REGION").unwrap_or_else(|_| "us-east-1".into()),
            bucket,
            access_key,
            secret_key,
            prefix: std::env::var("SENDWERK_S3_PREFIX").unwrap_or_default(),
        })
    }
}

#[derive(Debug, Clone)]
pub struct S3Chunked {
    client: reqwest::Client,
    config: S3Config,
}

impl S3Chunked {
    pub fn new(config: S3Config) -> Self {
        Self {
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(120))
                .build()
                .unwrap_or_default(),
            config,
        }
    }

    pub fn from_env() -> Option<Self> {
        S3Config::from_env().map(Self::new)
    }

    fn key(&self, transfer: TransferId, file: FileId, index: u64) -> String {
        format!(
            "{}{}/{}/chunk-{}",
            self.config.prefix, transfer, file, index
        )
    }

    fn transfer_prefix(&self, transfer: TransferId) -> String {
        format!("{}{}/", self.config.prefix, transfer)
    }

    /// Path style addressing, which is what every self hosted S3 speaks.
    fn url(&self, key: &str) -> String {
        format!("{}/{}/{}", self.config.endpoint, self.config.bucket, key)
    }

    async fn request(
        &self,
        method: &str,
        key: &str,
        query: &str,
        body: Option<Vec<u8>>,
    ) -> Result<reqwest::Response, StoreError> {
        let host = self
            .config
            .endpoint
            .split("://")
            .nth(1)
            .unwrap_or(&self.config.endpoint)
            .to_string();
        let uri = format!("/{}/{}", self.config.bucket, key);
        let payload_hash = hex(&Sha256::digest(body.as_deref().unwrap_or(b"")));

        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let (date, amz_date) = timestamps(now);

        let canonical_headers =
            format!("host:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n");
        let signed_headers = "host;x-amz-content-sha256;x-amz-date";
        let canonical_request = format!(
            "{method}\n{uri}\n{query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
        );

        let scope = format!("{date}/{}/s3/aws4_request", self.config.region);
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            hex(&Sha256::digest(canonical_request.as_bytes()))
        );

        let mut signing = hmac(
            format!("AWS4{}", self.config.secret_key).as_bytes(),
            date.as_bytes(),
        );
        signing = hmac(&signing, self.config.region.as_bytes());
        signing = hmac(&signing, b"s3");
        signing = hmac(&signing, b"aws4_request");
        let signature = hex(&hmac(&signing, string_to_sign.as_bytes()));

        let authorization = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
            self.config.access_key
        );

        let url = if query.is_empty() {
            self.url(key)
        } else {
            format!("{}?{query}", self.url(key))
        };

        let mut builder = self
            .client
            .request(
                reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| StoreError::S3 {
                    status: 0,
                    message: e.to_string(),
                })?,
                url,
            )
            .header("host", host)
            .header("x-amz-content-sha256", payload_hash)
            .header("x-amz-date", amz_date)
            .header("authorization", authorization);

        if let Some(body) = body {
            builder = builder.body(body);
        }

        builder.send().await.map_err(|e| StoreError::S3 {
            status: 0,
            message: e.to_string(),
        })
    }

    /// Every key under the prefix. A listing answers at most 1000 keys at a
    /// time, so it is followed page by page until the bucket says it is done.
    /// Stopping after the first page would leave the rest of a large transfer
    /// behind for ever and under-report its size.
    async fn list(&self, prefix: &str) -> Result<Vec<(String, u64)>, StoreError> {
        let mut entries = Vec::new();
        let mut token: Option<String> = None;
        loop {
            // The canonical query string lists its parameters in sorted order.
            let query = match &token {
                Some(token) => format!(
                    "continuation-token={}&list-type=2&max-keys=1000&prefix={}",
                    uri_encode(token),
                    uri_encode(prefix)
                ),
                None => format!("list-type=2&max-keys=1000&prefix={}", uri_encode(prefix)),
            };
            let response = self.request("GET", "", &query, None).await?;
            if !response.status().is_success() {
                return Err(StoreError::S3 {
                    status: response.status().as_u16(),
                    message: response.text().await.unwrap_or_default(),
                });
            }
            let body = response.text().await.map_err(|e| StoreError::S3 {
                status: 0,
                message: e.to_string(),
            })?;

            for part in body.split("<Contents>").skip(1) {
                let key = between(part, "<Key>", "</Key>")
                    .unwrap_or_default()
                    .to_string();
                let size = between(part, "<Size>", "</Size>")
                    .and_then(|value| value.parse::<u64>().ok())
                    .unwrap_or(0);
                entries.push((key, size));
            }

            let truncated = between(&body, "<IsTruncated>", "</IsTruncated>") == Some("true");
            token = between(&body, "<NextContinuationToken>", "</NextContinuationToken>")
                .map(str::to_string);
            if !truncated || token.is_none() {
                return Ok(entries);
            }
        }
    }
}

#[async_trait]
impl ChunkStore for S3Chunked {
    async fn put_chunk(
        &self,
        transfer: TransferId,
        file: FileId,
        index: u64,
        data: &[u8],
    ) -> Result<(), StoreError> {
        let key = self.key(transfer, file, index);
        let response = self.request("PUT", &key, "", Some(data.to_vec())).await?;
        if !response.status().is_success() {
            return Err(StoreError::S3 {
                status: response.status().as_u16(),
                message: response.text().await.unwrap_or_default(),
            });
        }
        Ok(())
    }

    async fn get_chunk(
        &self,
        transfer: TransferId,
        file: FileId,
        index: u64,
    ) -> Result<Vec<u8>, StoreError> {
        let key = self.key(transfer, file, index);
        let response = self.request("GET", &key, "", None).await?;
        if !response.status().is_success() {
            return Err(StoreError::NotFound {
                file_id: file,
                index,
            });
        }
        response
            .bytes()
            .await
            .map(|bytes| bytes.to_vec())
            .map_err(|e| StoreError::S3 {
                status: 0,
                message: e.to_string(),
            })
    }

    async fn chunk_len(
        &self,
        transfer: TransferId,
        file: FileId,
        index: u64,
    ) -> Result<u64, StoreError> {
        let key = self.key(transfer, file, index);
        let response = self.request("HEAD", &key, "", None).await?;
        if !response.status().is_success() {
            return Err(StoreError::NotFound {
                file_id: file,
                index,
            });
        }
        Ok(response
            .headers()
            .get("content-length")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse().ok())
            .unwrap_or(0))
    }

    async fn delete_transfer(&self, transfer: TransferId) -> Result<(), StoreError> {
        for (key, _) in self.list(&self.transfer_prefix(transfer)).await? {
            let response = self.request("DELETE", &key, "", None).await?;
            if !response.status().is_success() && response.status().as_u16() != 404 {
                return Err(StoreError::S3 {
                    status: response.status().as_u16(),
                    message: format!("could not delete {key}"),
                });
            }
        }
        Ok(())
    }

    async fn transfer_bytes(&self, transfer: TransferId) -> Result<u64, StoreError> {
        Ok(self
            .list(&self.transfer_prefix(transfer))
            .await?
            .into_iter()
            .map(|(_, size)| size)
            .sum())
    }
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("hmac accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn between<'a>(text: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let from = text.find(start)? + start.len();
    let to = text[from..].find(end)? + from;
    Some(&text[from..to])
}

fn uri_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Days since the epoch to `YYYYMMDD` and `YYYYMMDDTHHMMSSZ` in UTC.
fn timestamps(now: u64) -> (String, String) {
    let seconds = now % 86_400;
    let days = now / 86_400;
    let (year, month, day) = civil_from_days(days as i64);
    let date = format!("{year:04}{month:02}{day:02}");
    let stamp = format!(
        "{date}T{:02}{:02}{:02}Z",
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60
    );
    (date, stamp)
}

/// Howard Hinnant's `civil_from_days`, valid for the range we care about.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_formatted_like_sigv4_expects() {
        // 2026-12-12T00:00:00Z
        let seconds = 1_797_033_600u64;
        let (date, stamp) = timestamps(seconds);
        assert_eq!(date, "20261212");
        assert_eq!(stamp, "20261212T000000Z");
    }

    #[test]
    fn keys_are_encoded() {
        assert_eq!(uri_encode("a/b c"), "a%2Fb%20c");
    }
}
