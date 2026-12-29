use super::*;
use crate::{desktop::DesktopMode, job};

#[test]
fn recovery_requires_an_abandoned_lease_and_an_exited_process() -> io::Result<()> {
    let base = crate::fixtures::new_home()?;
    let permissions = Permissions::current()?;
    let (mut live, _) = Files::prepare_in(&base, &permissions)?;
    let (mut stale, sid) = Files::prepare_in(&base, &permissions)?;
    let stale_path = stale.root.clone();
    let unrelated = base.join(format!("{:032x}", profile::new_id()?));
    let invalid = unrelated.with_extension("lease");
    fs::create_dir(&unrelated)?;
    fs::write(&invalid, live.id.to_le_bytes())?;

    let job = job::Limits::for_host()?.create()?;
    let (client, _thread, _) = process::Command::new(&process::probe::path()?)?.spawn(
        &sid,
        &job,
        &stale.build,
        &base,
        &DesktopMode::Shared,
        crate::ProcessPolicy::Single,
    )?;
    stale.bind(&client)?;
    drop(stale);
    recover(&base)?;
    assert!(stale_path.is_dir());

    drop(job);
    assert!(process::exited(&client, process::STOP_TIMEOUT_MS)?);
    recover(&base)?;
    recover(&base)?;
    assert!(!stale_path.try_exists()?);
    assert!(live.data.is_dir());
    assert!(unrelated.is_dir());
    live.cleanup()?;
    fs::remove_file(invalid)?;
    fs::remove_dir(unrelated)?;
    fs::remove_dir(base)
}

#[test]
fn recovery_skips_incomplete_process_identities() -> io::Result<()> {
    let base = crate::fixtures::new_home()?;
    let permissions = Permissions::current()?;
    let (owner, _) = Files::prepare_in(&base, &permissions)?;
    let lease = owner.root.with_extension("lease");
    let root = owner.root.clone();
    let header = owner.id.to_le_bytes();
    drop(owner);

    for (pid, created) in [(0, 1_u64), (std::process::id(), 0)] {
        let mut bytes = header.to_vec();
        bytes.extend(pid.to_le_bytes());
        bytes.extend(created.to_le_bytes());
        fs::write(&lease, bytes)?;
        recover(&base)?;
        assert!(root.is_dir() && lease.is_file());
    }

    fs::write(lease, header)?;
    recover(&base)?;
    fs::remove_dir(base)
}

#[test]
fn locked_file_defers_only_its_own_cleanup() -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;

    let base = crate::fixtures::new_home()?;
    let permissions = Permissions::current()?;
    let (mut stale, _) = Files::prepare_in(&base, &permissions)?;
    let root = stale.root.clone();
    let lease = root.with_extension("lease");
    let locked = File::options()
        .create_new(true)
        .write(true)
        .share_mode(0)
        .open(stale.data.join("locked"))?;
    let error = stale
        .cleanup()
        .err()
        .ok_or_else(|| io::Error::other("Deleted a locked file"))?;
    assert_eq!(
        error.raw_os_error(),
        Some(ERROR_SHARING_VIOLATION.cast_signed()),
        "{error}"
    );
    drop(stale);

    let (mut live, _) = Files::prepare_in(&base, &permissions)?;
    assert!(root.is_dir() && lease.is_file());
    drop(locked);
    recover(&base)?;
    assert!(!root.try_exists()? && !lease.try_exists()?);
    assert!(live.data.is_dir());
    live.cleanup()?;
    fs::remove_dir(base)
}

#[test]
fn recovery_removes_the_lease_when_the_profile_is_already_gone() -> io::Result<()> {
    let base = crate::fixtures::new_home()?;
    let permissions = Permissions::current()?;
    let (stale, _) = Files::prepare_in(&base, &permissions)?;
    fs::remove_dir_all(&stale.root)?;
    profile::delete(stale.id)?;
    drop(stale);

    recover(&base)?;
    fs::remove_dir(base)
}

#[test]
fn recovery_finishes_cleanup_after_owner_termination() -> io::Result<()> {
    use std::env;
    use std::process::Command;

    const OWNER: &str = "HONEYCOMB_TEST_CLEANUP_OWNER";
    const INTERRUPTED: i32 = 42;
    let permissions = Permissions::current()?;
    if let Ok(value) = env::var(OWNER) {
        let base = crate::fixtures::temp_home(value.parse().map_err(io::Error::other)?);
        let (files, _) = Files::prepare_in(&base, &permissions)?;
        fs::remove_dir_all(&files.root)?;
        fs::write(base.join("owner"), files.id.to_le_bytes())?;
        // Exit with the lease still open, before deleting the profile.
        std::process::exit(INTERRUPTED);
    }

    let id = profile::new_id()?;
    let base = crate::fixtures::temp_home(id);
    let (mut live, _) = Files::prepare_in(&base, &permissions)?;
    let name = crate::fixtures::test_name()?;
    let status = Command::new(env::current_exe()?)
        .args(["--exact", &name])
        .env(OWNER, id.to_string())
        .status()?;
    assert_eq!(
        status.code(),
        Some(INTERRUPTED),
        "Unexpected owner exit: {status}"
    );

    let marker = base.join("owner");
    let saved = u128::from_le_bytes(
        fs::read(&marker)?
            .try_into()
            .map_err(|_| io::ErrorKind::InvalidData)?,
    );
    let stale = base.join(format!("{saved:032x}.lease"));
    assert!(stale.is_file());
    assert!(!stale.with_extension("").try_exists()?);
    recover(&base)?;
    assert!(!stale.try_exists()?);
    assert!(live.data.is_dir());
    // Reusing the profile name succeeds only after the previous profile is gone.
    drop(profile::create(saved)?);
    profile::delete(saved)?;
    live.cleanup()?;
    fs::remove_file(marker)?;
    fs::remove_dir(base)
}

#[test]
fn recovery_does_not_remove_an_untrusted_directory() -> io::Result<()> {
    let base = crate::fixtures::new_home()?;
    let permissions = Permissions::current()?;
    permissions.create_private(&base)?;
    let lease = Lease::create(&base, profile::new_id()?)?;
    let root = lease.root();
    drop(lease);
    fs::create_dir(&root)?;
    let marker = root.join("marker");
    fs::write(&marker, b"private")?;
    assert!(matches!(recover(&base), Err(err) if err.kind() == io::ErrorKind::PermissionDenied));
    assert_eq!(fs::read(&marker)?, b"private");
    fs::remove_file(marker)?;
    fs::remove_dir(root)?;
    recover(&base)?;
    fs::remove_dir(base)
}
