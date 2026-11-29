//! Lightweight ZIP directory listing backed directly by `zip::ZipArchive`.

use std::io::{self, Read, Seek, SeekFrom};

use eyre::{Result, ensure, eyre};

use super::WheelLimits;
use super::usage::InspectionUsage;

pub(crate) struct CentralMember {
    pub zip_index: usize,
    pub archive_path: String,
    pub canonical_path: String,
    pub is_dir: bool,
    pub size: u64,
    pub compressed_size: u64,
    pub header_start: u64,
    pub central_start: u64,
    pub data_start: u64,
}

pub(crate) struct DirectoryInventory {
    pub entries: Vec<CentralMember>,
    pub eocd_end: u64,
    pub(super) usage: InspectionUsage,
}

pub(super) fn normalize_path(path: &str, label: &str) -> Result<String> {
    ensure!(
        !path.is_empty()
            && !path.contains(['\0', '\\'])
            && !path.starts_with('/')
            && !(path.as_bytes().get(1) == Some(&b':') && path.as_bytes()[0].is_ascii_alphabetic()),
        "{label}: unsafe path"
    );
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                ensure!(parts.pop().is_some(), "{label}: path escapes archive root");
            }
            _ => parts.push(part),
        }
    }
    ensure!(!parts.is_empty(), "{label}: empty path");
    Ok(parts.join("/"))
}

pub(crate) fn preflight<R: Read + Seek>(
    input: &mut R,
    _limits: WheelLimits,
) -> Result<DirectoryInventory> {
    let length = input
        .seek(SeekFrom::End(0))
        .map_err(|_| eyre!("ZIP seek failed"))?;
    input
        .seek(SeekFrom::Start(0))
        .map_err(|_| eyre!("ZIP seek failed"))?;
    let mut archive = zip::ZipArchive::new(&mut *input)
        .map_err(|e| eyre!("ZIP archive cannot be opened: {e}"))?;
    let count = archive.len();
    let mut entries: Vec<CentralMember> = Vec::with_capacity(count);
    let mut seen: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let mut usage = InspectionUsage {
        archive_bytes: length,
        members: count as u64,
        ..InspectionUsage::default()
    };
    let mut total_size = 0_u64;
    for index in 0..count {
        let member = archive
            .by_index_raw(index)
            .map_err(|e| eyre!("ZIP member cannot be decoded: {e}"))?;
        let archive_path = std::str::from_utf8(member.name_raw())
            .map_err(|_| eyre!("ZIP name is not UTF-8"))?
            .to_owned();
        let canonical_path = normalize_path(&archive_path, "ZIP path")?;
        let is_dir = member.is_dir();
        let size = member.size();
        usage.member_bytes = usage.member_bytes.max(size);
        total_size = total_size.saturating_add(size);
        usage.total_uncompressed = total_size;
        let entry = CentralMember {
            zip_index: index,
            archive_path,
            canonical_path: canonical_path.clone(),
            is_dir,
            size,
            compressed_size: member.compressed_size(),
            header_start: member.header_start(),
            central_start: member.central_header_start(),
            data_start: member.data_start().unwrap_or(0),
        };
        if let Some(&existing) = seen.get(&canonical_path) {
            entries[existing] = entry;
        } else {
            seen.insert(canonical_path, entries.len());
            entries.push(entry);
        }
    }
    Ok(DirectoryInventory {
        entries,
        eocd_end: length,
        usage,
    })
}

/// Thin pass-through wrapper retaining ownership of the underlying reader.
pub(crate) struct ValidatedZipView<R> {
    input: R,
}
impl<R: Read + Seek> ValidatedZipView<R> {
    pub(crate) fn new(mut input: R, _end: u64) -> io::Result<Self> {
        input.seek(SeekFrom::Start(0))?;
        Ok(Self { input })
    }

    pub(super) fn into_input(self) -> R {
        self.input
    }
}
impl<R: Read + Seek> Read for ValidatedZipView<R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.input.read(output)
    }
}
impl<R: Read + Seek> Seek for ValidatedZipView<R> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.input.seek(from)
    }
}
