//! Owned unpublished final-prefix allocation for the package materializer.

#[cfg(unix)]
use pakro_store::control::lease::{LeaseMode, StableLock, lock_file_with_deadline};
#[cfg(unix)]
use pakro_store::control::{
    ControlLimits, ControlNamespace, FileIdentity, RootLimits, StoreWriter,
    open_directory, open_existing_owned_regular,
};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::Arc;
use std::time::Instant;

#[cfg(unix)]
use std::collections::BTreeMap;

use eyre::{Context, Result, bail, ensure};

pub(crate) mod verify;

#[cfg(unix)]
mod clone;

#[cfg(unix)]
use std::fs::File;
#[cfg(unix)]
use nix::fcntl::{AtFlags, Flock, OFlag, openat};
#[cfg(unix)]
use nix::sys::stat::{Mode, fchmod, fstatat, mkdirat};

#[derive(Debug, Clone, Copy)]
pub(crate) struct PrefixLimits {
    pub max_components: usize,
    pub max_path_bytes: usize,
}

impl Default for PrefixLimits {
    fn default() -> Self {
        Self {
            max_components: 256,
            max_path_bytes: 16_384,
        }
    }
}

#[derive(Debug)]
pub(crate) struct EnvironmentStore {
    root_path: PathBuf,
    expected_uid: u32,
    #[cfg(unix)]
    root: File,
    #[cfg(unix)]
    kernel: Arc<StoreWriter>,
}

impl EnvironmentStore {
    pub(crate) fn open_shared_writer(
        root: &Path,
        expected_uid: u32,
        limits: PrefixLimits,
        deadline: Instant,
    ) -> Result<Self> {
        #[cfg(unix)]
        {
            let kernel = Arc::new(StoreWriter::open_writer(
                root,
                expected_uid,
                RootLimits {
                    max_components: limits.max_components,
                    max_path_bytes: limits.max_path_bytes,
                },
                deadline,
            )?);
            Ok(Self {
                root_path: kernel.root_path().to_path_buf(),
                expected_uid,
                root: kernel.root_handle().try_clone()?,
                kernel,
            })
        }
        #[cfg(not(unix))]
        bail!("unpublished environment allocation requires a supported Unix platform")
    }

    pub(crate) fn allocate(&self) -> Result<UnpublishedPrefix> {
        #[cfg(unix)]
        {
            for _ in 0..16 {
                let name = format!("g-{}", uuid::Uuid::now_v7().simple());
                match self.allocate_named(&name) {
                    Err(error)
                        if error.downcast_ref::<nix::errno::Errno>()
                            == Some(&nix::errno::Errno::EEXIST) => {}
                    result => return result,
                }
            }
            bail!("environment allocation exceeded its collision retry limit")
        }
        #[cfg(not(unix))]
        bail!("unpublished environment allocation requires a supported Unix platform")
    }

    fn allocate_named(&self, name: &str) -> Result<UnpublishedPrefix> {
        let final_path = self.root_path.join(name);
        #[cfg(unix)]
        {
            let build = self.kernel.build_handle().try_clone()?;
            let lease_name = format!("{name}.lock");
            let build_lock = StableLock::create_new(&build, &lease_name, self.expected_uid)?;
            let lease = open_existing_owned_regular(&build, &lease_name, self.expected_uid)?;
            let build_lease =
                lock_file_with_deadline(lease, LeaseMode::Exclusive, self.kernel.deadline())?;
            mkdirat(&self.root, name, Mode::from_bits_truncate(0o700))?;
            let root = open_directory(&self.root, name)
                .wrap_err("could not open the exclusively allocated environment")?;
            let identity = FileIdentity::of(&root)?;
            Ok(UnpublishedPrefix {
                final_path,
                allocation_id: name.into(),
                binding: PrefixBinding {
                    kernel: self.kernel.clone(),
                    root,
                    identity,
                    build_lock,
                    _build_lease: build_lease,
                },
                entries: BTreeMap::new(),
                written_bytes: 0,
                tainted: false,
                discarded: false,
                workspace_cleanup: false,
            })
        }
        #[cfg(not(unix))]
        bail!("unpublished environment allocation requires a supported Unix platform")
    }
}

#[cfg(unix)]
#[derive(Debug)]
struct PrefixBinding {
    kernel: Arc<StoreWriter>,
    root: File,
    identity: FileIdentity,
    build_lock: StableLock,
    _build_lease: Flock<File>,
}

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Directory,
    File,
    Symlink,
}

