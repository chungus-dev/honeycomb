mod policy;
mod stream;

#[cfg(windows)]
mod export;
#[cfg(windows)]
pub use export::OutputReport;
pub use policy::{OutputPolicy, OutputRule};
pub(crate) use stream::Deadline;

use std::io::{self, Read};
use std::path::Path;

pub(crate) fn collect<R: Read>(
    names: &[&Path],
    mut remaining: usize,
    mut open: impl FnMut(&Path) -> io::Result<(R, u64)>,
) -> io::Result<Vec<Vec<u8>>> {
    let mut files = Vec::with_capacity(names.len());
    for name in names {
        let (mut file, len) = open(name)?;
        let len = usize::try_from(len).map_err(|_| io::ErrorKind::FileTooLarge)?;
        remaining = remaining
            .checked_sub(len)
            .ok_or(io::ErrorKind::FileTooLarge)?;

        let mut bytes = Vec::new();
        bytes.try_reserve_exact(len).map_err(io::Error::other)?;
        bytes.resize(len, 0);
        file.read_exact(&mut bytes)?;
        if file.read(&mut [0])? != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        files.push(bytes);
    }
    Ok(files)
}

#[cfg(test)]
#[path = "../tests/unit/output.rs"]
mod tests;
