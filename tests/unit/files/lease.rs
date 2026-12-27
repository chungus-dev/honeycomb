use super::*;
use crate::profile;
use std::fs;
use windows_sys::Win32::Foundation::ERROR_LOCK_VIOLATION;

#[test]
fn failed_writes_leave_only_recoverable_leases() -> io::Result<()> {
    let id = profile::new_id()?;
    let base = crate::fixtures::temp_home(id);
    fs::create_dir(&base)?;
    let path = base.join(format!("{id:032x}.lease"));
    let open = || -> io::Result<Lease> {
        let file = File::options()
            .read(true)
            .write(true)
            .access_mode(FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE)
            .create_new(true)
            .open(&path)?;
        Ok(Lease {
            path: path.clone(),
            file,
        })
    };

    let empty = open()?;
    let lock = File::open(&path)?;
    lock.lock()?;
    assert!(matches!(
        empty.initialize(id),
        Err(e) if e.raw_os_error() == Some(ERROR_LOCK_VIOLATION.cast_signed())
    ));
    drop(lock);
    assert!(!path.try_exists()?);

    let mut lease = open()?.initialize(id)?;
    // Simulate a short write that persisted the PID before the next write failed.
    lease.file.write_all(&std::process::id().to_le_bytes())?;
    let lock = File::open(&path)?;
    lock.lock()?;
    let error = lease
        .append(&identity::Record::default())
        .err()
        .ok_or_else(|| io::Error::other("Wrote through file lock"))?;
    assert_eq!(
        error.raw_os_error(),
        Some(ERROR_LOCK_VIOLATION.cast_signed())
    );
    drop((lock, lease));
    let (saved, lease) = Lease::abandoned(path)?.ok_or(io::ErrorKind::InvalidData)?;
    assert_eq!(saved, id);
    lease.remove()?;
    drop(lease);
    fs::remove_dir(base)
}

#[test]
fn lease_accepts_only_complete_records_and_canonical_names() {
    let id = 0xabcdu128;
    let process: identity::Record = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
    let mut record = id.to_le_bytes().to_vec();
    record.extend(process);
    record.push(0);

    for length in 0..=record.len() {
        let expected = match length {
            16 => Some((id, None)),
            28 => Some((id, Some(process))),
            _ => None,
        };
        assert_eq!(decode(&record[..length]), expected);
    }
    let name = "0000000000000000000000000000abcd.lease";
    assert_eq!(lease_name(id), name);
    assert_eq!(lease_id(Path::new(name)), Some(id));
    for invalid in [
        "abcd.lease",
        &format!("{id:032X}.lease"),
        &format!("{id:032x}.LEASE"),
        &format!("{name}.bak"),
    ] {
        assert_eq!(lease_id(Path::new(invalid)), None);
    }
}

#[test]
fn recovery_skips_an_unlink_in_progress() -> io::Result<()> {
    let id = profile::new_id()?;
    let base = crate::fixtures::temp_home(id);
    fs::create_dir(&base)?;
    let lease = Lease::create(&base, id)?;
    lease.remove()?;
    // The owner has marked the record for deletion but has not closed it yet.
    assert!(Lease::abandoned(lease.path.clone())?.is_none());
    drop(lease);
    fs::remove_dir(base)
}
