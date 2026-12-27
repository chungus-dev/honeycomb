use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use honeycomb_core::SandboxSession;

use crate::process;

pub(super) fn denied<T>(result: io::Result<T>) {
    assert_eq!(
        result.err().map(|e| e.kind()),
        Some(io::ErrorKind::PermissionDenied)
    );
}

#[test]
fn client_can_only_modify_its_own_data() -> io::Result<()> {
    if process::probe::is_child() {
        assert_eq!(fs::read("content")?, b"build");
        denied(fs::write("content", b"changed"));
        denied(fs::write("new", b"new"));

        let private_file = fs::read_to_string("other-session")?;
        denied(fs::read(&private_file));
        denied(fs::write(&private_file, b"changed"));

        fs::create_dir("../data/cache")?;
        fs::write("../data/cache/entry", b"data")?;
        assert_eq!(fs::read("../data/cache/entry")?, b"data");
        return fs::write("../data/checked", []);
    }

    let client = super::current_test()?;
    let mut other = super::probe()?;
    let build = client.session.paths().read_only_build;
    let data = client.session.paths().writable_session.to_owned();
    let private_file = other.session.paths().writable_session.join("settings");
    fs::write(&private_file, b"private")?;
    fs::write(build.join("content"), b"build")?;
    fs::write(
        build.join("other-session"),
        private_file.to_str().ok_or(io::ErrorKind::InvalidData)?,
    )?;

    super::run_probe(client)?;
    assert!(!data.try_exists()?);
    assert_eq!(fs::read(&private_file)?, b"private");
    other.session.stop()
}

#[test]
fn staged_copies_enforce_area_permissions() -> io::Result<()> {
    use honeycomb_core::{FileArea, StagedFile};
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_EXECUTE, WRITE_DAC, WRITE_OWNER};

    if process::probe::is_child() {
        for file in ["lib/image.bin", "../input/assets/config", "../data/work"] {
            assert_eq!(fs::read(file)?, b"initial");
        }
        for file in ["lib/image.bin", "../input/assets/config"] {
            for access in [WRITE_DAC, WRITE_OWNER] {
                denied(fs::File::options().access_mode(access).open(file));
            }
        }
        denied(fs::write("lib/image.bin", b"new"));
        denied(fs::write("../input/assets/config", b"new"));
        denied(fs::remove_file("../input/assets/config"));
        denied(fs::create_dir("../input/new"));
        let execute = |file| fs::File::options().access_mode(FILE_EXECUTE).open(file);
        drop(execute("lib/image.bin")?);
        denied(execute("../input/assets/config"));
        fs::write("../data/work", b"changed")?;
        assert_eq!(fs::read("../input/assets/config")?, b"initial");
        return fs::write("../data/checked", []);
    }

    let mut other = super::probe()?;
    let source = other.session.paths().writable_session.join("source");
    fs::write(&source, b"initial")?;
    let spec = |area, name: &'static str| StagedFile {
        source: &source,
        destination: Path::new(name),
        area,
    };
    let files = [
        spec(FileArea::Build, "lib/image.bin"),
        spec(FileArea::Input, "assets/config"),
        spec(FileArea::Data, "work"),
    ];
    let client = super::sandbox()?
        .suspend(|session| {
            session.stage(
                Path::new("lib/image.bin"),
                &files,
                21,
                crate::disk::Limits::default(),
            )?;
            process::probe::stage(session)
        })
        .map_err(io::Error::other)?;
    fs::write(&source, b"new version")?;
    let input = client.session.paths().read_only_input.to_owned();
    super::run_probe(client)?;
    assert!(!input.try_exists()?);
    assert_eq!(fs::read(&source)?, b"new version");
    other.session.stop()
}

