use super::*;

#[test]
fn only_committed_objects_count_toward_usage() -> io::Result<()> {
    let mut index = CacheIndex::new(5);
    let blob = Blob {
        sha256: [1; 32],
        bytes: 4,
    };
    let failed = index.publish(blob, || Err(io::ErrorKind::WriteZero.into()));
    assert!(matches!(failed, Err(e) if e.kind() == io::ErrorKind::WriteZero));
    assert!(index.check_object(blob).is_err());

    index.publish(blob, || Ok(()))?;
    let duplicate = Blob { bytes: 1, ..blob };
    let result = index.publish(duplicate, || panic!("duplicate write"));
    assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::AlreadyExists));
    index.check_object(blob)?;
    assert!(index.check_object(duplicate).is_err());
    assert_eq!(
        index.usage(),
        CacheUsage {
            used_bytes: 4,
            limit_bytes: 5,
            objects: 1
        }
    );
    assert!(index.objects().eq([blob]));
    assert!(index.check_capacity(2).is_err());
    index.forget(&blob.sha256);
    assert_eq!(index.objects().len(), 0);
    index.check_capacity(5)
}

#[test]
fn reopening_over_quota_allows_removal_without_overflow() -> io::Result<()> {
    let mut index = CacheIndex::new(1);
    let name = "ab".repeat(32);
    index.scan(OsStr::new(&name), u64::MAX)?;
    assert!(index.check_capacity(0).is_err());
    assert!(index.scan(OsStr::new(&"12".repeat(32)), 1).is_err());
    let old = Blob {
        sha256: [0xab; 32],
        bytes: u64::MAX,
    };
    index.check_object(old)?;
    index.forget(&old.sha256);
    index.check_capacity(1)
}

#[test]
fn cache_names_must_match_the_writer_format() -> io::Result<()> {
    let mut index = CacheIndex::new(1);
    for name in [
        "ab".repeat(31),
        "0".repeat(65),
        "+1".repeat(32),
        "AB".repeat(32),
        "é".repeat(32),
    ] {
        let result = index.scan(OsStr::new(&name), 1);
        assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::InvalidData));
    }
    index.check_capacity(1)
}
