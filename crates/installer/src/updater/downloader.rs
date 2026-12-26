use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::updater::chain::{UpdateChain, UpdateStep};
use crate::updater::manifest::PlatformUpdateInfo;

const MAX_DOWNLOAD_ATTEMPTS: usize = 4;

pub struct UpdateDownloader {
    client: reqwest::Client,
    temp_dir: PathBuf,
}

impl UpdateDownloader {
    pub fn new(client: reqwest::Client) -> Self {
        let temp_dir = std::env::temp_dir().join("pulsar-update");
        let _ = std::fs::remove_dir_all(&temp_dir);
        let _ = std::fs::create_dir_all(&temp_dir);
        Self { client, temp_dir }
    }

    /// Produce the new binary for `chain`. Patches are applied on top of
    /// `base_binary` (the running executable). A patch that cannot be
    /// downloaded, applied or verified falls back to the full download.
    pub async fn apply_chain(
        &self,
        chain: &UpdateChain,
        platform: &PlatformUpdateInfo,
        base_binary: &Path,
    ) -> Result<PathBuf> {
        if chain.steps.is_empty() {
            anyhow::bail!("update chain has no steps");
        }
        if !chain.has_full_download {
            match self.apply_patches(chain, platform, base_binary).await {
                Ok(path) => return Ok(path),
                Err(error) => {
                    tracing::warn!("Patch update failed, downloading the full binary: {error:#}")
                }
            }
        }
        self.download_full(platform).await
    }

    async fn apply_patches(
        &self,
        chain: &UpdateChain,
        platform: &PlatformUpdateInfo,
        base_binary: &Path,
    ) -> Result<PathBuf> {
        let mut current_file = base_binary.to_path_buf();

        for step in &chain.steps {
            let UpdateStep::Patch {
                from_version,
                to_version,
                patch_info,
            } = step
            else {
                anyhow::bail!("full download step inside a patch chain");
            };
            tracing::info!("Applying patch {} -> {}", from_version, to_version);

            let patch_path = self.temp_dir.join(&patch_info.asset_name);
            self.download_file(&patch_info.url, &patch_path)
                .await
                .context("downloading patch")?;

            let actual_hash = compute_file_hash(&patch_path)?;
            if actual_hash != patch_info.sha256 {
                anyhow::bail!(
                    "Patch SHA256 mismatch for {} -> {}: expected {}, got {}",
                    from_version,
                    to_version,
                    patch_info.sha256,
                    actual_hash
                );
            }

            let patched_file = self.temp_dir.join(format!(
                "patched-{}{}",
                to_version,
                crate::updater::platform::platform_extension()
            ));

            let compressed = std::fs::read(&patch_path).context("reading patch file")?;
            let uncompressed = zstd::decode_all(compressed.as_slice())
                .context("zstd decompression failed")?;

            let old = std::fs::read(&current_file).context("reading base binary")?;
            let mut new = Vec::with_capacity(old.len() + 1024);
            bsdiff::patch(&old, &mut uncompressed.as_slice(), &mut new)
                .context("bsdiff::patch failed")?;

            std::fs::write(&patched_file, &new).context("writing patched binary")?;
            current_file = patched_file;
        }

        // A patch applied to the wrong base can "succeed" with garbage.
        let actual_hash = compute_file_hash(&current_file)?;
        if actual_hash != platform.full_sha256 {
            anyhow::bail!(
                "patched binary SHA256 mismatch: expected {}, got {}",
                platform.full_sha256,
                actual_hash
            );
        }
        Ok(current_file)
    }

    async fn download_full(&self, platform: &PlatformUpdateInfo) -> Result<PathBuf> {
        tracing::info!("Full download ({} bytes)", platform.full_size_bytes);

        let binary_name = format!(
            "pulsar-installer{}",
            crate::updater::platform::platform_extension()
        );
        let dest = self.temp_dir.join(&binary_name);
        self.download_file(&platform.full_url, &dest)
            .await
            .context("downloading full binary")?;

        let actual_hash = compute_file_hash(&dest)?;
        if actual_hash != platform.full_sha256 {
            anyhow::bail!(
                "Binary SHA256 mismatch: expected {}, got {}",
                platform.full_sha256,
                actual_hash
            );
        }
        Ok(dest)
    }

