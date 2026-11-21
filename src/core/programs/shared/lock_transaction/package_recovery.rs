//! Resume one original P2 package-preparation record using its real owners.
use super::*;
use crate::libraries::package::{lease, manifest};
use crate::packages::python_environment::prefix::verify::{
    InventoryRoot, PrefixInventoryLimits, observe_tree_inventory,
};
use pakro_store::control::lease::{LeaseMode, ObjectLease, StableLock};
use pakro_store::control::{
    FileIdentity, ensure_entry_identity, open_directory, open_trusted_store_with_deadline,
    validate_owned_directory,
};
use std::{collections::BTreeSet, fs::File};

struct OriginalPackage<'a> {
    context: &'a OperationContext,
    store: &'a File,
    leases: &'a File,
    build: &'a File,
    root: File,
    path: PathBuf,
    manifest: &'a manifest::PackageManifest,
    namespace: &'a PreparingPackages,
    lock: StableLock,
    held: ObjectLease,
}
impl InventoryRoot for OriginalPackage<'_> {
    fn root_file(&self) -> &File {
        &self.root
    }
    fn root_path(&self) -> &Path {
        &self.path
    }
    fn allocation_id(&self) -> &str {
        &self.manifest.storage.allocation
    }
    fn expected_uid(&self) -> u32 {
        lease::uid()
    }
    fn check_binding(&self) -> Result<()> {
        self.context.checkpoint()?;
        let current = open_trusted_store_with_deadline(
            &manifest::store_path(self.context),
            lease::uid(),
            false,
            self.context.policy().deadline,
        )?;
        ensure!(
            lease::pair(&current)? == self.namespace.store
                && lease::pair(self.store)? == self.namespace.store
                && lease::pair(self.leases)? == self.namespace.leases
                && lease::pair(self.build)? == self.namespace.build,
            "PendingRecovery: package store or lock namespace changed"
        );
        for directory in [self.leases, self.build, &self.root] {
            validate_owned_directory(directory, lease::uid())?;
        }
        ensure_entry_identity(self.store, ".leases", FileIdentity::of(self.leases)?)?;
        ensure_entry_identity(self.leases, "build", FileIdentity::of(self.build)?)?;
        self.lock.check_location(
            self.build,
            &format!("{}.lock", self.manifest.storage.allocation),
        )?;
        self.held.check_binding()?;
        ensure!(
            self.held.mode() == LeaseMode::Exclusive
                && self.held.identity() == self.lock.identity(),
            "PendingRecovery: package recovery lacks original exclusive protection"
        );
        ensure_entry_identity(
            self.store,
            &self.manifest.storage.allocation,
            lease::identity(self.manifest.storage.root_identity),
        )?;
        ensure!(
            lease::pair(&self.root)? == self.manifest.storage.root_identity,
            "PendingRecovery: package allocation changed"
        );
        Ok(())
    }
}

