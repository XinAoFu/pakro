//! Direct download for precompiled Python runtime archives.

use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Instant;

use eyre::{Context, Result, bail, ensure};
use pakro_index::artifact::NetworkPolicy;
use tokio_util::sync::CancellationToken;

pub(crate) const MAX_RUNTIME_ARCHIVE_BYTES: u64 = 4 * 1024 * 1024 * 1024;

pub(crate) struct NativeArchive {
    file: File,
    filename: String,
    size: u64,
}

impl NativeArchive {
    #[cfg(test)]
    pub(crate) fn from_reader<R: Read>(
        mut reader: R,
        filename: impl Into<String>,
        max_bytes: u64,
        scratch_root: &Path,
    ) -> Result<Self> {
        let filename = filename.into();
        ensure!(max_bytes > 0, "runtime archive byte limit must be positive");
        ensure!(
            !filename.is_empty()
                && !matches!(filename.as_str(), "." | "..")
                && !filename
                    .chars()
                    .any(|ch| matches!(ch, '/' | '\\') || ch.is_control()),
            "runtime archive filename must be a single nonempty component"
        );
        std::fs::create_dir_all(scratch_root)
            .context("creating runtime archive scratch directory")?;
        let mut file =
            tempfile::tempfile_in(scratch_root).context("creating runtime archive temp file")?;
        let mut size = 0u64;
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let remaining = max_bytes - size;
            let want = remaining.saturating_add(1).min(buffer.len() as u64) as usize;
            let count = reader.read(&mut buffer[..want])?;
            if count == 0 {
                break;
            }
            size = size
                .checked_add(count as u64)
                .filter(|total| *total <= max_bytes)
                .ok_or_else(|| eyre::eyre!("runtime archive exceeds byte limit {max_bytes}"))?;
            file.write_all(&buffer[..count])?;
        }
        file.flush()?;
        file.rewind()?;
        Ok(Self {
            file,
            filename,
            size,
        })
    }

    pub(crate) fn filename(&self) -> &str {
        &self.filename
    }

    pub(crate) fn size(&self) -> u64 {
        self.size
    }
}

impl fmt::Debug for NativeArchive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeArchive")
            .field("filename", &self.filename)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

impl Read for NativeArchive {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.file.read(output)
    }
}

impl Seek for NativeArchive {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.file.seek(position)
    }
}

pub(in super::super) async fn download_runtime_archive(
    filename: &str,
    request_url: &url::Url,
    client: &reqwest::Client,
    cache_root: &Path,
    policy: NetworkPolicy,
    deadline: Instant,
    cancellation: CancellationToken,
) -> Result<NativeArchive> {
    if policy == NetworkPolicy::Offline {
        bail!("offline mode cannot download Python runtime archive {filename}");
    }
    ensure!(
        !filename.is_empty()
            && !matches!(filename, "." | "..")
            && !filename
                .chars()
                .any(|ch| matches!(ch, '/' | '\\') || ch.is_control()),
        "runtime archive filename must be a single nonempty component"
    );
    std::fs::create_dir_all(cache_root).context("creating Python runtime archive scratch dir")?;
    let mut file =
        tempfile::tempfile_in(cache_root).context("creating Python runtime download temp file")?;
    let async_deadline = tokio::time::Instant::from_std(deadline);
    let mut response = tokio::select! {
        _ = cancellation.cancelled() => bail!("runtime archive download cancelled"),
        result = tokio::time::timeout_at(async_deadline, client.get(request_url.clone()).send()) => {
            result
                .map_err(|_| eyre::eyre!("runtime archive download timed out"))?
                .context("requesting Python runtime archive")?
        }
    };
    let status = response.status();
    ensure!(
        status.is_success(),
        "failed to download Python runtime archive {filename}: HTTP {status}"
    );
    let mut size = 0u64;
    loop {
        let chunk = tokio::select! {
            _ = cancellation.cancelled() => bail!("runtime archive download cancelled"),
            result = tokio::time::timeout_at(async_deadline, response.chunk()) => {
                result
                    .map_err(|_| eyre::eyre!("runtime archive download timed out"))?
                    .context("reading Python runtime archive stream")?
            }
        };
        let Some(chunk) = chunk else {
            break;
        };
        size = size
            .checked_add(chunk.len() as u64)
            .filter(|total| *total <= MAX_RUNTIME_ARCHIVE_BYTES)
            .ok_or_else(|| {
                eyre::eyre!("runtime archive exceeds byte limit {MAX_RUNTIME_ARCHIVE_BYTES}")
            })?;
        file.write_all(&chunk)?;
    }
    file.flush()?;
    file.rewind()?;
    Ok(NativeArchive {
        file,
        filename: filename.to_owned(),
        size,
    })
}
