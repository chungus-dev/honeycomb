use std::collections::BTreeMap;
use std::io;

/// The host obtains both values from its trusted manifest.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Blob {
    /// Expected SHA-256 digest of the complete object.
    pub sha256: [u8; 32],
    /// Exact length of this object in bytes.
    pub bytes: u64,
}

pub(crate) fn unique(
    expected: &[Blob],
    max_entries: u32,
    mut remaining: u64,
) -> io::Result<impl Iterator<Item = Blob>> {
    if expected.is_empty() || expected.len() > max_entries as usize {
        return Err(io::ErrorKind::InvalidInput.into());
    }

    // Every occurrence costs unpack space. The cache stores each digest once.
    let mut sizes = BTreeMap::new();
    for &Blob { sha256, bytes } in expected {
        remaining = remaining
            .checked_sub(bytes)
            .ok_or(io::ErrorKind::FileTooLarge)?;
        if sizes
            .insert(sha256, bytes)
            .is_some_and(|prior| prior != bytes)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    Ok(sizes
        .into_iter()
        .map(|(sha256, bytes)| Blob { sha256, bytes }))
}

#[cfg(test)]
#[path = "../tests/unit/manifest.rs"]
mod tests;
