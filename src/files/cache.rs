use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use honeycomb_core::{FileArea, StagedFile};
use sha2::{Digest, Sha256};

use super::{
    acl::{self, Permissions},
    path,
};
use crate::{Blob, cache_index::CacheIndex};

impl Blob {
    fn name(self) -> String {
        let hash: sha2::digest::Output<Sha256> = self.sha256.into();
        format!("{hash:x}")
    }

    fn verify(self, file: &mut File) -> io::Result<()> {
        if file.metadata()?.len() != self.bytes {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut digest = Sha256::new();
        if io::copy(&mut file.take(self.bytes), &mut digest)? != self.bytes
            || digest.finalize().as_slice() != self.sha256
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }
}

/// Keeps a verified object open without sharing write or delete access.
#[derive(Clone)]
pub struct CachedBlob {
    path: PathBuf,
    _guard: Arc<File>,
}

impl CachedBlob {
    /// Stage only as read-only input. The host chooses the relative name.
    #[must_use]
    pub fn input<'a>(&'a self, destination: &'a Path) -> StagedFile<'a> {
        StagedFile {
            source: &self.path,
            destination,
            area: FileArea::Input,
        }
    }
}

pub(crate) struct Cache {
    root: PathBuf,
    disk: crate::disk::Limits,
    _guards: [File; 4],
    pub(crate) index: CacheIndex,
}

impl Cache {
    pub(crate) fn open(home: &Path, limit: u64, disk: crate::disk::Limits) -> io::Result<Self> {
        let permissions = Permissions::current()?;
        let parent = path::directory(home.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        let base = permissions.ensure_private(home)?;
        let root = home.join("Objects");
        let directory = permissions.ensure_private(&root)?;
        acl::require_persistent_acls(&directory)?;
        let lock = home.join("objects.lock");
        match File::create_new(&lock) {
            Ok(_) => (),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => (),
            Err(err) => return Err(err),
        }
        let lock = path::lease(&lock)?;
        path::require_single_link(&lock)?;
        if let Err(err) = fs::remove_file(root.join("partial"))
            && err.kind() != io::ErrorKind::NotFound
        {
            return Err(err);
        }
        let mut index = CacheIndex::new(limit);
        for entry in fs::read_dir(&root)? {
            let item = entry?;
            if !item.file_type()?.is_file() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            index.scan(&item.file_name(), item.metadata()?.len())?;
        }
        Ok(Self {
            root,
            disk,
            _guards: [lock, directory, base, parent],
            index,
        })
    }

    fn open_object(
        &mut self,
        blob: Blob,
        open: fn(&Path) -> io::Result<File>,
    ) -> io::Result<Option<(PathBuf, File)>> {
        let path = self.root.join(blob.name());
        match open(&path) {
            Ok(file) => Ok(Some((path, file))),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                self.index.forget(&blob.sha256);
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }

    pub(crate) fn lookup(&mut self, blob: Blob) -> io::Result<Option<CachedBlob>> {
        let Some((path, mut file)) = self.open_object(blob, path::source)? else {
            return Ok(None);
        };
        self.index.check_object(blob)?;
        blob.verify(&mut file)?;
        Ok(Some(CachedBlob {
            path,
            _guard: Arc::new(file),
        }))
    }

    pub(crate) fn check_capacity(&self, bytes: u64) -> io::Result<()> {
        self.index.check_capacity(bytes)
    }

    pub(crate) fn import_batch(
        &mut self,
        root: &Path,
        missing: &[Blob],
        objects: &mut BTreeMap<[u8; 32], CachedBlob>,
    ) -> io::Result<()> {
        // Check the entire worker output before publishing any manifest member.
        let mut sources = Vec::with_capacity(missing.len());
        for &blob in missing {
            let mut file = path::source(&root.join(blob.name()))?;
            blob.verify(&mut file)?;
            sources.push((blob, file));
        }
        for (blob, mut source) in sources {
            source.rewind()?;
            objects.insert(blob.sha256, self.copy(&source, blob)?);
        }
        Ok(())
    }

    pub(crate) fn publish(&mut self, source: &Path, blob: Blob) -> io::Result<CachedBlob> {
        self.copy(&path::source(source)?, blob)
    }

    fn copy(&mut self, input: &File, blob: Blob) -> io::Result<CachedBlob> {
        self.index
            .publish(blob, || write_object(&self.root, input, blob, self.disk))?;
        self.lookup(blob)?
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    pub(crate) fn prune(&mut self, keep: &[Blob]) -> io::Result<usize> {
        use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

        let keep: std::collections::BTreeSet<_> = keep.iter().map(|blob| blob.sha256).collect();
        let candidates: Vec<_> = self
            .index
            .objects()
            .filter(|blob| !keep.contains(&blob.sha256))
            .collect();
        let mut removed = 0;
        for blob in candidates {
            match self.remove(blob) {
                Ok(()) => removed += 1,
                Err(err) if err.raw_os_error() == Some(ERROR_SHARING_VIOLATION.cast_signed()) => (),
                Err(err) if err.kind() == io::ErrorKind::NotFound => (),
                Err(err) => return Err(err),
            }
        }
        Ok(removed)
    }

    pub(crate) fn remove(&mut self, blob: Blob) -> io::Result<()> {
        if !self.index.contains(&blob.sha256) {
            return Err(io::ErrorKind::NotFound.into());
        }
        let (_, file) = self
            .open_object(blob, path::lease)?
            .ok_or(io::ErrorKind::NotFound)?;
        path::require_single_link(&file)?;
        path::unlink(&file)?;
        self.index.forget(&blob.sha256);
        Ok(())
    }
}

fn write_object(
    root: &Path,
    input: &File,
    blob: Blob,
    disk: crate::disk::Limits,
) -> io::Result<()> {
    if input.metadata()?.len() != blob.bytes {
        return Err(io::ErrorKind::InvalidData.into());
    }
    disk.check_space(root, blob.bytes)?;
    let partial = root.join("partial");
    let mut out = File::create_new(&partial)?;
    let publish = || -> io::Result<()> {
        disk.copy(root, input, &mut out, blob.bytes)?;
        out.sync_all()?;
        disk.check_space(root, 0)?;
        drop(out);
        blob.verify(&mut path::source(&partial)?)?;
        fs::rename(&partial, root.join(blob.name()))
    };
    publish().map_err(|e| crate::cleanup::report(e, fs::remove_file(&partial)))
}

#[cfg(test)]
#[path = "../../tests/unit/files/cache.rs"]
mod tests;
