use super::*;

#[test]
fn invalid_batch_publishes_nothing_and_removal_refunds_only_the_original_size() -> io::Result<()> {
    let home = crate::fixtures::new_home()?;
    let mut cache = Cache::open(&home, 2, crate::disk::Limits::default())?;
    let blob = |value: u8| Blob {
        sha256: Sha256::digest([value]).into(),
        bytes: 1,
    };
    let first = blob(1);
    let last = blob(2);
    fs::write(home.join(first.name()), [1])?;
    fs::write(home.join(last.name()), [0])?;
    let mut objects = BTreeMap::new();
    let result = cache.import_batch(&home, &[first, last], &mut objects);
    assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::InvalidData));
    assert!(cache.lookup(first)?.is_none());
    cache.check_capacity(2)?;

    fs::write(home.join(last.name()), [2])?;
    cache.import_batch(&home, &[first, last], &mut objects)?;
    drop(objects);
    fs::write(cache.root.join(last.name()), [0; 8])?;
    cache.remove(last)?;
    assert!(cache.check_capacity(2).is_err());
    cache.check_capacity(1)?;
    drop(cache);
    fs::remove_dir_all(&home)
}

#[test]
fn unindexed_objects_require_reopening_the_cache() -> io::Result<()> {
    let home = crate::fixtures::new_home()?;
    let mut cache = Cache::open(&home, 1, crate::disk::Limits::default())?;
    let blob = Blob {
        sha256: Sha256::digest([1]).into(),
        bytes: 1,
    };
    let path = cache.root.join(blob.name());
    fs::write(&path, [1])?;
    assert!(matches!(cache.lookup(blob), Err(e) if e.kind() == io::ErrorKind::InvalidData));
    drop(cache);

    let mut cache = Cache::open(&home, 1, crate::disk::Limits::default())?;
    assert!(cache.lookup(blob)?.is_some());
    assert!(cache.check_capacity(1).is_err());
    drop(cache);
    fs::remove_dir_all(&home)
}

#[test]
fn reserve_denies_publication_without_charging_the_cache() -> io::Result<()> {
    let home = crate::fixtures::new_home()?;
    let mut cache = Cache::open(&home, 1, crate::disk::Limits::new(1, u64::MAX)?)?;
    let input = home.join("source");
    fs::write(&input, [1])?;
    let blob = Blob {
        sha256: Sha256::digest([1]).into(),
        bytes: 1,
    };
    assert!(
        matches!(cache.publish(&input, blob), Err(e) if e.kind() == io::ErrorKind::StorageFull)
    );
    assert_eq!(cache.index.usage().used_bytes, 0);
    assert!(fs::read_dir(&cache.root)?.next().is_none());
    drop(cache);
    fs::remove_dir_all(home)
}
