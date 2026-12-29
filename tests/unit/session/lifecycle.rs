use super::*;
use crate::fixtures::{isolated_sandbox, remove_empty_sandbox};
use honeycomb_core::{Launch, StagedFile};
use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SHARING_VIOLATION};

#[test]
fn mismatched_profile_prevents_start_and_releases_session() -> io::Result<()> {
    let mut client = probe()?;
    let mut other = probe()?;
    let process = client.session.process.try_clone()?;
    let data = client.session.paths().writable_session.to_owned();
    std::mem::swap(&mut client.sid, &mut other.sid);
    assert!(matches!(
        client.start(),
        Err(SandboxError::PolicyDenied(err)) if err.kind() == io::ErrorKind::PermissionDenied
    ));
    assert!(process::exited(&process, 0)?);
    assert!(!data.try_exists()?);
    other.session.stop()
}

#[test]
fn stop_is_repeatable_and_preserves_exit_status() -> io::Result<()> {
    let mut session = probe()?.session;
    assert_eq!(session.network_state()?, NetworkState::Offline);
    assert_eq!(session.try_wait()?, None);
    assert_eq!(session.wait_for_exit(Duration::from_millis(1))?, None);
    assert!(session.paths().writable_session.is_dir());
    session.stop()?;
    assert_eq!(session.network_state()?, NetworkState::Stopped);
    assert_eq!(session.exit_reason()?, Some(ExitReason::Stopped));
    let status = session.try_wait()?;
    assert!(status.is_some());
    session.stop()?;
    assert_eq!(session.try_wait()?, status);
    Ok(())
}

#[test]
fn natural_exit_is_observable_before_stop() -> io::Result<()> {
    let policy = SandboxPolicy::Offline {
        arguments: &[],
        executable: &process::probe::path()?,
    };
    let mut session = Launch::default()
        .start(&sandbox()?, &policy)
        .map_err(io::Error::other)?;
    let reason = session.wait_for_exit(Duration::from_secs(10))?;
    assert!(session.paths().writable_session.is_dir());
    let status = session
        .try_wait()?
        .ok_or_else(|| io::Error::other("Missing exit status"))?;
    assert!(status.success(), "Probe failed: {status}");
    assert_eq!(reason, Some(ExitReason::Exited(status)));
    assert_eq!(session.exit_reason()?, reason);
    assert!(!session.paths().read_only_build.try_exists()?);
    assert!(!session.paths().writable_session.try_exists()?);
    session.stop()?;
    assert_eq!(session.try_wait()?, Some(status));
    Ok(())
}

fn assert_missing_executable(sandbox: &WindowsSandbox) {
    let policy = SandboxPolicy::Offline {
        arguments: &[],
        executable: &sandbox.home.join("missing.exe"),
    };
    let result = Launch::default().start(sandbox, &policy);
    assert!(
        matches!(result, Err(SandboxError::Prepare(err)) if err.kind() == io::ErrorKind::NotFound)
    );
}

#[test]
fn failed_spawn_releases_session_files() -> io::Result<()> {
    let sandbox = isolated_sandbox()?;
    assert_missing_executable(&sandbox);
    remove_empty_sandbox(sandbox)
}

fn lock_file(directory: &Path) -> io::Result<fs::File> {
    fs::File::options()
        .create_new(true)
        .write(true)
        .share_mode(0)
        .open(directory.join("locked"))
}

fn assert_cleanup_locked(error: &io::Error) {
    let sharing = io::Error::from_raw_os_error(ERROR_SHARING_VIOLATION.cast_signed());
    assert!(error.to_string().contains(&sharing.to_string()));
}

#[test]
fn failed_cleanup_preserves_the_preparation_error() -> io::Result<()> {
    use std::error::Error;

    let sandbox = isolated_sandbox()?;
    let mut locked = None;
    let result = sandbox.suspend(|files| {
        let build = files.paths().read_only_build;
        locked = Some(lock_file(build)?);
        process::Command::new(&build.join("missing.exe"))
    });
    let Err(SandboxError::Prepare(error)) = result else {
        panic!("Expected preparation to fail");
    };
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    let cause = error.source().and_then(|e| e.downcast_ref::<io::Error>());
    assert_eq!(
        cause.and_then(io::Error::raw_os_error),
        Some(ERROR_FILE_NOT_FOUND.cast_signed())
    );
    assert_cleanup_locked(&error);

    drop(locked);
    assert_missing_executable(&sandbox);
    remove_empty_sandbox(sandbox)
}

