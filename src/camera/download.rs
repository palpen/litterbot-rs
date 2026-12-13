//! Playback URLs come from the cloud. Never reuse account authentication or proxies.
use super::{CameraClient, http_error};
use crate::{Error, Result};
use reqwest::{Client, StatusCode};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use url::Url;

const MAX_CHUNKS: usize = 128;
const MAX_CLIP_BYTES: usize = 128 * 1024 * 1024;

fn secure_url(raw: &str) -> Result<Url> {
    let invalid = || Error::Invalid("Expected an HTTPS media URL on the default port".into());
    let url = Url::parse(raw).map_err(|_| invalid())?;
    if url.scheme() != "https"
        || url
            .domain()
            .is_none_or(|name| name.is_empty() || name.contains('*'))
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    Ok(url)
}

impl CameraClient {
    /// Configure exact, independently verified CDN or bucket origins.
    /// No media hosts are trusted by default. Never construct this list from a
    /// service response. Both HLS and MP4 URLs must match configured origins.
    pub fn with_media_origins(mut self, origins: &[&str]) -> Result<Self> {
        self.media_origins.clear();
        for origin in origins {
            let url = secure_url(origin)?;
            if url.path() != "/" || url.query().is_some() {
                return Err(Error::Invalid(
                    "Media origins cannot include paths or queries".into(),
                ));
            }
            self.media_origins.insert(url.origin());
        }
        Ok(self)
    }

    fn media_url(&self, raw: &str) -> Result<Url> {
        let url = secure_url(raw)?;
        if !self.media_origins.contains(&url.origin()) {
            return Err(Error::Invalid(
                "Unapproved media origin. Configure trusted hosts with with_media_origins".into(),
            ));
        }
        Ok(url)
    }

    pub(super) fn validate_playback(&self, raw: &Value) -> Result<()> {
        let invalid = || Error::Protocol("Malformed camera playback metadata".into());
        if !raw.is_object() || (raw["chunks"].is_null() && raw["hlsUrl"].is_null()) {
            return Err(invalid());
        }
        if !raw["hlsUrl"].is_null() {
            self.media_url(raw["hlsUrl"].as_str().ok_or_else(invalid)?)?;
        }
        if let Some(list) = raw.get("chunks") {
            let chunks = list.as_array().ok_or_else(invalid)?;
            if chunks.len() > MAX_CHUNKS {
                return Err(Error::Protocol("Too many media chunks".into()));
            }
            for chunk in chunks {
                self.media_url(chunk["downloadUrl"].as_str().ok_or_else(invalid)?)?;
            }
        }
        Ok(())
    }

    async fn chunk_urls(&self, id: &str) -> Result<Option<Vec<Url>>> {
        let Some(playback) = self.get_video_playback(id).await? else {
            return Ok(None);
        };
        let mut urls = Vec::new();
        for chunk in playback.chunks() {
            let url = self.media_url(&chunk.download_url)?;
            #[cfg(test)]
            let url = self.session.route(url.as_str())?;
            urls.push(url);
        }
        Ok(Some(urls))
    }

    /// Collect an entire clip in memory, up to 128 chunks and 128 MiB total.
    /// For larger batches prefer streaming to disk with download_video.
    pub async fn fetch_video_chunks(&self, clip_id: &str) -> Result<Option<Vec<Vec<u8>>>> {
        let Some(urls) = self.chunk_urls(clip_id).await? else {
            return Ok(None);
        };
        let mut transfer = Transfer::new()?;
        let mut chunks = Vec::with_capacity(urls.len());
        for url in urls {
            let mut bytes = Vec::new();
            transfer.write(url, &mut bytes).await?;
            chunks.push(bytes);
        }
        Ok(Some(chunks))
    }