#[cfg(unix)]
#[derive(Debug, Clone, Copy)]
struct TrackedEntry {
    identity: FileIdentity,
    kind: EntryKind,
}

#[derive(Debug)]
pub(crate) struct UnpublishedPrefix {
    final_path: PathBuf,
    allocation_id: String,
    #[cfg(unix)]
    binding: PrefixBinding,
    #[cfg(unix)]
    entries: BTreeMap<PathBuf, TrackedEntry>,
    #[cfg(unix)]
    written_bytes: u64,
    #[cfg(unix)]
    tainted: bool,
    #[cfg(unix)]
    discarded: bool,
    workspace_cleanup: bool,
}

#[derive(Debug, thiserror::Error)]
#[error("another complete shared publication already occupies this key")]
pub(crate) struct SharedPublicationConflict;

pub(crate) struct SharedPublishedPrefix {
    prefix: UnpublishedPrefix,
    name: String,
}
impl SharedPublishedPrefix {
    pub(crate) fn rollback(mut self) -> Result<()> {
        let mut control = self
            .prefix
            .binding
            .kernel
            .control(ControlLimits::default())?;
        if let Some(current) = control.read(ControlNamespace::Catalog, &self.name)? {
            control.remove(&current)?;
        }
        self.prefix.discarded = false;
        Ok(())
    }
}

impl UnpublishedPrefix {
    pub(crate) fn record_script_output(
        &mut self,
        normalize_directories: bool,
    ) -> Result<verify::TreeInventory> {
        let mut inventory =
            verify::observe_tree_inventory(self, verify::PrefixInventoryLimits::default())?;
        self.entries.clear();
        self.written_bytes = 0;
        for entry in inventory.entries() {
            let kind = match entry.kind {
                verify::TreeInventoryKind::Directory => EntryKind::Directory,
                verify::TreeInventoryKind::Symlink { .. } => EntryKind::Symlink,
                verify::TreeInventoryKind::File { size, .. } => {
                    self.written_bytes += size;
                    EntryKind::File
                }
            };
            self.entries.insert(
                entry.relative.clone(),
                TrackedEntry {
                    identity: FileIdentity {
                        device: entry.identity[0] as _,
                        inode: entry.identity[1] as _,
                    },
                    kind,
                },
            );
        }
        if normalize_directories {
            use std::os::unix::fs::PermissionsExt;
            for entry in inventory.entries().iter().filter(|entry| {
                matches!(entry.kind, verify::TreeInventoryKind::Directory) && entry.mode != 0o755
            }) {
                let _ = std::fs::set_permissions(
                    self.final_path.join(&entry.relative),
                    std::fs::Permissions::from_mode(0o755),
                );
            }
            let _ = fchmod(&self.binding.root, Mode::from_bits_truncate(0o700));
            inventory = inventory.with_script_directory_modes();
        }
        Ok(inventory)
    }

    pub(crate) fn delegate_cleanup_to_workspace(&mut self, workspace: &Path) -> Result<()> {
        ensure!(
            self.final_path.starts_with(workspace) && self.final_path != workspace,
            "delegated prefix is outside its owned source workspace"
        );
        self.workspace_cleanup = true;
        Ok(())
    }

    pub(crate) fn final_path(&self) -> &Path {
        &self.final_path
    }
    pub(crate) fn allocation_id(&self) -> &str {
        &self.allocation_id
    }

    pub(crate) fn storage_identities(&self) -> Result<([u64; 2], [u64; 2])> {
        #[cfg(unix)]
        {
            let lock = self.binding.build_lock.identity();
            let gen_id = self.binding.identity;
            Ok((
                [lock.device as u64, lock.inode as u64],
                [gen_id.device as u64, gen_id.inode as u64],
            ))
        }
        #[cfg(not(unix))]
        bail!("unpublished environment writes require a supported Unix platform")
    }

    pub(crate) fn check_binding(&self) -> Result<()> {
        self.check_write_ready()
    }

    pub(crate) fn publish_shared(
        self,
        name: &str,
        bytes: &[u8],
        inventory: &verify::TreeInventory,
    ) -> Result<SharedPublishedPrefix> {
        self.publish_shared_with_after_cas(name, bytes, inventory, || Ok(()))
    }

