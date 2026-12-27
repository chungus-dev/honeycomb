use super::*;

#[test]
fn failed_cleanup_preserves_the_write_error() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("partial");
    let result = write_new(&path, |file| {
        drop(file);
        fs::remove_file(&path)?;
        fs::create_dir(&path)?;
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid archive",
        ))
    });
    let Err(error) = result else {
        panic!("Published a failed write");
    };
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(error.to_string().contains("Invalid archive"));
    assert!(path.is_dir());
    Ok(())
}
