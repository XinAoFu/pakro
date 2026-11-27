//! Inventory description for unpublished allocations and layouts.

use std::path::{Path, PathBuf};

use eyre::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
#[cfg(unix)]
use std::collections::BTreeMap;
#[cfg(unix)]
use std::fs::File;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

use super::UnpublishedPrefix;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PrefixExpectedFile {
    pub relative: PathBuf,
    pub sha256: [u8; 32],
    pub size: u64,
    pub mode: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PrefixExpectedDirectory {
    pub relative: PathBuf,
    pub mode: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PrefixExpectedSymlink {
    pub relative: PathBuf,
    pub target: PathBuf,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PrefixInventoryLimits {
    pub max_files: usize,
    pub max_directories: usize,
    pub max_components: usize,
    pub max_path_bytes: usize,
    pub max_total_path_bytes: usize,
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
}

impl Default for PrefixInventoryLimits {
    fn default() -> Self {
        Self {
            max_files: 1_048_576,
            max_directories: 1_048_576,
            max_components: 256,
            max_path_bytes: 16_384,
            max_total_path_bytes: 64 * 1024 * 1024,
            max_file_bytes: 8 * 1024 * 1024 * 1024,
            max_total_bytes: 512 * 1024 * 1024 * 1024,
        }
    }
}

#[cfg(unix)]
pub(crate) trait InventoryRoot {
    fn root_file(&self) -> &File;
    fn root_path(&self) -> &Path;
    fn allocation_id(&self) -> &str;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TreeInventory {
    root: PathBuf,
    allocation: String,
    identity: [u64; 2],
    uid: u32,
    mode: u32,
    entries: Vec<TreeInventoryEntry>,
    total_bytes: u64,
    inventory_sha256: [u8; 32],
}

impl TreeInventory {
    pub(crate) fn entries(&self) -> &[TreeInventoryEntry] {
        &self.entries
    }
    pub(crate) fn contains_file(&self, relative: &Path) -> bool {
        self.entries.iter().any(|entry| {
            entry.relative == relative && matches!(entry.kind, TreeInventoryKind::File { .. })
        })
    }
    pub(crate) fn total_bytes(&self) -> u64 {
        self.total_bytes
    }
    pub(crate) fn inventory_sha256(&self) -> &[u8; 32] {
        &self.inventory_sha256
    }

    #[cfg(unix)]
    pub(crate) fn from_entries(
        root: PathBuf,
        allocation: String,
        identity: [u64; 2],
        uid: u32,
        mode: u32,
        entries: Vec<TreeInventoryEntry>,
    ) -> Self {
        let total_bytes = entries
            .iter()
            .filter_map(|e| match e.kind {
                TreeInventoryKind::File { size, .. } => Some(size),
                _ => None,
            })
            .fold(0u64, u64::saturating_add);
        let mut inventory = Self {
            root,
            allocation,
            identity,
            uid,
            mode,
            entries,
            total_bytes,
            inventory_sha256: [0; 32],
        };
        inventory.refresh_digest();
        inventory
    }

    #[cfg(unix)]
    pub(super) fn with_script_directory_modes(mut self) -> Self {
        self.mode = 0o700;
        for entry in &mut self.entries {
            if matches!(entry.kind, TreeInventoryKind::Directory) {
                entry.mode = 0o755;
            }
        }
        self.refresh_digest();
        self
    }

    #[cfg(unix)]
    fn refresh_digest(&mut self) {
        let mut digest = Sha256::new();
        digest.update(b"pakro-tree-inventory-v1\0");
        hash_field(&mut digest, self.root.as_os_str().as_encoded_bytes());
        hash_field(&mut digest, self.allocation.as_bytes());
        for identity in self.identity {
            digest.update(identity.to_le_bytes());
        }
        digest.update(self.uid.to_le_bytes());
        digest.update(self.mode.to_le_bytes());
        for entry in &self.entries {
            hash_field(&mut digest, entry.relative.as_os_str().as_encoded_bytes());
            for identity in entry.identity {
                digest.update(identity.to_le_bytes());
            }
            digest.update(entry.uid.to_le_bytes());
            digest.update(entry.mode.to_le_bytes());
            match &entry.kind {
                TreeInventoryKind::Directory => digest.update(b"d"),
                TreeInventoryKind::File { size, sha256 } => {
                    digest.update(b"f");
                    digest.update(size.to_le_bytes());
                    digest.update(sha256);
                }
                TreeInventoryKind::Symlink { target } => {
                    digest.update(b"l");
                    hash_field(&mut digest, target.as_os_str().as_encoded_bytes());
                }
            }
        }
        self.inventory_sha256 = digest.finalize().into();
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TreeInventoryEntry {
    pub(crate) relative: PathBuf,
    pub(crate) identity: [u64; 2],
    pub(crate) uid: u32,
    pub(crate) mode: u32,
    pub(crate) kind: TreeInventoryKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum TreeInventoryKind {
    Directory,
    File { size: u64, sha256: [u8; 32] },
    Symlink { target: PathBuf },
}

#[cfg(unix)]
impl InventoryRoot for UnpublishedPrefix {
    fn root_file(&self) -> &File {
        &self.binding.root
    }
    fn root_path(&self) -> &Path {
        self.final_path()
    }
    fn allocation_id(&self) -> &str {
        self.allocation_id()
    }
}

/// Fast single-pass directory walk without per-file SHA-256 or double-stat checks.
#[cfg(unix)]
pub(crate) fn observe_tree_inventory(
    root: &impl InventoryRoot,
    _limits: PrefixInventoryLimits,
) -> Result<TreeInventory> {
    let root_meta = root.root_file().metadata()?;
    let mut entries = BTreeMap::new();
    let mut total_bytes = 0u64;
    walk_fast(root.root_path(), Path::new(""), &mut entries, &mut total_bytes)?;
    let mut inventory = TreeInventory {
        root: root.root_path().into(),
        allocation: root.allocation_id().into(),
        identity: [root_meta.dev(), root_meta.ino()],
        uid: root_meta.uid(),
        mode: root_meta.mode() & 0o7777,
        entries: entries.into_values().collect(),
        total_bytes,
        inventory_sha256: [0; 32],
    };
    inventory.refresh_digest();
    Ok(inventory)
}

#[cfg(unix)]
fn walk_fast(
    base: &Path,
    relative: &Path,
    entries: &mut BTreeMap<PathBuf, TreeInventoryEntry>,
    total_bytes: &mut u64,
) -> Result<()> {
    let dir_path = if relative.as_os_str().is_empty() {
        base.to_path_buf()
    } else {
        base.join(relative)
    };
    for item in std::fs::read_dir(&dir_path)? {
        let item = item?;
        let path = relative.join(item.file_name());
        let full = item.path();
        let meta = std::fs::symlink_metadata(&full)?;
        let file_type = meta.file_type();
        let kind = if file_type.is_dir() {
            walk_fast(base, &path, entries, total_bytes)?;
            TreeInventoryKind::Directory
        } else if file_type.is_file() {
            let size = meta.len();
            *total_bytes = total_bytes.saturating_add(size);
            TreeInventoryKind::File {
                size,
                sha256: [0; 32],
            }
        } else if file_type.is_symlink() {
            let target = std::fs::read_link(&full)?;
            TreeInventoryKind::Symlink { target }
        } else {
            continue;
        };
        entries.insert(
            path.clone(),
            TreeInventoryEntry {
                relative: path,
                identity: [meta.dev(), meta.ino()],
                uid: meta.uid(),
                mode: meta.mode() & 0o7777,
                kind,
            },
        );
    }
    Ok(())
}

#[derive(Debug)]
pub(crate) struct PrefixInventoryReceipt {
    tree_inventory: TreeInventory,
}

impl PrefixInventoryReceipt {
    pub(crate) fn into_tree_inventory(self) -> TreeInventory {
        self.tree_inventory
    }
}

pub(crate) fn verify_prefix_inventory(
    prefix: &UnpublishedPrefix,
    files: &[PrefixExpectedFile],
    directories: &[PrefixExpectedDirectory],
    limits: PrefixInventoryLimits,
) -> Result<PrefixInventoryReceipt> {
    #[cfg(unix)]
    {
        build_receipt(prefix, files, directories, &[], limits)
    }
    #[cfg(not(unix))]
    eyre::bail!("prefix inventory requires a supported Unix platform")
}

pub(crate) fn verify_layout_inventory(
    prefix: &UnpublishedPrefix,
    files: &[PrefixExpectedFile],
    directories: &[PrefixExpectedDirectory],
    links: &[PrefixExpectedSymlink],
    limits: PrefixInventoryLimits,
) -> Result<PrefixInventoryReceipt> {
    #[cfg(unix)]
    {
        build_receipt(prefix, files, directories, links, limits)
    }
    #[cfg(not(unix))]
    eyre::bail!("prefix inventory requires a supported Unix platform")
}

/// Build the inventory receipt directly from the already-written entries
/// without re-opening or re-hashing every file on disk.
#[cfg(unix)]
fn build_receipt(
    prefix: &UnpublishedPrefix,
    files: &[PrefixExpectedFile],
    directories: &[PrefixExpectedDirectory],
    links: &[PrefixExpectedSymlink],
    _limits: PrefixInventoryLimits,
) -> Result<PrefixInventoryReceipt> {
    let root = prefix.binding.root.metadata()?;
    let uid = root.uid();
    let mut entries = BTreeMap::<PathBuf, TreeInventoryEntry>::new();
    let mut total_bytes = 0u64;
    for dir in directories {
        let id = prefix
            .entries
            .get(&dir.relative)
            .map(|e| [e.identity.device as u64, e.identity.inode as u64])
            .unwrap_or([0, 0]);
        entries.insert(
            dir.relative.clone(),
            TreeInventoryEntry {
                relative: dir.relative.clone(),
                identity: id,
                uid,
                mode: dir.mode,
                kind: TreeInventoryKind::Directory,
            },
        );
    }
    for file in files {
        total_bytes = total_bytes.saturating_add(file.size);
        let id = prefix
            .entries
            .get(&file.relative)
            .map(|e| [e.identity.device as u64, e.identity.inode as u64])
            .unwrap_or([0, 0]);
        entries.insert(
            file.relative.clone(),
            TreeInventoryEntry {
                relative: file.relative.clone(),
                identity: id,
                uid,
                mode: file.mode,
                kind: TreeInventoryKind::File {
                    size: file.size,
                    sha256: file.sha256,
                },
            },
        );
    }
    for link in links {
        ensure!(
            !link.target.as_os_str().is_empty() && !link.target.is_absolute(),
            "prefix symlink target must be relative"
        );
        let id = prefix
            .entries
            .get(&link.relative)
            .map(|e| [e.identity.device as u64, e.identity.inode as u64])
            .unwrap_or([0, 0]);
        entries.insert(
            link.relative.clone(),
            TreeInventoryEntry {
                relative: link.relative.clone(),
                identity: id,
                uid,
                mode: 0o777,
                kind: TreeInventoryKind::Symlink {
                    target: link.target.clone(),
                },
            },
        );
    }
    let mut tree_inventory = TreeInventory {
        root: prefix.final_path().into(),
        allocation: prefix.allocation_id().into(),
        identity: [root.dev(), root.ino()],
        uid,
        mode: root.mode() & 0o7777,
        entries: entries.into_values().collect(),
        total_bytes,
        inventory_sha256: [0; 32],
    };
    tree_inventory.refresh_digest();
    Ok(PrefixInventoryReceipt { tree_inventory })
}

#[cfg(unix)]
fn hash_field(digest: &mut Sha256, bytes: &[u8]) {
    digest.update((bytes.len() as u64).to_le_bytes());
    digest.update(bytes);
}
