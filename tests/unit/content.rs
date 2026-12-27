use std::fs::{self, File};
use std::io::Write;

use sha2::{Digest, Sha256};

use super::*;

fn blob(data: &[u8]) -> Blob {
    Blob {
        sha256: Sha256::digest(data).into(),
        bytes: data.len() as u64,
    }
}

#[test]
fn quarantine_rechecks_and_pins_objects() -> io::Result<()> {
    let host = crate::fixtures::isolated_sandbox()?;
    let image = std::env::current_exe()?;
    let open = |worker: &Path, transport: &Path| {
        ContentStore::open(
            &host,
            worker,
            transport,
            ContentLimits {
                cache_bytes: 4,
                download_bytes: 4,
                unpack_bytes: 4,
                entries: 2,
                timeout: Duration::from_secs(3),
            },
        )
    };
    let invalid = Path::new(r"C:\worker.exe:other");
    for result in [open(invalid, &image), open(&image, invalid)] {
        assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::InvalidInput));
        assert!(!host.home.try_exists()?);
    }
    let open = || open(&image, &image);
    let mut store = open()?;
    assert!(open().is_err());
    let source = host.home.join("example");
    let blob = blob(b"test");
    let invalid = Download {
        target: "192.0.2.1:443".parse().map_err(io::Error::other)?,
        hostname: "origin.test",
        path: "/bad path",
        private_root: Some(&source),
    };
    assert!(
        matches!(store.fetch(blob, &invalid), Err(e) if e.kind() == io::ErrorKind::InvalidInput)
    );
    assert!(!host.home.join("Sessions").try_exists()?);

    fs::write(&source, b"bad!")?;
    assert!(store.import(blob, &source).is_err());
    assert!(store.lookup(blob)?.is_none());
    fs::write(&source, b"test")?;
    let entry = store.import(blob, &source)?;
    let input = entry.input(Path::new("safe"));
    assert_eq!(input.area, FileArea::Input);
    let path = input.source.to_owned();
    assert!(fs::write(&path, b"bad!").is_err());
    assert!(store.remove(blob).is_err());
    assert!(store.cache.check_capacity(1).is_err());
    drop(entry);
    fs::remove_file(&path)?;
    assert!(store.lookup(blob)?.is_none());
    assert_eq!(store.usage().used_bytes, 0);
    drop(store.import(blob, &source)?);
    fs::remove_file(&path)?;
    assert!(matches!(store.remove(blob), Err(e) if e.kind() == io::ErrorKind::NotFound));
    assert_eq!(store.objects().len(), 0);
    drop(store.import(blob, &source)?);
    assert_eq!(fs::read(&path)?, b"test");
    drop(store);
    fs::write(&path, b"bad!")?;
    let mut store = open()?;
    assert!(store.lookup(blob).is_err());
    store.remove(blob)?;
    fs::hard_link(&source, &path)?;
    assert!(store.lookup(blob).is_err());
    fs::remove_file(path)?;
    drop(store);
    fs::remove_dir_all(&host.home)
}

#[test]
#[ignore = "requires HONEYCOMB_TEST_CONTENT and HONEYCOMB_TEST_HELPER"]
fn offline_worker_restores_missing_objects_in_manifest_order() -> io::Result<()> {
    use zip::{ZipWriter, write::SimpleFileOptions};

    let host = crate::fixtures::isolated_sandbox()?;
    let worker =
        PathBuf::from(std::env::var_os("HONEYCOMB_TEST_CONTENT").ok_or(io::ErrorKind::NotFound)?);
    let helper = crate::fixtures::helper()?;
    let mut store = ContentStore::open(
        &host,
        &worker,
        &helper,
        ContentLimits {
            cache_bytes: 4096,
            download_bytes: 0,
            unpack_bytes: 16,
            entries: 3,
            timeout: Duration::from_secs(10),
        },
    )?;
    let path = host.home.join("archive");
    let mut zip = ZipWriter::new(File::create_new(&path)?);
    for name in ["one", "two"] {
        zip.start_file(name, SimpleFileOptions::default())?;
        zip.write_all(name.as_bytes())?;
    }
    drop(zip.finish()?);
    let package = store.import(blob(&fs::read(&path)?), &path)?;
    let expected = [blob(b"two"), blob(b"one"), blob(b"two")];
    let entries = store.unpack(&package, &expected)?;
    assert_eq!(entries.len(), expected.len());
    for (entry, bytes) in entries.iter().zip([b"two", b"one", b"two"]) {
        assert_eq!(fs::read(entry.input(Path::new("item")).source)?, bytes);
    }
    drop(entries);
    store.remove(expected[0])?;
    assert_eq!(store.unpack(&package, &expected)?.len(), expected.len());
    assert!(store.lookup(expected[0])?.is_some());
    drop(package);
    drop(store);
    fs::remove_dir_all(host.home)
}

#[test]
fn prune_preserves_retained_and_pinned_objects() -> io::Result<()> {
    let host = crate::fixtures::isolated_sandbox()?;
    let image = std::env::current_exe()?;
    let mut store = ContentStore::open(
        &host,
        &image,
        &image,
        ContentLimits {
            cache_bytes: 16,
            download_bytes: 0,
            unpack_bytes: 0,
            entries: 1,
            timeout: Duration::from_secs(3),
        },
    )?;
    let source = host.home.join("example");
    for bytes in [b"keep", b"busy", b"free"] {
        fs::write(&source, bytes)?;
        store.import(blob(bytes), &source)?;
    }
    let busy = store
        .lookup(blob(b"busy"))?
        .ok_or(io::ErrorKind::NotFound)?;
    assert_eq!(store.prune(&[blob(b"keep")])?, 1);
    assert_eq!(store.usage().used_bytes, 8);
    assert_eq!(store.objects().len(), 2);
    assert!(store.lookup(blob(b"keep"))?.is_some());
    assert_eq!(store.prune(&[])?, 1);
    assert!(store.objects().eq([blob(b"busy")]));
    drop(busy);
    assert_eq!(store.prune(&[])?, 1);
    assert_eq!(store.usage().objects, 0);
    drop(store);
    fs::remove_dir_all(host.home)
}

#[test]
fn application_stores_have_independent_locks_and_pruning() -> io::Result<()> {
    let id = crate::profile::new_id()?;
    let first = WindowsSandbox::new(&format!("test.first.{id}"), crate::DesktopMode::Headless)?;
    let second = WindowsSandbox::new(&format!("test.second.{id}"), crate::DesktopMode::Headless)?;
    let image = std::env::current_exe()?;
    let limits = ContentLimits {
        cache_bytes: 16,
        download_bytes: 0,
        unpack_bytes: 0,
        entries: 1,
        timeout: Duration::from_secs(3),
    };
    let open = |host| ContentStore::open(host, &image, &image, limits);
    let mut a = open(&first)?;
    let mut b = open(&second)?;
    assert!(open(&first).is_err());
    let source = first.home.join("source");
    fs::write(&source, b"settings")?;
    let object = blob(b"settings");
    a.import(object, &source)?;
    assert!(b.lookup(object)?.is_none());
    b.import(object, &source)?;
    assert_eq!(b.prune(&[])?, 1);
    assert!(a.lookup(object)?.is_some());
    drop((a, b));
    fs::remove_dir_all(first.home)?;
    fs::remove_dir_all(second.home)
}
