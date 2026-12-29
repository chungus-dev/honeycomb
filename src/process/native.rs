use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::ExitStatusExt;
use std::path::Path;
use std::process::ExitStatus;
use std::ptr::{from_ref, null, null_mut};

use windows_sys::Win32::Foundation::{MAX_PATH, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::Security::SECURITY_CAPABILITIES;
use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
    DETACHED_PROCESS, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, PROCESS_INFORMATION,
    ResumeThread, STARTUPINFOEXW, STARTUPINFOW, WaitForSingleObject,
};

use super::{Command, attributes::Attributes, mitigations};
use crate::{
    check,
    desktop::{Desktop, DesktopMode},
    job,
    profile::ProfileSid,
    token,
};

pub(crate) fn verify(
    process: &OwnedHandle,
    job: &OwnedHandle,
    limits: job::Limits,
    sid: &ProfileSid,
    headless: bool,
) -> io::Result<()> {
    limits.verify(job, process)?;
    mitigations::verify(process, headless, limits.processes)?;
    token::verify(process, sid)
}

pub(super) fn system_root() -> io::Result<Vec<u16>> {
    let mut root = vec![0u16; MAX_PATH as usize];
    loop {
        // SAFETY: The buffer holds the supplied number of UTF-16 code units.
        let length = unsafe {
            GetSystemWindowsDirectoryW(root.as_mut_ptr(), crate::win32_size(root.len())?)
        } as usize;
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        if length < root.len() {
            root.truncate(length);
            return Ok(root);
        }
        root.resize(length + 1, 0);
    }
}

impl Command {
    pub(crate) fn spawn_guard(mut self, directory: &Path) -> io::Result<OwnedHandle> {
        let directory: Vec<_> = directory.as_os_str().encode_wide().chain([0]).collect();
        let startup = STARTUPINFOW {
            cb: crate::win32_size(size_of::<STARTUPINFOW>())?,
            ..Default::default()
        };
        let environment: Vec<_> = "SystemRoot="
            .encode_utf16()
            .chain(system_root()?)
            .chain([0, 0])
            .collect();
        let mut info = PROCESS_INFORMATION::default();
        // SAFETY: All strings are terminated and the guard inherits no host handles.
        check(unsafe {
            CreateProcessW(
                self.application.as_ptr(),
                self.line.as_mut_ptr(),
                null(),
                null(),
                0,
                CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
                environment.as_ptr().cast(),
                directory.as_ptr(),
                &raw const startup,
                &raw mut info,
            )
        })?;
        // SAFETY: Successful creation transfers both handles to the caller.
        unsafe {
            drop(OwnedHandle::from_raw_handle(info.hThread));
            Ok(OwnedHandle::from_raw_handle(info.hProcess))
        }
    }

    pub(crate) fn spawn(
        mut self,
        sid: &ProfileSid,
        job: &OwnedHandle,
        directory: &Path,
        local_data: &Path,
        mode: &DesktopMode,
        processes: crate::ProcessPolicy,
    ) -> io::Result<(OwnedHandle, OwnedHandle, Option<Desktop>)> {
        let mut desktop = Desktop::create(sid, mode)?;
        let directory: Vec<_> = directory.as_os_str().encode_wide().chain([0]).collect();
        let security = SECURITY_CAPABILITIES {
            AppContainerSid: sid.as_ptr(),
            ..Default::default()
        };
        let job_handle = job.as_raw_handle();
        let policy = mitigations::creation_policy(matches!(mode, DesktopMode::Headless));
        let mut attributes = Attributes::new(&security, &job_handle, &policy, processes)?;
        let startup = STARTUPINFOEXW {
            StartupInfo: STARTUPINFOW {
                lpDesktop: desktop.as_mut().map_or(null_mut(), |d| d.name.as_mut_ptr()),
                cb: crate::win32_size(size_of::<STARTUPINFOEXW>())?,
                ..Default::default()
            },
            lpAttributeList: attributes.as_ptr(),
        };
        let mut info = PROCESS_INFORMATION::default();
        // Windows derives the AppContainer's own storage and temp paths from LOCALAPPDATA.
        let environment: Vec<u16> = "LOCALAPPDATA="
            .encode_utf16()
            .chain(local_data.as_os_str().encode_wide())
            .chain([0])
            .chain("SystemRoot=".encode_utf16())
            .chain(system_root()?)
            .chain([0, 0])
            .collect();
        // SAFETY: Paths, desktop name and environment are terminated. The attribute values,
        // extended startup structure and output storage live through CreateProcessW.
        check(unsafe {
            CreateProcessW(
                self.application.as_ptr(),
                self.line.as_mut_ptr(),
                null(),
                null(),
                0,
                DETACHED_PROCESS
                    | CREATE_SUSPENDED
                    | CREATE_UNICODE_ENVIRONMENT
                    | EXTENDED_STARTUPINFO_PRESENT,
                environment.as_ptr().cast(),
                directory.as_ptr(),
                from_ref(&startup).cast(),
                &raw mut info,
            )
        })?;

        // SAFETY: Successful creation transfers both distinct handles to the caller.
        Ok(unsafe {
            (
                OwnedHandle::from_raw_handle(info.hProcess),
                OwnedHandle::from_raw_handle(info.hThread),
                desktop,
            )
        })
    }
}

pub(crate) const STOP_TIMEOUT_MS: u32 = 10_000;

pub(crate) fn exited(process: &impl AsRawHandle, timeout_ms: u32) -> io::Result<bool> {
    // SAFETY: The process or worker thread stays open for the entire wait.
    match unsafe { WaitForSingleObject(process.as_raw_handle(), timeout_ms) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        _ => Err(io::Error::last_os_error()),
    }
}

pub(crate) fn wait_status(
    process: &OwnedHandle,
    timeout_ms: u32,
) -> io::Result<Option<ExitStatus>> {
    // STILL_ACTIVE is also a valid exit code. Check the handle first.
    if !exited(process, timeout_ms)? {
        return Ok(None);
    }

    let mut code = 0;
    // SAFETY: The process handle is live and code is writable.
    check(unsafe { GetExitCodeProcess(process.as_raw_handle(), &raw mut code) })?;
    Ok(Some(ExitStatus::from_raw(code)))
}

pub(crate) fn resume(thread: &OwnedHandle) -> io::Result<()> {
    // SAFETY: The caller owns the primary thread returned by CreateProcessW.
    match unsafe { ResumeThread(thread.as_raw_handle()) } {
        1 => Ok(()),
        u32::MAX => Err(io::Error::last_os_error()),
        _ => Err(io::Error::other("Unexpected primary thread suspend count")),
    }
}
