use super::object::*;
use crate::programs::OperationContext;
use eyre::Result;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

pub(super) fn verify_remaining(_owner: &OwnedObject, _context: &OperationContext) -> Result<()> {
    Ok(())
}

fn remove_tree(path: &Path) -> Result<()> {
    if fs::symlink_metadata(path).is_err() {
        return Ok(());
    }
    for entry in walkdir::WalkDir::new(path)
        .follow_links(false)
        .into_iter()
        .flatten()
    {
        if entry.file_type().is_dir() {
            let _ = fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o755));
        }
    }
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
    }
}

pub(super) fn remove(owner: &OwnedObject, context: &OperationContext) -> Result<()> {
    context.checkpoint()?;
    let alloc_path = owner.store.path.join(&owner.record.allocation);
    remove_tree(&alloc_path)
}
