use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use honeycomb_core::SandboxSession;

use crate::{ExitReason, OutputPolicy, OutputRule, process};

const TIMEOUT: Duration = Duration::from_secs(10);

fn policy<'a>(rules: &'a [OutputRule<'a>]) -> OutputPolicy<'a> {
    OutputPolicy {
        rules,
        max_files: 4,
        max_file_bytes: 4096,
        max_total_bytes: 8192,
        max_depth: 1,
    }
}

#[test]
fn export_limits_selection_to_named_files_and_directory_depth() -> io::Result<()> {
    if process::probe::is_child() {
        fs::create_dir_all("../data/images/album/raw")?;
        fs::write("../data/images/album/кадр.PNG", b"frame")?;
        fs::write("../data/images/album/raw/hidden.png", b"deep")?;
        fs::write("../data/images/launch.png.exe", b"excluded")?;
        fs::write("../data/images/empty.png", [])?;
        return fs::write("../data/config", b"ok");
    }
    let rules = [
        OutputRule::file("config"),
        OutputRule::file("missing"),
        OutputRule::directory("images", &["png"]),
    ];
    let session = super::current_test()?.start().map_err(io::Error::other)?;
    let data = session.paths().writable_session.to_owned();
    let mut files = Vec::new();
    let report = session.finish_with_outputs(
        &policy(&rules),
        TIMEOUT,
        &AtomicBool::new(false),
        |name, size, reader| {
            let mut bytes = Vec::new();
            assert_eq!(io::copy(reader, &mut bytes)?, size);
            files.push((name.to_owned(), bytes));
            Ok(())
        },
    );
    report.export?;
    report.cleanup?;
    assert_eq!(report.missing, [1]);
    assert_eq!((report.files, report.bytes), (3, 7));
    assert_eq!(files[0].0, Path::new("config"));
    assert!(files.contains(&(
        Path::new("images/album/кадр.PNG").to_owned(),
        b"frame".to_vec()
    )));
    assert!(!data.try_exists()?);
    Ok(())
}

#[test]
fn nonzero_exit_allows_only_diagnostics_and_preserves_status() -> io::Result<()> {
    if process::probe::is_child() {
        fs::write("../data/settings", b"bad")?;
        fs::write("../data/crash.log", b"diagnostic")?;
        std::process::exit(42);
    }
    let rules = [
        OutputRule::file("settings"),
        OutputRule::file("crash.log").on_failure(),
    ];
    let session = super::current_test()?.start().map_err(io::Error::other)?;
    let mut bytes = Vec::new();
    let report = session.finish_with_outputs(
        &policy(&rules),
        TIMEOUT,
        &AtomicBool::new(false),
        |name, _, reader| {
            assert_eq!(name, Path::new("crash.log"));
            io::copy(reader, &mut bytes)?;
            Ok(())
        },
    );
    report.export?;
    report.cleanup?;
    let status = report.status.ok_or(io::ErrorKind::NotFound)?;
    assert_eq!(status.code(), Some(42));
    assert_eq!(report.reason, Some(ExitReason::Exited(status)));
    assert_eq!(bytes, b"diagnostic");
    Ok(())
}

#[test]
fn partial_exports_keep_only_completed_file_counts_and_clean_up() -> io::Result<()> {
    use io::ErrorKind::{FileTooLarge, StorageFull};
    if process::probe::is_child() {
        fs::write("../data/first", b"abc")?;
        return fs::write("../data/second", b"defg");
    }
    let rules = [OutputRule::file("first"), OutputRule::file("second")];
    let base = policy(&rules);
    for (limits, expected) in [
        (
            OutputPolicy {
                max_files: 1,
                ..base
            },
            FileTooLarge,
        ),
        (
            OutputPolicy {
                max_file_bytes: 3,
                ..base
            },
            FileTooLarge,
        ),
        (
            OutputPolicy {
                max_total_bytes: 6,
                ..base
            },
            FileTooLarge,
        ),
        (base, StorageFull),
    ] {
        let session = super::current_test()?.start().map_err(io::Error::other)?;
        let data = session.paths().writable_session.to_owned();
        let report = session.finish_with_outputs(
            &limits,
            TIMEOUT,
            &AtomicBool::new(false),
            |path, _, reader| {
                if path == Path::new("second") {
                    return Err(StorageFull.into());
                }
                io::copy(reader, &mut io::sink())?;
                Ok(())
            },
        );
        assert_eq!(report.export.err().map(|e| e.kind()), Some(expected));
        assert_eq!((report.files, report.bytes), (1, 3));
        assert!(report.status.is_some_and(|s| s.success()));
        report.cleanup?;
        assert!(!data.try_exists()?);
    }
    Ok(())
}

#[test]
fn cancellation_during_read_releases_the_workspace() -> io::Result<()> {
    if process::probe::is_child() {
        return fs::write("../data/file", b"data");
    }
    let session = super::current_test()?.start().map_err(io::Error::other)?;
    let data = session.paths().writable_session.to_owned();
    let cancel = AtomicBool::new(false);
    let report = session.finish_with_outputs(
        &policy(&[OutputRule::file("file")]),
        TIMEOUT,
        &cancel,
        |_, _, reader| {
            reader.read_exact(&mut [0])?;
            cancel.store(true, Ordering::Relaxed);
            io::copy(reader, &mut io::sink())?;
            Ok(())
        },
    );
    assert!(cancel.load(Ordering::Relaxed));
    assert!(report.export.is_err());
    assert_eq!(report.files, 0);
    report.cleanup?;
    assert!(!data.try_exists()?);
    Ok(())
}

#[test]
fn forced_stop_denies_even_diagnostics() -> io::Result<()> {
    if process::probe::is_child() {
        std::thread::sleep(Duration::from_secs(30));
        return Ok(());
    }
    let client = super::current_test()?;
    fs::write(
        client.session.paths().writable_session.join("log"),
        b"untrusted",
    )?;
    let session = client.start().map_err(io::Error::other)?;
    session.control()?.request_stop()?;
    let report = session.finish_with_outputs(
        &policy(&[OutputRule::file("log").on_failure()]),
        TIMEOUT,
        &AtomicBool::new(false),
        |_, _, _| panic!("Unexpected output"),
    );
    assert_eq!(report.reason, Some(ExitReason::Stopped));
    assert!(report.status.is_some());
    assert!(report.export.is_err());
    report.cleanup
}

#[test]
fn export_timeout_stops_the_client_and_preserves_the_reason() -> io::Result<()> {
    if process::probe::is_child() {
        std::thread::sleep(Duration::from_secs(30));
        return Ok(());
    }
    let session = super::current_test()?.start().map_err(io::Error::other)?;
    let data = session.paths().writable_session.to_owned();
    let report = session.finish_with_outputs(
        &policy(&[OutputRule::file("log").on_failure()]),
        Duration::from_millis(10),
        &AtomicBool::new(false),
        |_, _, _| panic!("Unexpected output"),
    );
    assert!(matches!(report.export, Err(e) if e.kind() == io::ErrorKind::TimedOut));
    assert_eq!(report.reason, Some(ExitReason::Stopped));
    assert!(report.status.is_some());
    report.cleanup?;
    assert!(!data.try_exists()?);
    Ok(())
}
