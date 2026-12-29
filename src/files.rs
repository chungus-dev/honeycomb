pub(crate) mod acl;
pub(crate) mod cache;
mod identity;
mod lease;
pub(crate) mod path;
mod stage;
pub(crate) mod walk;

use std::fs::{self, File};
use std::io;
use std::os::windows::io::OwnedHandle;
use std::path::{Path, PathBuf};

use honeycomb_core::SessionPaths;
use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

use crate::profile::{self, ProfileSid};
use acl::Permissions;
use lease::Lease;

pub(crate) struct Files {
    id: u128,
    lease: Option<Lease>,
    root: PathBuf,
    // Deny renames of the workspace while the lease is live.
    guards: Vec<File>,
    build: PathBuf,
    input: PathBuf,
    data: PathBuf,
}

impl Files {
    pub(crate) fn prepare(home: &Path) -> io::Result<(Self, ProfileSid)> {
        if !home.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let permissions = Permissions::current()?;
        let parent = path::directory(home.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        let directory = permissions.ensure_private(home)?;
        let (mut files, sid) = Self::prepare_in(&home.join("Sessions"), &permissions)?;
        files.guards.extend([parent, directory]);
        Ok((files, sid))
    }

    fn prepare_in(base: &Path, permissions: &Permissions) -> io::Result<(Self, ProfileSid)> {
        let directory = permissions.ensure_private(base)?;
        acl::require_persistent_acls(&directory)?;
        recover(base)?;
        let id = profile::new_id()?;
        let lease = Lease::create(base, id)?;
        let mut files = Self::from_lease(id, lease);
        files.guards.push(directory);
        permissions
            .create_private(&files.root)
            .map_err(|err| crate::cleanup::report(err, files.release()))?;
        let sid = profile::create(id).map_err(|err| {
            let rollback = fs::remove_dir(&files.root).and_then(|()| files.release());
            crate::cleanup::report(err, rollback)
        })?;
        permissions
            .layout(&files.build, &files.input, &files.data, &sid)
            .map_err(|err| crate::cleanup::report(err, files.cleanup()))?;
        Ok((files, sid))
    }

    fn from_lease(id: u128, lease: Lease) -> Self {
        let root = lease.root();
        Self {
            id,
            lease: Some(lease),
            guards: Vec::new(),
            build: root.join("build"),
            input: root.join("input"),
            data: root.join("data"),
            root,
        }
    }

    pub(crate) fn paths(&self) -> SessionPaths<'_> {
        SessionPaths {
            read_only_build: &self.build,
            read_only_input: &self.input,
            writable_session: &self.data,
        }
    }

    pub(crate) fn bind(&mut self, process: &OwnedHandle) -> io::Result<()> {
        let lease = self.lease.as_mut().ok_or(io::ErrorKind::NotFound)?;
        lease.bind(process)
    }

    fn release(&mut self) -> io::Result<()> {
        if let Some(lease) = &self.lease {
            lease.remove()?;
        }
        self.lease = None;
        self.guards.clear();
        Ok(())
    }

    pub(crate) const fn has_lease(&self) -> bool {
        self.lease.is_some()
    }

    pub(crate) fn cleanup(&mut self) -> io::Result<()> {
        if !self.has_lease() {
            return Ok(());
        }
        match Permissions::current()?.open_private(&self.root) {
            Ok(root) => {
                drop(root);
                fs::remove_dir_all(&self.root)?;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => (),
            Err(err) => return Err(err),
        }
        profile::delete(self.id)?;
        self.release()
    }
}

fn recover(base: &Path) -> io::Result<()> {
    for entry in fs::read_dir(base)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let Some((id, lease)) = Lease::abandoned(entry.path())? else {
            continue;
        };
        // A scanner may still hold a file open. Retry this lease on the next pass.
        if let Err(err) = Files::from_lease(id, lease).cleanup()
            && err.raw_os_error() != Some(ERROR_SHARING_VIOLATION.cast_signed())
        {
            return Err(err);
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/files/mod.rs"]
mod tests;
