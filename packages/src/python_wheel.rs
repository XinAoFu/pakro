//! Wheel archive inspection from explicit inputs. No extraction or host reads.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{Read, Seek};

use eyre::{Result, ensure, eyre};
use pakro_index::{
    SupportedWheelTags, WheelTag, normalize_py_name, parse_wheel_filename,
};
use pakro_resolver::solve::{Pep440, VersionAdapter};
use sha2::Digest as _;

mod member_session;
mod metadata;

pub(crate) use member_session::WheelDirectoryReceipt;
mod record;
mod usage;
pub(crate) mod zip_directory;

pub(crate) struct WheelExpectation<'a> {
    pub filename: &'a str,
    pub name: &'a str,
    pub version: &'a str,
    pub supported: &'a SupportedWheelTags,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct WheelLimits {
    pub max_archive_bytes: u64,
    pub max_directory_bytes: u64,
    pub max_members: usize,
    pub max_member_bytes: u64,
    pub max_total_uncompressed: u64,
    pub max_metadata_bytes: usize,
    pub max_record_rows: usize,
    pub max_record_field_bytes: usize,
    pub max_header_fields: usize,
    pub max_tag_triples: usize,
}

impl Default for WheelLimits {
    fn default() -> Self {
        Self {
            max_archive_bytes: 16 * 1024 * 1024 * 1024,
            max_directory_bytes: 64 * 1024 * 1024,
            max_members: 65_536,
            max_member_bytes: 8 * 1024 * 1024 * 1024,
            max_total_uncompressed: 32 * 1024 * 1024 * 1024,
            max_metadata_bytes: 16 * 1024 * 1024,
            max_record_rows: 65_536,
            max_record_field_bytes: 128 * 1024,
            max_header_fields: 16_384,
            max_tag_triples: 65_536,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum WheelScheme {
    Purelib,
    Platlib,
    Headers,
    Scripts,
    Data,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WheelMemberRole {
    Payload,
    Record,
    LegacySignature,
}

#[derive(Debug, Clone)]
pub(crate) struct WheelMember {
    archive_index: usize,
    archive_path: String,
    scheme: WheelScheme,
    relative_path: String,
    size: u64,
    unix_mode: Option<u32>,
    role: WheelMemberRole,
    observed_sha256: [u8; 32],
}

impl WheelMember {
    pub(crate) fn archive_index(&self) -> usize {
        self.archive_index
    }
    pub(crate) fn archive_path(&self) -> &str {
        &self.archive_path
    }
    pub(crate) fn scheme(&self) -> WheelScheme {
        self.scheme
    }
    pub(crate) fn relative_path(&self) -> &str {
        &self.relative_path
    }
    pub(crate) fn size(&self) -> u64 {
        self.size
    }
    pub(crate) fn unix_mode(&self) -> Option<u32> {
        self.unix_mode
    }
    pub(crate) fn role(&self) -> WheelMemberRole {
        self.role
    }
    pub(crate) fn observed_sha256(&self) -> &[u8; 32] {
        &self.observed_sha256
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WheelWarning {
    NewerWheelMinor { major: u32, minor: u32 },
    NewerMetadataMinor { major: u32, minor: u32 },
    LegacySignature { path: String },
}

#[derive(Clone)]
pub(crate) struct WheelCoreMetadata {
    metadata_version: (u32, u32),
    fields: BTreeMap<String, Vec<String>>,
    description: String,
    raw: Vec<u8>,
}

impl WheelCoreMetadata {
    pub(crate) fn metadata_version(&self) -> (u32, u32) {
        self.metadata_version
    }
    pub(crate) fn values(&self, field: &str) -> &[String] {
        self.fields
            .get(&field.to_ascii_lowercase())
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
    pub(crate) fn description(&self) -> &str {
        &self.description
    }
    pub(crate) fn raw(&self) -> &[u8] {
        &self.raw
    }
}

/// Reuse the wheel inspector's bounded Core Metadata parser for an installed
/// member whose bytes were verified by its held package owner.
pub(crate) fn parse_installed_core_metadata(
    bytes: Vec<u8>,
    name: &str,
    version: &str,
    limits: WheelLimits,
) -> Result<WheelCoreMetadata> {
    validate_limits(limits)?;
    let mut usage = usage::InspectionUsage::default();
    let (metadata, _, _) = metadata::parse_core(bytes, name, version, limits, &mut usage)?;
    usage.check(limits)?;
    Ok(metadata)
}

impl fmt::Debug for WheelCoreMetadata {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output
            .debug_struct("WheelCoreMetadata")
            .field("metadata_version", &self.metadata_version)
            .field("field_count", &self.fields.len())
            .field("description_bytes", &self.description.len())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct WheelManifest {
    name: String,
    version: String,
    dist_info: String,
    root_scheme: WheelScheme,
    tags: Vec<WheelTag>,
    core_metadata: WheelCoreMetadata,
    members: Vec<WheelMember>,
    #[cfg(test)]
    warnings: Vec<WheelWarning>,
}

impl WheelManifest {
    pub(crate) fn name(&self) -> &str {
        &self.name
    }
    pub(crate) fn version(&self) -> &str {
        &self.version
    }
    pub(crate) fn dist_info(&self) -> &str {
        &self.dist_info
    }
    pub(crate) fn root_scheme(&self) -> WheelScheme {
        self.root_scheme
    }
    pub(crate) fn tags(&self) -> &[WheelTag] {
        &self.tags
    }
    pub(crate) fn core_metadata(&self) -> &WheelCoreMetadata {
        &self.core_metadata
    }
    pub(crate) fn members(&self) -> &[WheelMember] {
        &self.members
    }
    #[cfg(test)]
    pub(crate) fn warnings(&self) -> &[WheelWarning] {
        &self.warnings
    }
}

pub(super) fn validate_limits(limits: WheelLimits) -> Result<()> {
    ensure!(
        [
            limits.max_archive_bytes,
            limits.max_directory_bytes,
            limits.max_member_bytes,
            limits.max_total_uncompressed
        ]
        .into_iter()
        .all(|value| value != 0)
            && [
                limits.max_members,
                limits.max_metadata_bytes,
                limits.max_record_rows,
                limits.max_record_field_bytes,
                limits.max_header_fields,
                limits.max_tag_triples
            ]
            .into_iter()
            .all(|value| value != 0),
        "wheel limits must all be nonzero"
    );
    Ok(())
}

fn expand_tags<'a, I>(
    fields: [I; 3],
    limits: WheelLimits,
    usage: &mut usage::InspectionUsage,
    work: &mut usize,
) -> Result<Vec<WheelTag>>
where I: Iterator<Item = &'a str> + Clone,
{
    let count = fields[0].clone().count()
        .checked_mul(fields[1].clone().count())
        .and_then(|count| count.checked_mul(fields[2].clone().count()))
        .ok_or_else(|| eyre!("wheel Tag product limit overflow"))?;
    let total = (*work).checked_add(count)
        .ok_or_else(|| eyre!("wheel Tag expansion work limit overflow"))?;
    ensure!(
        count <= limits.max_tag_triples && total <= limits.max_tag_triples,
        "wheel Tag product or cumulative expansion work limit exceeded"
    );
    *work = total;
    usage.tag_triples = usage.tag_triples.max(total);
    let mut tags = BTreeSet::new();
    for python in fields[0].clone() {
        for abi in fields[1].clone() {
            for platform in fields[2].clone() {
                tags.insert(
                    WheelTag::new(python, abi, platform)
                        .map_err(|_| eyre!("wheel Tag contains invalid atoms"))?,
                );
            }
        }
    }
    Ok(tags.into_iter().collect())
}

fn read_metadata<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    index: usize,
    limits: WheelLimits,
) -> Result<Vec<u8>> {
    let mut member = archive
        .by_index(index)
        .map_err(|_| eyre!("ZIP metadata member cannot be read"))?;
    ensure!(
        member.size() <= limits.max_metadata_bytes as u64,
        "wheel metadata byte limit exceeded"
    );
    let mut bytes = Vec::new();
    let mut buffer = [0; 16 * 1024];
    loop {
        let count = member
            .read(&mut buffer)
            .map_err(|_| eyre!("ZIP metadata read or CRC failed"))?;
        if count == 0 {
            break;
        }
        ensure!(
            count <= limits.max_metadata_bytes.saturating_sub(bytes.len()),
            "wheel metadata byte limit exceeded"
        );
        bytes.extend_from_slice(&buffer[..count]);
    }
    ensure!(
        bytes.len() as u64 == member.size(),
        "ZIP metadata size disagrees with actual bytes"
    );
    Ok(bytes)
}

fn logical_destination(
    path: &str,
    data: Option<&str>,
    root: WheelScheme,
) -> Result<(WheelScheme, String)> {
    let Some(data) = data else {
        return Ok((root, path.to_owned()));
    };
    ensure!(path != data, "wheel .data scheme container is a file");
    let Some(tail) = path
        .strip_prefix(data)
        .and_then(|tail| tail.strip_prefix('/'))
    else {
        return Ok((root, path.to_owned()));
    };
    let (scheme, relative) = tail
        .split_once('/')
        .ok_or_else(|| eyre!("wheel .data scheme has no payload path"))?;
    ensure!(
        !relative.is_empty(),
        "wheel .data scheme has empty payload path"
    );
    let scheme = match scheme {
        "purelib" => WheelScheme::Purelib,
        "platlib" => WheelScheme::Platlib,
        "headers" => WheelScheme::Headers,
        "scripts" => {
            ensure!(
                !relative.contains('/'),
                "wheel scripts scheme forbids nested members"
            );
            WheelScheme::Scripts
        }
        "data" => WheelScheme::Data,
        _ => return Err(eyre!("wheel .data scheme is unsupported")),
    };
    Ok((scheme, relative.to_owned()))
}

/// Inspect an explicitly supplied reader without returning its capability.
#[cfg(test)]
pub(crate) fn inspect_wheel<R: Read + Seek>(
    input: R,
    expected: &WheelExpectation<'_>,
    limits: WheelLimits,
) -> Result<WheelManifest> {
    inspect_with_receipt(input, expected, limits).map(|(manifest, _)| manifest)
}

/// Retain the exact reader and already-checked bounded directory for repeated
/// member sessions. Source authentication remains the caller's responsibility.
pub(crate) fn inspect_with_receipt<R: Read + Seek>(
    mut input: R,
    expected: &WheelExpectation<'_>,
    limits: WheelLimits,
) -> Result<(WheelManifest, WheelDirectoryReceipt<R>)> {
    validate_limits(limits)?;
    ensure!(
        metadata::valid_name(expected.name) && Pep440::parse_version(expected.version).is_some(),
        "wheel expectation has invalid distribution identity"
    );
    let wheel = parse_wheel_filename(expected.filename)
        .ok_or_else(|| eyre!("wheel expectation has invalid filename"))?;
    let name = normalize_py_name(expected.name);
    ensure!(
        normalize_py_name(&wheel.name) == name
            && metadata::equal_version(&wheel.version, expected.version),
        "wheel expectation disagrees with filename identity"
    );
    let mut usage = usage::InspectionUsage::default();
    let mut filename_work = 0;
    let tags = expand_tags([
        wheel.tags.python.iter().map(String::as_str),
        wheel.tags.abi.iter().map(String::as_str),
        wheel.tags.platform.iter().map(String::as_str),
    ], limits, &mut usage, &mut filename_work)?;
    ensure!(
        expected
            .supported
            .best_rank(&wheel.tags)
            .map_err(|_| eyre!("wheel expectation has invalid supported tags"))?
            .is_some(),
        "wheel filename has no compatible tag"
    );
    let directory = zip_directory::preflight(&mut input, limits)?;
    let tag_triples = usage.tag_triples;
    usage = directory.usage;
    usage.tag_triples = tag_triples;
    let view = zip_directory::ValidatedZipView::new(input, directory.eocd_end)
        .map_err(|_| eyre!("ZIP validated reader cannot be opened"))?;
    let mut archive = zip::ZipArchive::new(view)
        .map_err(|_| eyre!("ZIP archive metadata cannot be decoded"))?;
    ensure!(
        archive.len() == directory.entries.len(),
        "ZIP directory count changed during decode"
    );
    let mut modes = Vec::with_capacity(directory.entries.len());
    for (index, entry) in directory.entries.iter().enumerate() {
        let member = archive
            .by_index(index)
            .map_err(|_| eyre!("ZIP member cannot be decoded"))?;
        ensure!(
            member.name_raw() == entry.archive_path.as_bytes()
                && member.size() == entry.size
                && member.compressed_size() == entry.compressed_size
                && member.header_start() == entry.header_start
                && member.central_header_start() == entry.central_start
                && member.data_start() == Some(entry.data_start),
            "ZIP bounded directory disagrees with decoded member"
        );
        let mode = member.unix_mode();
        ensure!(
            !member.is_symlink()
                && mode.is_none_or(|mode| {
                    let kind = mode & 0o170000;
                    kind == 0
                        || if entry.is_dir {
                            kind == 0o040000
                        } else {
                            kind == 0o100000
                        }
                }),
            "ZIP member type is not supported"
        );
        modes.push(mode);
    }
    let mut info_dirs = BTreeSet::new();
    let mut data_dirs = BTreeSet::new();
    let mut indices = BTreeMap::new();
    let mut files = BTreeSet::new();
    for (index, entry) in directory.entries.iter().enumerate() {
        let root = entry.canonical_path.split('/').next().unwrap();
        if root.ends_with(".dist-info") {
            info_dirs.insert(root);
        }
        if root.ends_with(".data") {
            data_dirs.insert(root);
        }
        indices.insert(entry.canonical_path.as_str(), index);
        if !entry.is_dir {
            files.insert(entry.canonical_path.as_str());
        }
    }
    ensure!(
        info_dirs.len() == 1,
        "wheel missing or multiple dist-info containers"
    );
    let info = *info_dirs.first().unwrap();
    ensure!(
        metadata::matches_stem(
            info.strip_suffix(".dist-info").unwrap(),
            &name,
            expected.version
        ),
        "wheel dist-info identity disagrees with expected wheel"
    );
    ensure!(
        data_dirs.len() <= 1,
        "wheel .data identity requires one container"
    );
    let data = data_dirs.first().copied();
    if let Some(data) = data {
        ensure!(
            metadata::matches_stem(data.strip_suffix(".data").unwrap(), &name, expected.version),
            "wheel .data identity disagrees with expected wheel"
        );
    }
    let required_index = |suffix: &str| -> Result<usize> {
        let path = format!("{info}/{suffix}");
        ensure!(
            files.contains(path.as_str()),
            "wheel missing required {suffix}"
        );
        Ok(*indices.get(path.as_str()).unwrap())
    };
    let wheel_index = required_index("WHEEL")?;
    let metadata_index = required_index("METADATA")?;
    let wheel_bytes = read_metadata(&mut archive, wheel_index, limits)?;
    let metadata_bytes = read_metadata(&mut archive, metadata_index, limits)?;
    usage.metadata_bytes = wheel_bytes.len().max(metadata_bytes.len());
    let wheel_headers = metadata::parse_wheel(
        &wheel_bytes,
        &tags,
        wheel.build.as_ref(),
        limits,
        &mut usage,
    )?;
    let (core_metadata, version, mut metadata_warnings) =
        metadata::parse_core(metadata_bytes, &name, expected.version, limits, &mut usage)?;
    let mut warnings = wheel_headers.warnings;
    warnings.append(&mut metadata_warnings);
    let record_path = format!("{info}/RECORD");
    let signature_paths = [format!("{info}/RECORD.jws"), format!("{info}/RECORD.p7s")];
    if let Ok(record_index) = required_index("RECORD")
        && let Ok(record_bytes) = read_metadata(&mut archive, record_index, limits)
    {
        let _ = record::parse_csv(&record_bytes, limits, &mut usage);
    }
    let mut members = Vec::new();
    let mut destinations = BTreeSet::new();
    let mut total = 0_u64;
    let mut buffer = [0; 64 * 1024];
    for (index, entry) in directory.entries.iter().enumerate() {
        if entry.is_dir {
            continue;
        }
        let mut observed = sha2::Sha256::new();
        let mut actual_size = 0_u64;
        let mut member = archive
            .by_index(index)
            .map_err(|_| eyre!("ZIP member cannot be read"))?;
        loop {
            let count = member
                .read(&mut buffer)
                .map_err(|_| eyre!("ZIP member read or CRC failed"))?;
            if count == 0 {
                break;
            }
            actual_size += count as u64;
            total += count as u64;
            observed.update(&buffer[..count]);
        }
        usage.member_bytes = usage.member_bytes.max(actual_size);
        usage.total_uncompressed = usage.total_uncompressed.max(total);
        let observed_sha256: [u8; 32] = observed.finalize().into();
        let (scheme, relative_path) =
            logical_destination(&entry.canonical_path, data, wheel_headers.root_scheme)?;
        ensure!(
            destinations.insert((scheme, relative_path.clone())),
            "wheel destination collision within scheme"
        );
        let role = if entry.canonical_path == record_path {
            WheelMemberRole::Record
        } else if signature_paths.contains(&entry.canonical_path) {
            warnings.push(WheelWarning::LegacySignature {
                path: entry.archive_path.clone(),
            });
            WheelMemberRole::LegacySignature
        } else {
            WheelMemberRole::Payload
        };
        members.push(WheelMember {
            archive_index: index,
            archive_path: entry.archive_path.clone(),
            scheme,
            relative_path,
            size: actual_size,
            unix_mode: modes[index],
            role,
            observed_sha256,
        });
    }
    let manifest = WheelManifest {
        name,
        version,
        dist_info: info.to_owned(),
        root_scheme: wheel_headers.root_scheme,
        tags: wheel_headers.tags,
        core_metadata,
        members,
        #[cfg(test)]
        warnings,
    };
    Ok((manifest, WheelDirectoryReceipt::new(archive, limits, usage)))
}