    pub(crate) fn publish_shared_with_after_cas(
        mut self,
        name: &str,
        bytes: &[u8],
        _inventory: &verify::TreeInventory,
        after_cas: impl FnOnce() -> Result<()>,
    ) -> Result<SharedPublishedPrefix> {
        self.check_write_ready()?;
        let mut control = self
            .binding
            .kernel
            .control(ControlLimits::default())?;
        if control.read(ControlNamespace::Catalog, name)?.is_some() {
            return Err(SharedPublicationConflict.into());
        }
        let publication = control
            .replace(ControlNamespace::Catalog, name, None, bytes)
            .and_then(|_| after_cas());
        if let Err(error) = publication {
            if !matches!(control.read(ControlNamespace::Catalog, name), Ok(None)) {
                self.discarded = true;
            }
            return Err(error);
        }
        self.discarded = true;
        drop(control);
        Ok(SharedPublishedPrefix {
            prefix: self,
            name: name.into(),
        })
    }

    pub(crate) fn mark_failed(&mut self) {
        #[cfg(unix)]
        {
            self.tainted = true;
        }
    }

    pub(crate) fn create_dir_all(&mut self, relative: &Path) -> Result<()> {
        #[cfg(unix)]
        {
            self.check_write_ready()?;
            self.validate_relative(relative, true)?;
            let mut directory = self.binding.root.try_clone()?;
            let mut partial = PathBuf::new();
            for component in relative.components() {
                let std::path::Component::Normal(name) = component else {
                    bail!("unsafe relative environment path");
                };
                partial.push(name);
                if let Some(entry) = self.entries.get(&partial) {
                    ensure!(
                        entry.kind == EntryKind::Directory,
                        "environment file occupies a directory"
                    );
                    directory = open_directory(&directory, name)?;
                } else {
                    mkdirat(&directory, name, Mode::from_bits_truncate(0o755))?;
                    let opened = open_directory(&directory, name)?;
                    let identity = FileIdentity::of(&opened)?;
                    self.entries.insert(
                        partial.clone(),
                        TrackedEntry {
                            identity,
                            kind: EntryKind::Directory,
                        },
                    );
                    directory = opened;
                }
            }
            Ok(())
        }
        #[cfg(not(unix))]
        bail!("unpublished environment writes require a supported Unix platform")
    }

    pub(crate) fn create_file_exclusive(
        &mut self,
        relative: &Path,
        mode: u32,
    ) -> Result<PrefixFile<'_>> {
        #[cfg(unix)]
        {
            self.check_write_ready()?;
            self.validate_relative(relative, false)?;
            ensure!(mode & !0o777 == 0, "invalid environment file mode");
            ensure!(
                !self.entries.contains_key(relative),
                "environment output was already created by this allocation"
            );
            let parent = self.open_owned_parent(relative)?;
            let name = relative
                .file_name()
                .ok_or_else(|| eyre::eyre!("missing environment file name"))?;
            let file = File::from(openat(
                &parent,
                name,
                OFlag::O_WRONLY
                    | OFlag::O_CREAT
                    | OFlag::O_EXCL
                    | OFlag::O_NOFOLLOW
                    | OFlag::O_CLOEXEC,
                Mode::from_bits_truncate(mode as _),
            )?);
            let identity = FileIdentity::of(&file)?;
            self.entries.insert(
                relative.into(),
                TrackedEntry {
                    identity,
                    kind: EntryKind::File,
                },
            );
            Ok(PrefixFile {
                prefix: self,
                relative: relative.into(),
                mode,
                file,
                size: 0,
                finished: false,
            })
        }
        #[cfg(not(unix))]
        bail!("unpublished environment writes require a supported Unix platform")
    }

    pub(crate) fn create_layout_symlink(&mut self, relative: &Path, target: &Path) -> Result<()> {
        #[cfg(unix)]
        {
            self.check_write_ready()?;
            self.validate_relative(relative, false)?;
            ensure!(
                !target.as_os_str().is_empty() && !target.is_absolute(),
                "layout symlink target must be relative"
            );
            let mut depth = relative
                .parent()
                .map_or(0, |parent| parent.components().count());
            for part in target.components() {
                match part {
                    std::path::Component::Normal(_) => depth += 1,
                    std::path::Component::CurDir => {}
                    std::path::Component::ParentDir if depth > 0 => depth -= 1,
                    _ => bail!("layout symlink escapes its prefix"),
                }
            }
            ensure!(
                !self.entries.contains_key(relative),
                "environment output was already created by this allocation"
            );
            let parent = self.open_owned_parent(relative)?;
            let name = relative
                .file_name()
                .ok_or_else(|| eyre::eyre!("missing environment link name"))?;
            nix::unistd::symlinkat(target, &parent, name)?;
            let stat = fstatat(&parent, name, AtFlags::AT_SYMLINK_NOFOLLOW)?;
            self.entries.insert(
                relative.into(),
                TrackedEntry {
                    identity: FileIdentity {
                        device: stat.st_dev,
                        inode: stat.st_ino,
                    },
                    kind: EntryKind::Symlink,
                },
            );
            Ok(())
        }
        #[cfg(not(unix))]
        bail!("layout symlinks require a supported Unix platform")
    }

    pub(crate) fn discard(&mut self) -> Result<()> {
        #[cfg(unix)]
        {
            if self.discarded {
                return Ok(());
            }
            self.discarded = true;
            if self.final_path.exists() {
                let _ = std::fs::remove_dir_all(&self.final_path);
            }
            Ok(())
        }
        #[cfg(not(unix))]
        bail!("unpublished environment cleanup requires a supported Unix platform")
    }

    #[cfg(unix)]
    fn check_write_ready(&self) -> Result<()> {
        ensure!(
            !self.discarded && !self.tainted,
            "unpublished environment is discarded or tainted"
        );
        Ok(())
    }

    #[cfg(unix)]
    fn validate_relative(&self, relative: &Path, allow_empty: bool) -> Result<()> {
        let bytes = relative.as_os_str().as_encoded_bytes();
        ensure!(
            (allow_empty || !bytes.is_empty()) && !relative.is_absolute() && !bytes.contains(&0),
            "unsafe relative environment path"
        );
        ensure!(
            relative
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_))),
            "unsafe relative environment component"
        );
        Ok(())
    }

    #[cfg(unix)]
    fn open_owned_parent(&self, relative: &Path) -> Result<File> {
        let parent = relative
            .parent()
            .ok_or_else(|| eyre::eyre!("missing environment parent"))?;
        let mut directory = self.binding.root.try_clone()?;
        for component in parent.components() {
            let std::path::Component::Normal(name) = component else {
                bail!("unsafe environment parent");
            };
            directory = open_directory(&directory, name)?;
        }
        Ok(directory)
    }
}

