use std::fs;
use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::ptr::null_mut;
use std::time::{Duration, Instant};

use honeycomb_core::SandboxSession;
use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_CHILD_PROCESS_BLOCKED,
};
use windows_sys::Win32::System::Threading::{CREATE_SUSPENDED, GetCurrentProcess};

use crate::{WindowsSession, check, process};

#[test]
fn client_cannot_start_a_child_process() -> io::Result<()> {
    let mut command = Command::new(process::probe::path()?);
    if process::probe::is_child() {
        let error = command
            .status()
            .err()
            .ok_or_else(|| io::Error::other("Child process started"))?;
        assert_eq!(
            error.raw_os_error(),
            Some(ERROR_CHILD_PROCESS_BLOCKED.cast_signed())
        );
        return fs::write("../data/checked", []);
    }

    assert!(command.status()?.success());
    super::run_probe(super::current_test()?)
}

#[test]
fn owner_loss_terminates_suspended_client() -> io::Result<()> {
    lose_owner(super::probe()?.session)
}

#[test]
fn owner_loss_terminates_running_client() -> io::Result<()> {
    let timeout = Duration::from_millis(process::STOP_TIMEOUT_MS.into());
    if process::probe::is_child() {
        fs::create_dir("../data/ready")?;
        // Bound the probe lifetime even if kill-on-close regresses.
        std::thread::sleep(timeout * 3);
        fs::create_dir("../data/expired")?;
        return Ok(());
    }

    let session = super::current_test()?.start().map_err(io::Error::other)?;
    let ready = session.paths().writable_session.join("ready");
    let deadline = Instant::now() + timeout;
    while !ready.try_exists()? {
        assert!(
            !process::exited(&session.process, 10)?,
            "Client exited before signalling readiness"
        );
        assert!(Instant::now() < deadline, "Client did not signal readiness");
    }
    lose_owner(session)
}

fn lose_owner(mut session: WindowsSession) -> io::Result<()> {
    let job = session
        .job
        .take()
        .ok_or_else(|| io::Error::other("Missing job"))?;
    let mut owner = Command::new(std::env::current_exe()?)
        .creation_flags(CREATE_SUSPENDED)
        .spawn()?;

    let mut remote = null_mut();
    // SAFETY: Both processes and the job are live. The suspended owner receives
    // the only remaining job handle once the local copy is closed.
    let transfer = check(unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            job.handle.as_raw_handle(),
            owner.as_raw_handle(),
            &raw mut remote,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    });
    drop(job);
    let before = process::exited(&session.process, 0);
    owner.kill()?;
    owner.wait()?;
    transfer?;
    assert!(!before?);
    assert!(process::exited(&session.process, process::STOP_TIMEOUT_MS)?);
    assert!(
        !session
            .paths()
            .writable_session
            .join("expired")
            .try_exists()?
    );
    assert!(session.try_wait()?.is_some());
    Ok(())
}

#[test]
fn rejects_invalid_resource_limits() -> io::Result<()> {
    for (memory, cpu) in [(0, 50), (512, 0), (512, 101)] {
        let result = super::sandbox()?.with_resource_limits(memory, cpu);
        assert!(matches!(result, Err(err) if err.kind() == io::ErrorKind::InvalidInput));
    }
    Ok(())
}

#[test]
fn memory_limit_rejects_excess_commit() -> io::Result<()> {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
    };
    if process::probe::is_child() {
        // SAFETY: Reserve private committed pages, never touch them, and release the allocation.
        unsafe {
            let allocation = VirtualAlloc(
                std::ptr::null(),
                1024 * 1024,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
            );
            assert!(!allocation.is_null());
            check(VirtualFree(allocation, 0, MEM_RELEASE))?;
            let denied = VirtualAlloc(
                std::ptr::null(),
                256 * 1024 * 1024,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
            );
            if !denied.is_null() {
                VirtualFree(denied, 0, MEM_RELEASE);
                return Err(io::Error::other("Memory cap not enforced"));
            }
        }
        return fs::write("../data/checked", []);
    }
    let client = super::sandbox()?
        .with_resource_limits(128, 35)?
        .suspend(process::probe::stage)
        .map_err(io::Error::other)?;
    super::run_probe(client)
}

#[test]
fn changed_ui_limits_abort_start() -> io::Result<()> {
    use windows_sys::Win32::System::JobObjects::{
        JOB_OBJECT_UILIMIT_HANDLES, JOBOBJECT_BASIC_UI_RESTRICTIONS, JobObjectBasicUIRestrictions,
        SetInformationJobObject,
    };
    let client = super::probe()?;
    let process = client.session.process.try_clone()?;
    let job = client.session.job.as_ref().ok_or(io::ErrorKind::NotFound)?;
    let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
        UIRestrictionsClass: JOB_OBJECT_UILIMIT_HANDLES,
    };
    // SAFETY: Only this suspended probe belongs to the test job.
    check(unsafe {
        SetInformationJobObject(
            job.handle.as_raw_handle(),
            JobObjectBasicUIRestrictions,
            (&raw const ui).cast(),
            crate::win32_size(size_of_val(&ui))?,
        )
    })?;
    assert!(matches!(
        client.start(),
        Err(honeycomb_core::SandboxError::PolicyDenied(_))
    ));
    assert!(process::exited(&process, 0)?);
    Ok(())
}

pub(in crate::session) fn disable_cpu_limit(job: &OwnedHandle) -> io::Result<()> {
    use windows_sys::Win32::System::JobObjects::{
        JOBOBJECT_CPU_RATE_CONTROL_INFORMATION, JobObjectCpuRateControlInformation,
        SetInformationJobObject,
    };
    let disabled = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION::default();
    // SAFETY: Disable rate control only for the suspended probe's job.
    check(unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectCpuRateControlInformation,
            (&raw const disabled).cast(),
            crate::win32_size(size_of_val(&disabled))?,
        )
    })
}
