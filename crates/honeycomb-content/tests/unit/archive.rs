use std::path::PathBuf;

use super::*;
use zip::{ZipWriter, write::SimpleFileOptions};

fn setup(root: &Path) -> io::Result<(PathBuf, PathBuf, ZipWriter<File>)> {
    let package = root.join("package");
    let output = root.join("out");
    fs::create_dir(&output)?;
    let writer = ZipWriter::new(File::create_new(&package)?);
    Ok((package, output, writer))
}

#[test]
fn only_digest_names_are_published_within_both_limits() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let (package, output, mut zip) = setup(dir.path())?;
    zip.add_directory("nested/", SimpleFileOptions::default())?;
    for name in ["nested/data", "alias"] {
        zip.start_file(name, SimpleFileOptions::default())?;
        zip.write_all(b"payload")?;
    }
    zip.finish()?;
    assert!(unpack(&package, &output, 2, 14).is_err());
    assert!(unpack(&package, &output, 3, 13).is_err());
    assert!(fs::read_dir(&output)?.next().is_none());
    unpack(&package, &output, 3, 14)?;
    assert_eq!(fs::read_dir(&output)?.count(), 1);
    let digest = Sha256::digest(b"payload");
    assert_eq!(fs::read(output.join(format!("{digest:x}")))?, b"payload");
    Ok(())
}

#[test]
fn late_symlink_rejects_the_archive_before_writing() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let (package, output, mut zip) = setup(dir.path())?;
    zip.start_file("file", SimpleFileOptions::default())?;
    zip.write_all(b"payload")?;
    zip.add_symlink("alias", "file", SimpleFileOptions::default())?;
    zip.finish()?;
    assert!(unpack(&package, &output, 2, 64).is_err());
    assert!(fs::read_dir(&output)?.next().is_none());
    Ok(())
}

#[test]
fn ambiguous_entries_are_rejected_before_writing() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let (package, output, mut zip) = setup(dir.path())?;
    for name in ["first", "other"] {
        zip.start_file(name, SimpleFileOptions::default())?;
        zip.write_all(b"payload")?;
    }
    zip.finish()?;

    // Change the local name first, then make both directory entries identical.
    let mut data = fs::read(&package)?;
    for _ in 0..2 {
        let offset = data
            .windows(5)
            .position(|w| w == b"other")
            .ok_or(io::ErrorKind::InvalidData)?;
        data[offset..offset + 5].copy_from_slice(b"first");
        fs::write(&package, &data)?;
        assert!(unpack(&package, &output, 2, 14).is_err());
        assert!(fs::read_dir(&output)?.next().is_none());
    }
    Ok(())
}

#[test]
fn crc_failure_does_not_leave_a_partial_object() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let (package, output, mut zip) = setup(dir.path())?;
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.start_file("item", options)?;
    zip.write_all(b"payload")?;
    zip.finish()?;

    let mut data = fs::read(&package)?;
    let offset = data
        .windows(7)
        .position(|w| w == b"payload")
        .ok_or(io::ErrorKind::InvalidData)?;
    data[offset] ^= 1;
    fs::write(&package, data)?;
    assert!(unpack(&package, &output, 1, 7).is_err());
    assert!(fs::read_dir(&output)?.next().is_none());
    Ok(())
}