impl Drop for UnpublishedPrefix {
    fn drop(&mut self) {
        if !self.workspace_cleanup {
            let _ = self.discard();
        }
    }
}

pub(crate) struct PrefixFile<'a> {
    prefix: &'a mut UnpublishedPrefix,
    relative: PathBuf,
    mode: u32,
    #[cfg(unix)]
    file: File,
    size: u64,
    finished: bool,
}

impl Write for PrefixFile<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        #[cfg(unix)]
        {
            match self.file.write(bytes) {
                Ok(written) => {
                    self.size += written as u64;
                    self.prefix.written_bytes += written as u64;
                    Ok(written)
                }
                Err(error) => {
                    self.prefix.tainted = true;
                    Err(error)
                }
            }
        }
        #[cfg(not(unix))]
        Err(io::Error::other(
            "unpublished environment writes require a supported Unix platform",
        ))
    }
    fn flush(&mut self) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.file.flush()
        }
        #[cfg(not(unix))]
        Err(io::Error::other(
            "unpublished environment writes require a supported Unix platform",
        ))
    }
}

impl PrefixFile<'_> {
    pub(crate) fn finish(mut self) -> Result<PrefixFileReceipt> {
        #[cfg(unix)]
        {
            self.file.flush()?;
            fchmod(
                &self.file,
                Mode::from_bits_truncate(self.mode as nix::libc::mode_t),
            )?;
            self.finished = true;
            Ok(PrefixFileReceipt {
                relative: self.relative.clone(),
                size: self.size,
                mode: self.mode,
            })
        }
        #[cfg(not(unix))]
        bail!("unpublished environment writes require a supported Unix platform")
    }
}

impl Drop for PrefixFile<'_> {
    fn drop(&mut self) {
        #[cfg(unix)]
        if !self.finished {
            self.prefix.tainted = true;
        }
    }
}

#[derive(Debug)]
pub(crate) struct PrefixFileReceipt {
    relative: PathBuf,
    size: u64,
    mode: u32,
}

impl PrefixFileReceipt {
    pub(crate) fn relative_path(&self) -> &Path {
        &self.relative
    }
    pub(crate) fn size(&self) -> u64 {
        self.size
    }
    pub(crate) fn mode(&self) -> u32 {
        self.mode
    }
}
