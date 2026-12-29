use std::io::{self, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use std::{env, fs};

use honeycomb_core::SandboxSession;
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};

use super::network::expect_blocked;
use crate::{
    DesktopMode, ExitReason, ProcessPolicy, WindowsSandbox, WindowsSession, process, token,
};

const TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const ROLE: &str = "HONEYCOMB_TEST_ROLE";

pub(super) fn spawn(role: &str) -> io::Result<Child> {
    Command::new(env::current_exe()?)
        .args(env::args_os().skip(1))
        .env(ROLE, role)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
}

pub(super) fn wait_ready(session: &WindowsSession) -> io::Result<()> {
    let ready = session.paths().writable_session.join("ready");
    let end = Instant::now() + TIMEOUT;
    while !ready.try_exists()? {
        assert_eq!(session.wait_for_exit(Duration::from_millis(10))?, None);
        if Instant::now() >= end {
            return Err(io::ErrorKind::TimedOut.into());
        }
    }
    Ok(())
}

fn run_parent() -> io::Result<()> {
    let child = spawn("child")?;
    while !Path::new("exit").try_exists()? {
        assert!(!process::exited(&child, 10)?);
    }
    Ok(())
}

pub(super) fn idle_child() -> io::Result<()> {
    if env::var_os(ROLE).is_none() {
        return run_parent();
    }
    fs::write("../data/child", std::process::id().to_le_bytes())?;
    fs::write("../data/ready", [])?;
    std::thread::sleep(TIMEOUT * 3);
    Ok(())
}

fn run_tree() -> io::Result<()> {
    match env::var(ROLE).as_deref() {
        Err(env::VarError::NotPresent) => return run_parent(),
        Ok("child") => {
            fs::write("../data/child", std::process::id().to_le_bytes())?;
            spawn("leaf")?.wait()?;
        }
        Ok("leaf") => {
            fs::write("../data/leaf", std::process::id().to_le_bytes())?;
            assert!(spawn("extra").is_err());
            let target = fs::read_to_string("target")?
                .parse()
                .map_err(io::Error::other)?;
            expect_blocked(target)?;
            // Export cannot open this file while the grandchild is alive.
            let mut output = fs::File::options()
                .create_new(true)
                .write(true)
                .share_mode(0)
                .open("../data/output")?;
            output.write_all(b"result")?;
            fs::write("../data/ready", [])?;
            std::thread::sleep(TIMEOUT * 3);
        }
        _ => panic!("Unexpected descendant"),
    }
    Ok(())
}

pub(super) fn descendant(session: &WindowsSession, role: &str) -> io::Result<OwnedHandle> {
    let bytes = fs::read(session.paths().writable_session.join(role))?;
    let pid = u32::from_le_bytes(bytes.try_into().map_err(|_| io::ErrorKind::InvalidData)?);
    // SAFETY: Only query and wait for the probe. Never terminate a process by PID.
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: OpenProcess returned an owned process handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

#[test]
fn descendants_stop_on_request_and_before_export() -> io::Result<()> {
    if process::probe::is_child() {
        return run_tree();
    }

    let sandbox = WindowsSandbox::new("tests", DesktopMode::Hidden)?
        .with_process_policy(ProcessPolicy::Tree { max_processes: 3 })?
        .with_resource_limits(512, 80)?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    for stop in [true, false] {
        let client = sandbox
            .suspend(process::probe::stage)
            .map_err(io::Error::other)?;
        let build = client.session.paths().read_only_build.to_owned();
        fs::write(build.join("target"), listener.local_addr()?.to_string())?;
        let mut session = client.start().map_err(io::Error::other)?;
        wait_ready(&session)?;
        let children = [
            descendant(&session, "child")?,
            descendant(&session, "leaf")?,
        ];
        let job = session.job.as_ref().ok_or(io::ErrorKind::NotFound)?;
        for child in &children {
            sandbox.limits.verify(&job.handle, child)?;
            token::verify_descendant(child, &session.process)?;
            assert!(!process::exited(child, 0)?);
        }

        let control = session.control()?;
        if stop {
            control.request_stop()?;
            for child in &children {
                assert!(process::exited(child, process::STOP_TIMEOUT_MS)?);
            }
            session.stop()?;
            assert_eq!(control.exit_reason()?, Some(ExitReason::Stopped));
        } else {
            fs::write(build.join("exit"), [])?;
            let output = session.finish_with_files(&[Path::new("output")], 6, TIMEOUT)?;
            assert_eq!(output, [b"result"]);
            assert!(matches!(control.exit_reason()?, Some(ExitReason::Exited(s)) if s.success()));
        }
        for child in &children {
            assert!(process::exited(child, 0)?);
        }
        assert!(!build.try_exists()?);
    }
    Ok(())
}

#[test]
fn export_rejects_a_process_created_during_shutdown() -> io::Result<()> {
    if process::probe::is_child() {
        return idle_child();
    }

    let client = WindowsSandbox::new("tests", DesktopMode::Hidden)?
        .with_process_policy(ProcessPolicy::Tree { max_processes: 2 })?
        .suspend(process::probe::stage)
        .map_err(io::Error::other)?;
    // Force the snapshot before the new child joins, without depending on CPU timing.
    client
        .session
        .job
        .as_ref()
        .ok_or(io::ErrorKind::NotFound)?
        .capture_members();
    let session = client.start().map_err(io::Error::other)?;
    wait_ready(&session)?;
    let build = session.paths().read_only_build.to_owned();
    let child = descendant(&session, "child")?;
    fs::write(build.join("exit"), [])?;
    assert!(process::exited(&child, process::STOP_TIMEOUT_MS)?);
    let result = session.finish_with_files(&[Path::new("ready")], 1, TIMEOUT);
    assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::PermissionDenied));
    assert!(!build.try_exists()?);
    Ok(())
}

#[test]
fn rejects_invalid_tree_limits_and_headless_clients() -> io::Result<()> {
    for (desktop, max_processes) in [
        (DesktopMode::Hidden, 0),
        (DesktopMode::Hidden, 1),
        (DesktopMode::Hidden, 257),
        (DesktopMode::Headless, 2),
    ] {
        let result = WindowsSandbox::new("tests", desktop)?
            .with_process_policy(ProcessPolicy::Tree { max_processes });
        assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::InvalidInput));
    }
    Ok(())
}
