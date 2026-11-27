//! Independent owned file projections without double-hashing.
use super::verify::PrefixExpectedFile;
use super::*;
use eyre::ContextCompat;
use std::os::unix::fs::FileExt;

impl UnpublishedPrefix {
    pub(crate) fn clone_file_exclusive(
        &mut self,
        source: &File,
        expected: &PrefixExpectedFile,
    ) -> Result<PrefixFileReceipt> {
        #[cfg(not(target_os = "macos"))]
        {
            self.copy_file_exclusive(source, expected)
        }
        #[cfg(target_os = "macos")]
        {
            use std::os::fd::AsRawFd;
            use std::os::unix::ffi::OsStrExt;
            self.validate_relative(&expected.relative, false)?;
            ensure!(expected.mode & !0o777 == 0, "invalid clone output mode");
            ensure!(
                !self.entries.contains_key(&expected.relative),
                "clone output already exists"
            );
            let parent = self.open_owned_parent(&expected.relative)?;
            let name = expected
                .relative
                .file_name()
                .context("missing clone output name")?;
            let name_c = std::ffi::CString::new(name.as_bytes())?;
            let rc = unsafe {
                nix::libc::fclonefileat(
                    source.as_raw_fd(),
                    parent.as_raw_fd(),
                    name_c.as_ptr(),
                    0x0001 | 0x0002,
                )
            };
            if rc != 0 {
                return self.copy_file_exclusive(source, expected);
            }
            let file = File::from(openat(
                &parent,
                name,
                OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK,
                Mode::empty(),
            )?);
            let identity = FileIdentity::of(&file)?;
            fchmod(&file, Mode::from_bits_truncate(expected.mode as _))?;
            self.entries.insert(
                expected.relative.clone(),
                TrackedEntry {
                    identity,
                    kind: EntryKind::File,
                },
            );
            self.written_bytes = self.written_bytes.saturating_add(expected.size);
            Ok(PrefixFileReceipt {
                relative: expected.relative.clone(),
                size: expected.size,
                mode: expected.mode,
            })
        }
    }

    pub(crate) fn copy_file_exclusive(
        &mut self,
        source: &File,
        expected: &PrefixExpectedFile,
    ) -> Result<PrefixFileReceipt> {
        let mut output = self.create_file_exclusive(&expected.relative, expected.mode)?;
        let mut offset = 0u64;
        let mut buffer = [0u8; 64 * 1024];
        while offset < expected.size {
            let count = usize::try_from((expected.size - offset).min(buffer.len() as u64))?;
            let read = source.read_at(&mut buffer[..count], offset)?;
            ensure!(read != 0, "projection source ended early");
            output.write_all(&buffer[..read])?;
            offset += read as u64;
        }
        output.finish()
    }

    pub(crate) fn try_reflink_file_exclusive(
        &mut self,
        source: &File,
        expected: &PrefixExpectedFile,
    ) -> Result<Option<PrefixFileReceipt>> {
        #[cfg(all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        {
            use std::os::fd::AsRawFd;
            let mut output = self.create_file_exclusive(&expected.relative, expected.mode)?;
            let rc = unsafe {
                nix::libc::ioctl(output.file.as_raw_fd(), 0x4004_9409 as _, source.as_raw_fd())
            };
            if rc != 0 {
                let err = io::Error::last_os_error();
                if matches!(
                    err.raw_os_error(),
                    Some(nix::libc::EOPNOTSUPP)
                        | Some(nix::libc::ENOTTY)
                        | Some(nix::libc::EXDEV)
                        | Some(nix::libc::ENOSYS)
                ) {
                    return Ok(None);
                }
                return Err(err.into());
            }
            output.size = expected.size;
            output.prefix.written_bytes =
                output.prefix.written_bytes.saturating_add(expected.size);
            Ok(Some(output.finish()?))
        }
        #[cfg(not(all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )))]
        {
            let _ = (source, expected);
            Ok(None)
        }
    }
}