    async fn download_file(&self, url: &str, dest: &Path) -> Result<()> {
        tracing::info!("Downloading {} -> {}", url, dest.display());
        let mut staged_name = dest
            .file_name()
            .context("invalid destination path")?
            .to_os_string();
        staged_name.push(".part");
        let part = dest.with_file_name(staged_name);

        let mut last_error = None;
        for attempt in 0..MAX_DOWNLOAD_ATTEMPTS {
            let result = async {
                let mut response = self
                    .client
                    .get(url)
                    .send()
                    .await
                    .context("HTTP request failed")?
                    .error_for_status()
                    .context("HTTP error response")?;

                let mut file = tokio::fs::File::create(&part)
                    .await
                    .with_context(|| format!("creating staging file {}", part.display()))?;
                while let Some(chunk) = response.chunk().await.context("reading response body")? {
                    file.write_all(&chunk)
                        .await
                        .context("writing downloaded file")?;
                }
                file.flush().await.context("flushing downloaded file")?;
                drop(file);
                tokio::fs::rename(&part, dest)
                    .await
                    .context("finalizing downloaded file")?;
                Ok::<(), anyhow::Error>(())
            }
            .await;

            match result {
                Ok(()) => return Ok(()),
                Err(error) => {
                    let _ = tokio::fs::remove_file(&part).await;
                    if attempt + 1 == MAX_DOWNLOAD_ATTEMPTS {
                        return Err(error).context(format!(
                            "download failed after {} attempts",
                            MAX_DOWNLOAD_ATTEMPTS
                        ));
                    }
                    tracing::warn!(
                        "Update download attempt {}/{} failed for {}: {:#}; retrying",
                        attempt + 1,
                        MAX_DOWNLOAD_ATTEMPTS,
                        url,
                        error
                    );
                    last_error = Some(error);
                    tokio::time::sleep(std::time::Duration::from_secs(1 << attempt)).await;
                }
            }
        }

        Err(last_error.expect("download attempt loop always runs"))
    }
}

fn compute_file_hash(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updater::chain::compute_update_chain;
    use crate::updater::manifest::PatchInfo;
    use std::io::{Read, Write};

    fn sha(bytes: &[u8]) -> String {
        hex::encode(Sha256::digest(bytes))
    }

    /// Serve fixed bodies by path on a local port; returns the base URL.
    fn serve(routes: Vec<(&'static str, Vec<u8>)>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = [0u8; 4096];
                let read = stream.read(&mut request).unwrap();
                let request = String::from_utf8_lossy(&request[..read]).into_owned();
                let path = request.split_whitespace().nth(1).unwrap_or("");
                let body = routes.iter().find(|(p, _)| *p == path).map(|(_, b)| b);
                let status = if body.is_some() { "200 OK" } else { "404 Not Found" };
                let body = body.cloned().unwrap_or_default();
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(&body).unwrap();
            }
        });
        base
    }

    /// Run a 1.0.0 -> 1.1.0 patch update with `installed` as the running binary.
    fn update_from(installed: &[u8], test: &str) -> Vec<u8> {
        let old = b"old binary contents ".repeat(64);
        let new = b"new binary contents, longer ".repeat(64);
        let mut raw = Vec::new();
        bsdiff::diff(&old, &new, &mut raw).unwrap();
        let patch = zstd::encode_all(raw.as_slice(), 1).unwrap();
        let base = serve(vec![("/patch", patch.clone()), ("/full", new.clone())]);
        let platform = PlatformUpdateInfo {
            full_asset_name: "full".into(),
            full_url: format!("{base}/full"),
            full_sha256: sha(&new),
            full_size_bytes: new.len() as u64,
            patches: vec![PatchInfo {
                from_version: "1.0.0".into(),
                to_version: "1.1.0".into(),
                asset_name: "patch.zst".into(),
                url: format!("{base}/patch"),
                sha256: sha(&patch),
                size_bytes: patch.len() as u64,
            }],
        };

        let temp_dir = std::env::temp_dir().join(format!(
            "pulsar-update-test-{}-{test}",
            std::process::id()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let exe = temp_dir.join("installed");
        std::fs::write(&exe, installed).unwrap();
        let downloader = UpdateDownloader {
            client: crate::updater::update_client(),
            temp_dir: temp_dir.clone(),
        };
        let chain = compute_update_chain("1.0.0", "1.1.0", &platform);
        assert!(!chain.has_full_download);

        let result = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(downloader.apply_chain(&chain, &platform, &exe))
            .unwrap();
        let name = result.file_name().unwrap().to_string_lossy().into_owned();
        let bytes = std::fs::read(&result).unwrap();
        let _ = std::fs::remove_dir_all(&temp_dir);
        assert_eq!(bytes, new, "{name}");
        name.into_bytes()
    }

    #[test]
    fn patches_the_running_binary() {
        let old = b"old binary contents ".repeat(64);
        assert!(update_from(&old, "patch").starts_with(b"patched-"));
    }

    #[test]
    fn falls_back_to_the_full_download_when_the_patch_does_not_fit() {
        let other = b"a locally built binary ".repeat(64);
        assert!(update_from(&other, "fallback").starts_with(b"pulsar-installer"));
    }
}
