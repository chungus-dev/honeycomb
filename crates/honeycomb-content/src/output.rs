use std::fs::{self, File};
use std::io;
use std::path::Path;

pub(super) fn write_new(path: &Path, write: impl FnOnce(File) -> io::Result<()>) -> io::Result<()> {
    let file = File::create_new(path)?;
    write(file).map_err(|cause| match fs::remove_file(path) {
        Err(cleanup) if cleanup.kind() != io::ErrorKind::NotFound => io::Error::new(
            cause.kind(),
            format!("{cause} (cleanup also failed with {cleanup})"),
        ),
        _ => cause,
    })
}

#[cfg(test)]
#[path = "../tests/unit/output.rs"]
mod tests;
