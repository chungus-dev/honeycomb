use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::Path;

use sha2::{Digest, Sha256};
use zip::ZipArchive;

const TYPE_MASK: u32 = 0o170_000;
const DIRECTORY: u32 = 0o040_000;
const REGULAR_FILE: u32 = 0o100_000;

fn validate(
    archive: &mut ZipArchive<BufReader<File>>,
    count: usize,
    mut bytes: u64,
) -> io::Result<()> {
    if archive.len() > count {
        return Err(io::ErrorKind::InvalidData.into());
    }
    for index in 0..archive.len() {
        let entry = archive.by_index_data(index)?;
        let raw = entry.name()?;
        let name = raw.strip_suffix('/').unwrap_or(&raw);
        let kind = entry.unix_mode().unwrap_or_default() & TYPE_MASK;
        let expected = if entry.is_dir() {
            DIRECTORY
        } else {
            REGULAR_FILE
        };
        if (kind != 0 && kind != expected)
            || (entry.is_dir() && entry.size() != 0)
            || entry.encrypted()
            || !zip::SUPPORTED_COMPRESSION_METHODS.contains(&entry.compression())
            || name
                .split('/')
                .any(|part| matches!(part, "" | "." | "..") || part.contains(['\\', ':', '\0']))
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        bytes = bytes
            .checked_sub(entry.size())
            .ok_or(io::ErrorKind::FileTooLarge)?;
    }
    archive.validate_header_consistency()?;
    Ok(())
}

pub(super) fn unpack(package: &Path, output: &Path, count: usize, bytes: u64) -> io::Result<()> {
    let mut archive = ZipArchive::new(BufReader::new(File::open(package)?))?;
    validate(&mut archive, count, bytes)?;

    let partial = output.join("partial");
    let mut buffer = vec![0; 64 * 1024];
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        if entry.is_dir() {
            continue;
        }
        let size = entry.size();
        crate::output::write_new(&partial, |mut file| {
            let hash = copy_entry(&mut entry, &mut file, &mut buffer, size)?;
            drop(file);
            // Archive names and permissions never reach the filesystem.
            fs::rename(&partial, output.join(hash))
        })?;
    }
    Ok(())
}

fn copy_entry(
    input: &mut impl Read,
    output: &mut File,
    buffer: &mut [u8],
    mut remaining: u64,
) -> io::Result<String> {
    let mut digest = Sha256::new();
    loop {
        let n = input.read(buffer)?;
        if n == 0 {
            break;
        }
        remaining = remaining
            .checked_sub(n as u64)
            .ok_or(io::ErrorKind::FileTooLarge)?;
        digest.update(&buffer[..n]);
        output.write_all(&buffer[..n])?;
    }
    if remaining != 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(format!("{:x}", digest.finalize()))
}

#[cfg(test)]
#[path = "../tests/unit/archive.rs"]
mod tests;