#[test]
fn changed_cpu_limit_aborts_start() -> io::Result<()> {
    let sandbox = isolated_sandbox()?;
    let client = probe_in(&sandbox)?;
    let process = client.session.process.try_clone()?;
    let locked = lock_file(client.session.paths().writable_session)?;
    let job = client.session.job.as_ref().ok_or(io::ErrorKind::NotFound)?;
    disable_cpu_limit(&job.handle)?;

    let Err(SandboxError::PolicyDenied(error)) = client.start() else {
        panic!("Expected a policy rejection");
    };
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_cleanup_locked(&error);
    assert!(process::exited(&process, 0)?);

    drop(locked);
    assert_missing_executable(&sandbox);
    remove_empty_sandbox(sandbox)
}

#[test]
fn drop_retries_cleanup_after_a_file_is_unlocked() -> io::Result<()> {
    let sandbox = isolated_sandbox()?;
    let mut session = probe_in(&sandbox)?.session;
    let data = session.paths().writable_session.to_owned();
    let locked = lock_file(&data)?;
    let Err(error) = session.stop() else {
        panic!("Removed a locked file");
    };
    assert_eq!(
        error.raw_os_error(),
        Some(ERROR_SHARING_VIOLATION.cast_signed())
    );
    assert!(data.is_dir());
    drop(locked);
    drop(session);
    remove_empty_sandbox(sandbox)
}

#[test]
fn unexpected_suspend_count_aborts_start() -> io::Result<()> {
    use windows_sys::Win32::System::Threading::SuspendThread;

    let client = probe()?;
    let process = client.session.process.try_clone()?;
    let data = client.session.paths().writable_session.to_owned();
    // SAFETY: The primary thread was created suspended and remains owned by the client.
    assert_eq!(unsafe { SuspendThread(client.thread.as_raw_handle()) }, 1);
    assert!(matches!(client.start(), Err(SandboxError::Start(_))));
    assert!(process::exited(&process, 0)?);
    assert!(!data.try_exists()?);
    Ok(())
}

#[test]
fn dropping_prepared_client_stops_it_and_cleans_both_directories() -> io::Result<()> {
    let client = probe()?;
    let process = client.session.process.try_clone()?;
    let paths = client.session.paths();
    let build = paths.read_only_build.to_owned();
    let data = paths.writable_session.to_owned();

    assert!(build.is_dir() && data.is_dir());
    drop(client);
    assert!(process::exited(&process, 0)?);
    assert!(!build.try_exists()? && !data.try_exists()?);
    Ok(())
}

#[test]
fn partial_manifest_failure_rolls_back_the_whole_session() -> io::Result<()> {
    use honeycomb_core::FileArea;
    let sandbox = isolated_sandbox()?;
    let source = sandbox.home.with_extension("test");
    fs::write(&source, b"private")?;
    let executable = Path::new("program.exe");
    let file = |area, destination| StagedFile {
        source: &source,
        destination,
        area,
    };
    for (area, name, budget, expected) in [
        (FileArea::Input, "large", 13, io::ErrorKind::FileTooLarge),
        (
            FileArea::Input,
            "../escape",
            14,
            io::ErrorKind::InvalidInput,
        ),
        (
            FileArea::Build,
            "program.exe",
            14,
            io::ErrorKind::AlreadyExists,
        ),
    ] {
        let files = [
            file(FileArea::Build, executable),
            file(area, Path::new(name)),
        ];
        let policy = SandboxPolicy::OfflineStaged {
            arguments: &[],
            executable,
            files: &files,
            max_bytes: budget,
        };
        let result = Launch::default().start(&sandbox, &policy);
        assert!(matches!(result, Err(SandboxError::Prepare(e)) if e.kind() == expected));
        assert!(
            fs::read_dir(sandbox.home.join("Sessions"))?
                .next()
                .is_none()
        );
    }
    assert_eq!(fs::read(&source)?, b"private");
    fs::remove_file(source)?;
    remove_empty_sandbox(sandbox)
}

#[test]
fn control_can_stop_a_session_but_cannot_keep_it_alive() -> io::Result<()> {
    if process::probe::is_child() {
        std::thread::sleep(Duration::from_secs(30));
        return Ok(());
    }
    for stop in [true, false] {
        let session = current_test()?.start().map_err(io::Error::other)?;
        let data = session.paths().writable_session.to_owned();
        let control = session.control()?;
        assert!(!control.dismiss()?);
        assert_eq!(control.network_state()?, NetworkState::Offline);
        assert_eq!(control.exit_reason()?, None);
        if stop {
            let other = control.clone();
            std::thread::spawn(move || other.request_stop())
                .join()
                .map_err(|_| io::Error::other("Stop thread failed"))??;
            assert!(process::exited(&session.process, process::STOP_TIMEOUT_MS)?);
        }
        drop(session);
        control.request_stop()?;
        assert_eq!(control.exit_reason()?, Some(ExitReason::Stopped));
        assert_eq!(control.network_state()?, NetworkState::Stopped);
        assert!(!data.try_exists()?);
    }
    Ok(())
}
