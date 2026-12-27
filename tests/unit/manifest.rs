use super::*;

#[test]
fn duplicates_count_towards_unpack_limits_but_share_a_cache_entry() -> io::Result<()> {
    let blob = Blob {
        sha256: [1; 32],
        bytes: 7,
    };
    let entries = [blob, blob];
    assert_eq!(unique(&entries, 2, 14)?.collect::<Vec<_>>(), [blob]);
    assert!(matches!(unique(&entries, 1, 14), Err(e) if e.kind() == io::ErrorKind::InvalidInput));
    assert!(matches!(unique(&entries, 2, 13), Err(e) if e.kind() == io::ErrorKind::FileTooLarge));

    let conflict = Blob { bytes: 6, ..blob };
    assert!(
        matches!(unique(&[blob, conflict], 2, 14), Err(e) if e.kind() == io::ErrorKind::InvalidInput)
    );
    let huge = Blob {
        sha256: [2; 32],
        bytes: u64::MAX,
    };
    assert!(
        matches!(unique(&[huge, blob], 2, u64::MAX), Err(e) if e.kind() == io::ErrorKind::FileTooLarge)
    );
    Ok(())
}
