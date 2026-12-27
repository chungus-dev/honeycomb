#![cfg(windows)]

use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use honeycomb::{
    DesktopMode, ExitReason, FileArea, Launch, NetworkState, SandboxPolicy, SandboxSession,
    StagedFile, WindowsSandbox,
};

#[test]
fn staged_client_returns_settings_before_cleanup() -> Result<(), Box<dyn std::error::Error>> {
    let image = std::env::current_exe()?;
    let executable = Path::new("client.exe");
    let name = std::thread::current();
    let test = name
        .name()
        .ok_or_else(|| io::Error::other("Missing test name"))?;
    let arguments = ["--exact", test];
    if image.ends_with(executable) {
        assert!(std::env::args().skip(1).eq(arguments));
        fs::write("../data/settings", b"volume=50")?;
        return Ok(());
    }

    let host = WindowsSandbox::new("tests.public", DesktopMode::Hidden)?;
    let policy = SandboxPolicy::OfflineStaged {
        arguments: &arguments,
        executable,
        files: &[StagedFile {
            source: &image,
            destination: executable,
            area: FileArea::Build,
        }],
        max_bytes: image.metadata()?.len(),
    };
    let mut session = Launch::default().start(&host, &policy)?;
    assert_eq!(session.endpoints()?, []);
    let data = session.paths().writable_session.to_owned();
    let control = session.control()?;
    let timeout = Duration::from_secs(10);
    let reason = session.wait_for_exit(timeout)?;
    assert!(
        matches!(reason, Some(ExitReason::Exited(s)) if s.success()),
        "{reason:?}"
    );
    assert!(matches!(session.present(timeout), Err(e) if e.kind() == io::ErrorKind::Unsupported));
    assert!(data.is_dir());
    let output = session.finish_with_files(&[Path::new("settings")], 64, timeout)?;
    assert_eq!(output, [b"volume=50".to_vec()]);
    assert!(!data.try_exists()?);
    assert_eq!(control.network_state()?, NetworkState::Stopped);
    assert_eq!(control.exit_reason()?, reason);
    Ok(())
}