#[test]
fn staged_launch_uses_a_private_image_and_enforces_the_copy_budget() -> io::Result<()> {
    use honeycomb_core::{FileArea, Launch, SandboxError, SandboxPolicy, StagedFile};

    let mut other = super::probe()?;
    let source = other.session.paths().writable_session.join("image");
    let size = fs::copy(process::probe::path()?, &source)?;
    let executable = Path::new("whoami.exe");
    let files = [StagedFile {
        source: &source,
        destination: executable,
        area: FileArea::Build,
    }];
    let policy = |max_bytes| SandboxPolicy::OfflineStaged {
        arguments: &[],
        executable,
        files: &files,
        max_bytes,
    };
    let sandbox = super::sandbox()?;
    let result = Launch::default().start(&sandbox, &policy(size - 1));
    assert!(
        matches!(result, Err(SandboxError::Prepare(e)) if e.kind() == io::ErrorKind::FileTooLarge)
    );

    let mut session = Launch::default()
        .start(&sandbox, &policy(size))
        .map_err(io::Error::other)?;
    let image = session.paths().read_only_build.join(executable);
    assert_eq!(fs::metadata(&image)?.len(), size);
    fs::remove_file(&source)?;
    assert!(process::exited(&session.process, process::STOP_TIMEOUT_MS)?);
    let status = session.try_wait()?.ok_or(io::ErrorKind::TimedOut)?;
    assert!(status.success(), "Staged image exited with {status}");
    assert!(!image.try_exists()?);
    other.session.stop()
}

#[test]
fn disk_limit_stops_a_writer_without_host_polling() -> io::Result<()> {
    if process::probe::is_child() {
        fs::create_dir("../data/nested")?;
        fs::write("../data/nested/one", vec![0; 48 * 1024])?;
        fs::write("../data/two", vec![0; 48 * 1024])?;
        std::thread::sleep(Duration::from_secs(30));
        return Ok(());
    }
    let sandbox = super::sandbox()?.with_disk_limits(64 * 1024, 1)?;
    let mut session = sandbox
        .suspend(process::probe::stage)
        .and_then(super::SuspendedClient::start)
        .map_err(io::Error::other)?;
    let data = session.paths().writable_session.to_owned();
    assert!(process::exited(&session.process, process::STOP_TIMEOUT_MS)?);
    assert_eq!(session.exit_reason()?, Some(crate::ExitReason::DiskLimit));
    assert!(matches!(session.try_wait(), Err(e) if e.kind() == io::ErrorKind::FileTooLarge));
    assert!(!data.try_exists()?);
    session.stop()
}

#[test]
fn disk_reserve_is_checked_before_resume() -> io::Result<()> {
    let owner = super::sandbox()?;
    assert!(owner.clone().with_disk_limits(0, 1).is_err());
    assert!(owner.clone().with_disk_limits(1, 0).is_err());
    let owner = owner.with_disk_limits(u64::MAX, u64::MAX)?;
    let client = super::probe_in(&owner)?;
    let data = client.session.paths().writable_session.to_owned();
    assert!(
        matches!(client.start(), Err(honeycomb_core::SandboxError::Start(e)) if e.kind() == io::ErrorKind::StorageFull)
    );
    assert!(!data.try_exists()?);
    Ok(())
}

#[test]
fn export_reads_only_selected_data_after_exit_and_cleans_up() -> io::Result<()> {
    if process::probe::is_child() {
        fs::create_dir("../data/settings")?;
        fs::write("../data/extra", b"unrequested")?;
        return fs::write("../data/settings/video", b"high");
    }

    for limit in [4, 3] {
        let session = super::current_test()?.start().map_err(io::Error::other)?;
        let data = session.paths().writable_session.to_owned();
        let control = session.control()?;
        let result = session.finish_with_files(
            &[Path::new("settings/video")],
            limit,
            Duration::from_secs(10),
        );
        assert!(!data.try_exists()?);
        assert!(
            matches!(control.exit_reason()?, Some(crate::ExitReason::Exited(s)) if s.success())
        );
        if limit == 4 {
            assert_eq!(result?, [b"high".to_vec()]);
        } else {
            assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::FileTooLarge));
        }
    }
    Ok(())
}

#[test]
fn failed_export_stops_the_client_and_discards_partial_output() -> io::Result<()> {
    if process::probe::is_child() {
        fs::write("../data/setting", b"unfinished")?;
        std::thread::sleep(Duration::from_secs(30));
        return Ok(());
    }

    for (name, expected) in [
        ("../build/client.exe", io::ErrorKind::InvalidInput),
        ("setting", io::ErrorKind::TimedOut),
    ] {
        let session = super::current_test()?.start().map_err(io::Error::other)?;
        let data = session.paths().writable_session.to_owned();
        let control = session.control()?;
        let result = session.finish_with_files(&[Path::new(name)], 32, Duration::from_millis(100));
        assert!(matches!(result, Err(e) if e.kind() == expected));
        assert_eq!(control.exit_reason()?, Some(crate::ExitReason::Stopped));
        assert!(!data.try_exists()?);
    }
    Ok(())
}