    /// Stream separate MP4 chunks into a trusted, application-controlled directory.
    /// Existing files are never replaced. On Unix files are created with mode 0600.
    /// Elsewhere, provision private directory ACLs before calling this function.
    /// An interrupted transfer attempts to remove files it created.
    pub async fn download_video(
        &self,
        clip_id: &str,
        directory: &Path,
    ) -> Result<Option<Vec<PathBuf>>> {
        if clip_id.is_empty()
            || clip_id.len() > 128
            || !clip_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err(Error::Invalid(
                "Expected an alphanumeric clip ID with optional dashes or underscores".into(),
            ));
        }
        let Some(urls) = self.chunk_urls(clip_id).await? else {
            return Ok(None);
        };
        if urls.is_empty() {
            return Ok(Some(vec![]));
        }
        let mut transfer = Transfer::new()?;
        let mut builder = tokio::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        builder.mode(0o700);
        builder.create(directory).await.map_err(storage_error)?;
        let metadata = tokio::fs::symlink_metadata(directory)
            .await
            .map_err(storage_error)?;
        if !metadata.is_dir() {
            return Err(Error::Invalid("Expected a private media directory".into()));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o022 != 0 {
                return Err(Error::Invalid(
                    "Media directory must not be writable by other users".into(),
                ));
            }
        }
        let mut batch = PendingFiles(Vec::with_capacity(urls.len()));
        for (i, url) in urls.into_iter().enumerate() {
            let path = directory.join(format!("{clip_id}_{i:02}.mp4"));
            let mut options = tokio::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            options.mode(0o600);
            let mut file = options.open(&path).await.map_err(storage_error)?;
            batch.0.push(path);
            transfer.write(url, &mut file).await?;
            file.flush().await.map_err(storage_error)?;
        }
        Ok(Some(std::mem::take(&mut batch.0)))
    }
}

fn storage_error(e: std::io::Error) -> Error {
    Error::Invalid(format!("Could not save camera recording ({})", e.kind()))
}

struct PendingFiles(Vec<PathBuf>);

impl Drop for PendingFiles {
    fn drop(&mut self) {
        for path in self.0.drain(..) {
            let _ = std::fs::remove_file(path);
        }
    }
}

struct Transfer {
    client: Client,
    remaining: usize,
}

impl Transfer {
    fn new() -> Result<Self> {
        let builder = Client::builder()
            .no_proxy()
            .retry(reqwest::retry::never())
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30));
        #[cfg(not(test))]
        let builder = builder.https_only(true);
        Ok(Self {
            client: builder.build()?,
            remaining: MAX_CLIP_BYTES,
        })
    }

    async fn write(&mut self, url: Url, sink: &mut (impl AsyncWrite + Unpin)) -> Result<()> {
        let mut response = self.client.get(url).send().await.map_err(http_error)?;
        if response.status() != StatusCode::OK {
            return Err(Error::Status(response.status()));
        }
        let limit = || Error::Protocol("Camera clip exceeds byte limit".into());
        if response
            .content_length()
            .is_some_and(|size| size > self.remaining as u64)
        {
            return Err(limit());
        }
        let before = self.remaining;
        while let Some(chunk) = response.chunk().await.map_err(http_error)? {
            self.remaining = self.remaining.checked_sub(chunk.len()).ok_or_else(limit)?;
            sink.write_all(&chunk).await.map_err(storage_error)?;
        }
        if before == self.remaining {
            return Err(Error::Protocol("Empty camera video chunk".into()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{io::AsyncReadExt, net::TcpListener};

    #[tokio::test]
    async fn aggregate_byte_limit_applies_even_without_content_length() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/chunk", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move {
            for response in [
                "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc",
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n2\r\nde\r\n0\r\n\r\n",
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nde",
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(socket.read_u8().await.unwrap());
                }
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let mut transfer = Transfer::new().unwrap();
        transfer.remaining = 4;
        let mut bytes = Vec::new();
        transfer.write(url.clone(), &mut bytes).await.unwrap();
        assert_eq!(transfer.remaining, 1);
        for _ in 0..2 {
            assert!(matches!(
                transfer.write(url.clone(), &mut bytes).await,
                Err(Error::Protocol(_))
            ));
            assert_eq!(bytes, b"abc");
        }
        server.await.unwrap();
    }
}
