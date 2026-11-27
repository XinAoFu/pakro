//! A graph-owned native namespace adapter. Canonical package metadata, RECORDs,
//! scripts and unrelated imports remain in their immutable package trees.
use super::super::lease::PackageLease;
use crate::packages::python_environment::prefix::UnpublishedPrefix;
use crate::packages::python_environment::prefix::verify::{
    PrefixExpectedDirectory, PrefixExpectedFile, PrefixInventoryLimits,
    TreeInventory, TreeInventoryEntry, TreeInventoryKind, verify_prefix_inventory,
};
use crate::programs::OperationContext;
use eyre::{ContextCompat, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::{Component, Path, PathBuf};

#[cfg(test)]
thread_local! {
    static AFTER_CLONE: std::cell::Cell<Option<fn(&UnpublishedPrefix)>> = const { std::cell::Cell::new(None) };
    static INITIAL_METHOD: std::cell::Cell<Option<ProjectionMethod>> = const { std::cell::Cell::new(None) };
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::libraries::package) struct NativeProjection {
    #[serde(default, skip_serializing_if = "ProjectionMethod::is_legacy")]
    pub(super) method: ProjectionMethod,
    roots: Vec<PathBuf>,
    directories: Vec<PathBuf>,
    files: Vec<ProjectionFile>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(in crate::libraries::package) enum ProjectionMethod {
    #[default]
    MacosCow,
    LinuxReflink,
    VerifiedCopy,
}
impl ProjectionMethod {
    fn is_legacy(&self) -> bool {
        *self == Self::MacosCow
    }
    pub(super) fn recipe(self) -> u32 {
        match self {
            Self::MacosCow => 2,
            Self::LinuxReflink => 3,
            Self::VerifiedCopy => 4,
        }
    }
}

pub(super) fn initial_method() -> ProjectionMethod {
    #[cfg(test)]
    if let Some(method) = INITIAL_METHOD.with(|slot| slot.take()) {
        return method;
    }
    #[cfg(target_os = "linux")]
    {
        ProjectionMethod::LinuxReflink
    }
    #[cfg(not(target_os = "linux"))]
    {
        ProjectionMethod::MacosCow
    }
}

pub(in crate::libraries::package) fn validate_metadata(
    recipe: u32,
    projection: Option<&NativeProjection>,
) -> Result<()> {
    match (recipe, projection) {
        (1, None) | (2, None) | (5, None) | (6, None) | (7, None) => Ok(()),
        (2..=4, Some(projection)) => {
            ensure!(
                recipe == projection.method.recipe()
                    && !projection.roots.is_empty()
                    && !projection.files.is_empty(),
                "shared layout recipe differs from its actual native projection method"
            );
            Ok(())
        }
        _ => eyre::bail!("shared layout recipe has no matching native projection"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectionFile {
    relative: PathBuf,
    owners: Vec<[u8; 32]>,
    size: u64,
    sha256: [u8; 32],
    mode: u32,
}
impl ProjectionFile {
    fn expected(&self) -> PrefixExpectedFile {
        PrefixExpectedFile {
            relative: self.relative.clone(),
            size: self.size,
            sha256: self.sha256,
            mode: self.mode,
        }
    }
}

fn namespace(path: &Path) -> Option<PathBuf> {
    let mut parts = path.strip_prefix("site-packages").ok()?.components();
    let Component::Normal(name) = parts.next()? else {
        return None;
    };
    let name = name.to_str()?;
    if name.ends_with(".dist-info") || name.ends_with(".egg-info") {
        return None;
    }
    Some(Path::new("site-packages").join(name))
}
fn native(path: &Path) -> bool {
    path.file_name()
        .and_then(|p| p.to_str())
        .is_some_and(|name| {
            name.ends_with(".so")
                || name.contains(".so.")
                || name.ends_with(".dylib")
                || name.ends_with(".pyd")
        })
}

pub(super) fn plan(
    context: &OperationContext,
    packages: &[PackageLease],
    method: ProjectionMethod,
) -> Result<Option<NativeProjection>> {
    let limits = PrefixInventoryLimits::default();
    let mut used_entries = 0usize;
    let mut used_paths = 0usize;
    let mut roots = BTreeMap::<PathBuf, (BTreeSet<[u8; 32]>, bool)>::new();
    for package in packages {
        for entry in package.manifest().storage.inventory.entries() {
            context.checkpoint()?;
            used_entries = used_entries
                .checked_add(1)
                .filter(|n| *n <= limits.max_files)
                .context("native namespace input entry budget exceeded")?;
            used_paths = used_paths
                .checked_add(entry.relative.as_os_str().as_encoded_bytes().len())
                .filter(|n| *n <= limits.max_total_path_bytes)
                .context("native namespace input path budget exceeded")?;
            if !matches!(entry.kind, TreeInventoryKind::File { .. }) {
                continue;
            }
            let Some(root) = namespace(&entry.relative) else {
                continue;
            };
            if root == entry.relative {
                continue;
            } // A top-level module is not a namespace.
            let (owners, has_native) = roots.entry(root).or_default();
            owners.insert(package.manifest().key());
            *has_native |= native(&entry.relative);
        }
    }
    let roots: Vec<_> = roots
        .into_iter()
        .filter_map(|(root, (owners, native))| (owners.len() > 1 && native).then_some(root))
        .collect();
    if roots.is_empty() {
        return Ok(None);
    }
    let selected: BTreeSet<_> = roots.iter().map(PathBuf::as_path).collect();
    let mut directories = BTreeSet::new();
    let mut files = BTreeMap::<PathBuf, ProjectionFile>::new();
    for package in packages {
        for entry in package.manifest().storage.inventory.entries() {
            context.checkpoint()?;
            if !namespace(&entry.relative).is_some_and(|root| selected.contains(root.as_path())) {
                continue;
            }
            match &entry.kind {
                TreeInventoryKind::Directory => {
                    ensure!(
                        entry.mode == 0o755 && !files.contains_key(&entry.relative),
                        "native namespace has a directory/file collision or unsafe mode"
                    );
                    directories.insert(entry.relative.clone());
                }
                TreeInventoryKind::File { size, sha256 } => {
                    ensure!(
                        !directories.contains(&entry.relative),
                        "native namespace has a file/directory collision"
                    );
                    let key = package.manifest().key();
                    if let Some(previous) = files.get_mut(&entry.relative) {
                        ensure!(
                            (previous.size, previous.sha256, previous.mode)
                                == (*size, *sha256, entry.mode),
                            "native namespace contributors contain conflicting files"
                        );
                        previous.owners.push(key);
                    } else {
                        files.insert(
                            entry.relative.clone(),
                            ProjectionFile {
                                relative: entry.relative.clone(),
                                owners: vec![key],
                                size: *size,
                                sha256: *sha256,
                                mode: entry.mode,
                            },
                        );
                    }
                }
                _ => eyre::bail!(
                    "native namespace projection accepts only owned regular package content"
                ),
            }
        }
    }
    directories.insert("site-packages".into());
    let file_paths: BTreeSet<_> = files.keys().cloned().collect();
    for file in files.values_mut() {
        file.owners.sort();
        file.owners.dedup();
        let mut ancestor = file.relative.parent();
        while let Some(parent) = ancestor.filter(|p| !p.as_os_str().is_empty()) {
            ensure!(
                !file_paths.contains(parent),
                "native namespace file occupies an ancestor directory"
            );
            directories.insert(parent.into());
            ancestor = parent.parent();
        }
    }
    Ok(Some(NativeProjection {
        method,
        roots,
        directories: directories.into_iter().collect(),
        files: files.into_values().collect(),
    }))
}

fn open_source(
    package: &PackageLease,
    entry: &TreeInventoryEntry,
    _index: &BTreeMap<&Path, &TreeInventoryEntry>,
) -> Result<File> {
    Ok(File::open(package.root().join(&entry.relative))?)
}

pub(super) fn materialize(
    context: &OperationContext,
    prefix: &mut UnpublishedPrefix,
    packages: &[PackageLease],
    projection: &NativeProjection,
) -> Result<bool> {
    let packages: BTreeMap<_, _> = packages
        .iter()
        .map(|package| {
            (
                package.manifest().key(),
                (
                    package,
                    package
                        .manifest()
                        .storage
                        .inventory
                        .entries()
                        .iter()
                        .map(|entry| (entry.relative.as_path(), entry))
                        .collect::<BTreeMap<_, _>>(),
                ),
            )
        })
        .collect();
    for directory in &projection.directories {
        context.checkpoint()?;
        prefix.create_dir_all(directory)?;
    }
    for file in &projection.files {
        context.checkpoint()?;
        let (package, index) = packages
            .get(&file.owners[0])
            .context("native namespace source owner is missing")?;
        let entry = index
            .get(file.relative.as_path())
            .context("native namespace source file is missing")?;
        let source = open_source(package, entry, index)?;
        match projection.method {
            ProjectionMethod::MacosCow => {
                prefix.clone_file_exclusive(&source, &file.expected())?;
            }
            ProjectionMethod::LinuxReflink => {
                if prefix
                    .try_reflink_file_exclusive(&source, &file.expected())?
                    .is_none()
                {
                    return Ok(false);
                }
            }
            ProjectionMethod::VerifiedCopy => {
                prefix.copy_file_exclusive(&source, &file.expected())?;
            }
        }
    }
    #[cfg(test)]
    AFTER_CLONE.with(|slot| {
        if let Some(hook) = slot.take() {
            hook(prefix);
        }
    });
    Ok(true)
}

pub(in crate::libraries::package) fn verify_output(
    prefix: &UnpublishedPrefix,
    generated: &[PrefixExpectedFile],
    projection: Option<&NativeProjection>,
) -> Result<TreeInventory> {
    let mut files = generated.to_vec();
    let mut directories = BTreeSet::<PathBuf>::new();
    if let Some(projection) = projection {
        files.extend(projection.files.iter().map(ProjectionFile::expected));
        directories.extend(projection.directories.iter().cloned());
    }
    for file in &files {
        let mut parent = file.relative.parent();
        while let Some(path) = parent.filter(|p| !p.as_os_str().is_empty()) {
            directories.insert(path.into());
            parent = path.parent();
        }
    }
    let directories: Vec<_> = directories
        .into_iter()
        .map(|relative| PrefixExpectedDirectory {
            relative,
            mode: 0o755,
        })
        .collect();
    Ok(verify_prefix_inventory(
        prefix,
        &files,
        &directories,
        PrefixInventoryLimits::default(),
    )?
    .into_tree_inventory())
}