/// Validate every original member before making any additional member Ready.
/// The project lock remains held by the caller throughout this operation.
pub(super) fn resume(context: &OperationContext, journal: &Journal) -> Result<()> {
    let group = journal
        .preparing_packages
        .as_ref()
        .context("package preparation is missing")?;
    let package_path = manifest::store_path(context);
    let store = open_trusted_store_with_deadline(
        &package_path,
        lease::uid(),
        false,
        context.policy().deadline,
    )?;
    let leases = open_directory(&store, ".leases")?;
    let build = open_directory(&leases, "build")?;
    ensure!(
        lease::pair(&store)? == group.store
            && lease::pair(&leases)? == group.leases
            && lease::pair(&build)? == group.build,
        "PendingRecovery: package store identity changed"
    );
    let member_keys = group
        .members
        .iter()
        .map(|item| item.key())
        .collect::<BTreeSet<_>>();
    let external = group
        .members
        .iter()
        .flat_map(|item| item.facts.dependencies.iter().copied())
        .chain(group.language.iter().flat_map(|language| language.dependencies().iter().copied()))
        .filter(|key| !member_keys.contains(key))
        .collect::<BTreeSet<_>>();
    let mut held_dependencies = Vec::new();
    for key in external {
        let dependency = lease::acquire_package(context, key)?
            .context("PendingRecovery: external package dependency is missing")?;
        dependency.check_binding()?;
        held_dependencies.push(dependency);
    }
    let languages = group
        .members
        .iter()
        .filter_map(|item| item.language)
        .filter(|key| group.language.as_ref().is_none_or(|language| language.key() != *key))
        .collect::<BTreeSet<_>>();
    let mut held_languages = Vec::new();
    if !languages.is_empty() {
        let repository =
            crate::libraries::language::repository::LanguageRepository::open_readonly(context)?;
        let available = repository.enumerate_published().map_err(|error| {
            eyre::eyre!("PendingRecovery: language enumeration failed: {error:?}")
        })?;
        for key in languages {
            let language = available
                .iter()
                .find(|item| item.key().fingerprint() == key)
                .context("PendingRecovery: required Python is missing")?;
            let held = repository
                .acquire_by_key(&language.key())?
                .context("PendingRecovery: required Python is not Ready")?;
            held.check_binding()?;
            held_languages.push(held);
        }
    }
    loop {
        // Acquire winners before taking any original allocation EX. An equal key
        // can have been published by a different project into another allocation.
        let mut ready = std::collections::BTreeMap::new();
        for member in &group.members {
            if let Some(held) = lease::acquire_package(context, member.key())? {
                let winner = held.manifest();
                ensure!(winner.facts == member.facts && winner.language == member.language
                    && winner.target == member.target && winner.filename == member.filename,
                    "PendingRecovery: Ready package differs from prepared package facts");
                if winner.storage.allocation == member.storage.allocation {
                    ensure!(serde_json::to_vec(winner)? == serde_json::to_vec(member)?,
                        "PendingRecovery: original Ready package storage changed");
                }
                ready.insert(member.key(), held);
            }
        }
        let ready_language = group.language.as_ref().map(|record| record.acquire_ready(context)).transpose()?.flatten();
        let prepared_language = if ready_language.is_none() {
            group.language.as_ref().map(|record|
                crate::libraries::language::publication::VerifiedLanguage::reopen_prepared(context, record)
            ).transpose()?
        } else { None };
        let mut ordered = group.members.iter().collect::<Vec<_>>();
        ordered.sort_by_key(|item| item.key());
        let mut owners = Vec::new();
        for member in ordered {
            let winner = ready.get(&member.key());
            if winner.is_some_and(|winner| winner.manifest().storage.allocation == member.storage.allocation) {
                continue;
            }
            let lock = StableLock::open_existing(&build, &format!("{}.lock", member.storage.allocation),
                lease::uid(), lease::identity(member.storage.lock))?;
            let held = lock.acquire(LeaseMode::Exclusive, context.policy().deadline)?;
            let root = match open_directory(&store, member.storage.allocation.as_str()) {
                Ok(root) => root,
                Err(error) if winner.is_some() && error.downcast_ref::<nix::errno::Errno>() == Some(&nix::errno::Errno::ENOENT) => continue,
                Err(error) => return Err(error),
            };
            let owner = OriginalPackage {
                context, store: &store, leases: &leases, build: &build, root,
                path: package_path.join(&member.storage.allocation), manifest: member,
                namespace: group, lock, held,
            };
            owner.check_binding()?;
            if winner.is_some() {
                let actual = crate::packages::python_environment::prefix::verify::observe_inventory_for_removal(
                    &owner, PrefixInventoryLimits::default())?;
                let expected = member.storage.inventory.entries().iter()
                    .map(|entry| (entry.relative.as_path(), entry)).collect::<std::collections::BTreeMap<_, _>>();
                ensure!(actual.same_root_binding(&member.storage.inventory)
                    && actual.entries().iter().all(|entry| expected.get(entry.relative.as_path()) == Some(&entry)),
                    "PendingRecovery: unused original package contains changed or unknown content: {}", owner.path.display());
                owners.push((owner, Some(actual)));
            } else {
                ensure!(observe_tree_inventory(&owner, PrefixInventoryLimits::default())? == member.storage.inventory,
                    "PendingRecovery: original package inventory changed");
                lease::validate_package_facts(&owner.root, member)?;
                owners.push((owner, None));
            }
        }
        let writer = StoreWriter::open_existing(&package_path, lease::uid(), RootLimits::default(), context.policy().deadline)?;
        ensure!(lease::pair(writer.root_handle())? == group.store, "PendingRecovery: package writer store changed");
        if owners.iter().all(|(_, remaining)| remaining.is_some()) && prepared_language.is_none() {
            // All selected objects have real Ready SH. Only redundant original
            // allocations are removed, using their own EX and original entries.
            for (owner, remaining) in &owners {
                for entry in remaining.as_ref().expect("redundant original").entries().iter().rev() {
                    owner.check_binding()?;
                    let mut parent = owner.root.try_clone()?;
                    for part in entry.relative.parent().expect("inventory path has a parent").components() {
                        parent = open_directory(&parent, part.as_os_str())?;
                    }
                    ensure_entry_identity(&parent, entry.relative.file_name().expect("inventory leaf").to_str().context("inventory path is not UTF-8")?,
                        lease::identity(entry.identity))?;
                    nix::unistd::unlinkat(&parent, entry.relative.file_name().expect("inventory leaf"),
                        if matches!(entry.kind, crate::packages::python_environment::prefix::verify::TreeInventoryKind::Directory) {
                            nix::unistd::UnlinkatFlags::RemoveDir
                        } else { nix::unistd::UnlinkatFlags::NoRemoveDir })?;
                }
                owner.check_binding()?;
                nix::unistd::unlinkat(&store, owner.manifest.storage.allocation.as_str(), nix::unistd::UnlinkatFlags::RemoveDir)?;
            }
            store.sync_all()?;
            for dependency in &held_dependencies { dependency.check_binding()?; }
            for language in &held_languages { language.check_binding()?; }
            return Ok(());
        }
        for (owner, remaining) in &owners {
            if remaining.is_none() {
                crate::packages::python_environment::prefix::sync_shared_inventory(owner, &owner.manifest.storage.inventory)?;
            }
        }
        store.sync_all()?;
        for (owner, remaining) in &owners {
            if remaining.is_some() { continue; }
            let mut control = writer.control(ControlLimits::default())?;
            let name = manifest::package_name(&owner.manifest.key());
            if control.read(ControlNamespace::Catalog, &name)?.is_some() { continue; }
            ensure!(control.read(ControlNamespace::Journals, &format!("deleting-{name}"))?.is_none(),
                "PendingRecovery: prepared package has an unfinished deletion; run pakro prune before installing again");
            control.replace(ControlNamespace::Catalog, &name, None, &serde_json::to_vec(owner.manifest)?)?;
        }
        let published_language = prepared_language.map(|language|
            crate::libraries::language::publication::publish_language_owned(language, || Ok(()))
        ).transpose()?;
        drop(published_language);
        drop(owners);
        // Re-enter only after releasing every original EX; acquiring the newly
        // Ready objects also validates any winner that arrived during publication.
    }
}
