use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io;

use crate::Blob;

/// Snapshot of the application cache index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheUsage {
    /// Sum of indexed object sizes.
    pub used_bytes: u64,
    /// Configured cache capacity.
    pub limit_bytes: u64,
    /// Number of distinct cached objects.
    pub objects: usize,
}

pub(crate) struct CacheIndex {
    sizes: BTreeMap<[u8; 32], u64>,
    used: u64,
    limit: u64,
}

impl CacheIndex {
    pub(crate) fn new(limit: u64) -> Self {
        Self {
            sizes: BTreeMap::new(),
            used: 0,
            limit,
        }
    }

    pub(crate) fn scan(&mut self, name: &OsStr, bytes: u64) -> io::Result<()> {
        let name = name.to_str().ok_or(io::ErrorKind::InvalidData)?;
        let mut sha256 = [0; 32];
        if name.len() != sha256.len() * 2
            || !name.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        for (i, byte) in sha256.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&name[2 * i..2 * i + 2], 16)
                .map_err(|_| io::ErrorKind::InvalidData)?;
        }
        // A lower limit must still allow the host to remove old objects.
        let total = self
            .used
            .checked_add(bytes)
            .ok_or(io::ErrorKind::StorageFull)?;
        if self.contains(&sha256) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.sizes.insert(sha256, bytes);
        self.used = total;
        Ok(())
    }

    pub(crate) fn usage(&self) -> CacheUsage {
        CacheUsage {
            used_bytes: self.used,
            limit_bytes: self.limit,
            objects: self.sizes.len(),
        }
    }

    pub(crate) fn objects(&self) -> impl ExactSizeIterator<Item = Blob> + '_ {
        self.sizes
            .iter()
            .map(|(&sha256, &bytes)| Blob { sha256, bytes })
    }

    pub(crate) fn contains(&self, digest: &[u8; 32]) -> bool {
        self.sizes.contains_key(digest)
    }

    pub(crate) fn check_object(&self, blob: Blob) -> io::Result<()> {
        if self.sizes.get(&blob.sha256) != Some(&blob.bytes) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    pub(crate) fn check_capacity(&self, bytes: u64) -> io::Result<()> {
        if self
            .limit
            .checked_sub(self.used)
            .is_none_or(|left| bytes > left)
        {
            return Err(io::ErrorKind::StorageFull.into());
        }
        Ok(())
    }

    pub(crate) fn publish(
        &mut self,
        blob: Blob,
        write: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        if self.contains(&blob.sha256) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        self.check_capacity(blob.bytes)?;
        write()?;
        self.sizes.insert(blob.sha256, blob.bytes);
        self.used += blob.bytes;
        Ok(())
    }

    pub(crate) fn forget(&mut self, digest: &[u8; 32]) {
        if let Some(bytes) = self.sizes.remove(digest) {
            self.used -= bytes;
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/cache_index.rs"]
mod tests;
