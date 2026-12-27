use std::fs;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null;

use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_CHILD_PROCESS_BLOCKED};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, SC_MANAGER_ENUMERATE_SERVICE,
};
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    ShellExecuteExW,
};

use crate::{check, process};

#[test]
fn client_cannot_request_service_enumeration() -> io::Result<()> {
    // SAFETY: Null selects the local service manager. No services are enumerated.
    let manager = unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_ENUMERATE_SERVICE) };
    if manager.is_null() {
        let error = io::Error::last_os_error();
        if !process::probe::is_child() {
            return Err(error);
        }
        assert_eq!(
            error.raw_os_error(),
            Some(ERROR_ACCESS_DENIED.cast_signed()),
            "{error}"
        );
        return fs::write("../data/checked", []);
    }
    // SAFETY: The successful open returned one owned manager handle.
    check(unsafe { CloseServiceHandle(manager) })?;
    assert!(
        !process::probe::is_child(),
        "Client received enumeration rights"
    );
    super::run_probe(super::current_test()?)
}

fn shell_launch(path: &Path) -> io::Result<OwnedHandle> {
    let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: crate::win32_size(size_of::<SHELLEXECUTEINFOW>())?,
        fMask: SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS,
        lpFile: path.as_ptr(),
        ..Default::default()
    };
    // SAFETY: Initialize COM on this test thread before using the shell.
    let result = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
    assert!(result >= 0, "COM initialization failed: {result:#x}");
    // SAFETY: The absolute, terminated path and structure outlive the synchronous call.
    let launch = check(unsafe { ShellExecuteExW(&raw mut info) });
    // SAFETY: Balance the successful initialization on the same thread.
    unsafe { CoUninitialize() };
    launch?;
    assert!(!info.hProcess.is_null(), "Shell returned no process handle");
    // SAFETY: SEE_MASK_NOCLOSEPROCESS transfers the new process handle to the caller.
    Ok(unsafe { OwnedHandle::from_raw_handle(info.hProcess) })
}

#[test]
fn client_cannot_launch_an_executable_through_the_shell() -> io::Result<()> {
    let launch = shell_launch(&process::probe::path()?);
    if process::probe::is_child() {
        let error = launch
            .err()
            .ok_or_else(|| io::Error::other("Shell launch succeeded"))?;
        assert!(
            matches!(
                error.raw_os_error().map(i32::cast_unsigned),
                Some(ERROR_ACCESS_DENIED | ERROR_CHILD_PROCESS_BLOCKED)
            ),
            "{error}"
        );
        return fs::write("../data/checked", []);
    }

    let control = launch?;
    assert!(
        process::wait_status(&control, process::STOP_TIMEOUT_MS)?
            .is_some_and(|status| status.success())
    );
    super::run_probe(super::current_test()?)
}
