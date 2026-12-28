use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use std::time::{Duration, Instant};

use honeycomb_core::{PresentationResult, guard as protocol};
use windows_sys::Win32::Foundation::{DuplicateHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::JobObjects::IsProcessInJob;
use windows_sys::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTSGetActiveConsoleSessionId,
};
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_READOBJECTS, DESKTOP_SWITCHDESKTOP, GetThreadDesktop,
    GetUserObjectInformationW, HDESK, OpenDesktopW, SwitchDesktop, UOI_IO, UOI_NAME,
};
use windows_sys::Win32::System::Threading::{
    EVENT_MODIFY_STATE, GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, OpenProcess,
    PROCESS_DUP_HANDLE, PROCESS_SYNCHRONIZE, SetEvent, WaitForMultipleObjects,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION};

use crate::shortcut;

const POLL: u32 = 50;

pub(super) fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

struct Desktops {
    original: HDESK,
    private: HDESK,
}

fn active(desktop: HDESK) -> io::Result<bool> {
    let mut value = 0i32;
    // SAFETY: UOI_IO writes one BOOL into the four-byte buffer.
    check(unsafe {
        GetUserObjectInformationW(desktop, UOI_IO, (&raw mut value).cast(), 4, null_mut())
    })?;
    Ok(value != 0)
}

impl Desktops {
    fn open(name: &[u16]) -> io::Result<Self> {
        // SAFETY: The guard thread never changes its own desktop. Only the private handle is owned.
        unsafe {
            let original = GetThreadDesktop(GetCurrentThreadId());
            if original.is_null() || !active(original)? {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let private = OpenDesktopW(
                name.as_ptr(),
                0,
                0,
                DESKTOP_READOBJECTS | DESKTOP_SWITCHDESKTOP,
            );
            if private.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { original, private })
        }
    }

    fn require_local_console(&self) -> io::Result<()> {
        let mut name = [0u16; 8];
        let mut in_job = 0;
        // SAFETY: Both outputs are writable. A null job tests membership in any job.
        unsafe {
            check(IsProcessInJob(
                GetCurrentProcess(),
                null_mut(),
                &raw mut in_job,
            ))?;
            check(GetUserObjectInformationW(
                self.original,
                UOI_NAME,
                name.as_mut_ptr().cast(),
                u32::try_from(size_of_val(&name)).map_err(io::Error::other)?,
                null_mut(),
            ))?;
        }
        // A parent job may kill the guard when the host dies.
        if in_job != 0
            || !local_console()?
            || !name.into_iter().eq("Default".encode_utf16().chain([0]))
        {
            return Err(io::ErrorKind::Unsupported.into());
        }
        shortcut::require_keyboard()
    }

    fn enter(&self) -> io::Result<()> {
        if !active(self.original)? || active(self.private)? {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        // SAFETY: The owned handle includes DESKTOP_SWITCHDESKTOP.
        check(unsafe { SwitchDesktop(self.private) })
    }

    fn restore(&self) -> io::Result<()> {
        while !active(self.original)? {
            // Winlogon owns secure attention. Wait for Windows to return input first.
            if active(self.private)? {
                // SAFETY: The original desktop belongs to this live thread.
                if unsafe { SwitchDesktop(self.original) } != 0 {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(POLL.into()));
        }
        Ok(())
    }
}

impl Drop for Desktops {
    fn drop(&mut self) {
        // SAFETY: No thread attaches to this particular handle.
        unsafe { CloseDesktop(self.private) };
    }
}

fn local_console() -> io::Result<bool> {
    let mut session = 0;
    // SAFETY: The current process has a session ID and the output is writable.
    unsafe {
        check(ProcessIdToSessionId(
            GetCurrentProcessId(),
            &raw mut session,
        ))?;
        Ok(session != 0
            && session == WTSGetActiveConsoleSessionId()
            && GetSystemMetrics(SM_REMOTESESSION) == 0)
    }
}

fn open_host(pid: u32, access: u32) -> io::Result<OwnedHandle> {
    // SAFETY: Only a successful OpenProcess transfers a process handle.
    unsafe {
        let raw = OpenProcess(access, 0, pid);
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(raw))
    }
}

fn duplicate(owner: &OwnedHandle, value: &str, access: u32) -> io::Result<OwnedHandle> {
    let source = value.parse::<usize>().map_err(io::Error::other)?;
    let mut handle = null_mut();
    // SAFETY: Windows validates the remote handle. Only the duplicate is owned here.
    unsafe {
        check(DuplicateHandle(
            owner.as_raw_handle(),
            source as HANDLE,
            GetCurrentProcess(),
            &raw mut handle,
            access,
            0,
            0,
        ))?;
        Ok(OwnedHandle::from_raw_handle(handle))
    }
}

fn wait(handles: &[HANDLE], timeout: u32) -> io::Result<Option<HANDLE>> {
    let count = u32::try_from(handles.len()).map_err(io::Error::other)?;
    // SAFETY: The owner, process and event handles remain open throughout the wait.
    let result = unsafe { WaitForMultipleObjects(count, handles.as_ptr(), 0, timeout) };
    match result {
        WAIT_TIMEOUT => Ok(None),
        index if index < WAIT_OBJECT_0 + count => {
            Ok(Some(handles[(index - WAIT_OBJECT_0) as usize]))
        }
        _ => Err(io::Error::last_os_error()),
    }
}

fn interruption(signal: HANDLE, client: HANDLE) -> PresentationResult {
    if signal == client {
        PresentationResult::Exited
    } else {
        PresentationResult::Dismissed
    }
}

fn monitor(
    desktops: &Desktops,
    handles: &[HANDLE],
    mut keyboard: Option<shortcut::Listener>,
    timeout: u32,
) -> io::Result<PresentationResult> {
    let start = Instant::now();
    loop {
        if !active(desktops.private)?
            || keyboard.as_mut().is_some_and(shortcut::Listener::returning)
            || (keyboard.is_some() && !local_console()?)
        {
            return Ok(PresentationResult::EmergencyReturn);
        }
        let delay = if timeout == u32::MAX {
            POLL
        } else {
            let elapsed = u32::try_from(start.elapsed().as_millis()).unwrap_or(u32::MAX);
            if elapsed >= timeout {
                return Ok(PresentationResult::TimedOut);
            }
            POLL.min(timeout - elapsed)
        };
        if let Some(signal) = wait(handles, delay)? {
            return Ok(interruption(signal, handles[0]));
        }
    }
}

pub(super) fn run() -> io::Result<PresentationResult> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [
        version,
        name,
        pid,
        client,
        dismiss,
        cancel,
        ready,
        commit,
        timeout,
        key,
    ] = args.as_slice()
    else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let id = name
        .strip_prefix("Honeycomb-")
        .ok_or(io::ErrorKind::InvalidInput)?;
    let timeout = timeout.parse::<u32>().map_err(io::Error::other)?;
    if version != protocol::VERSION
        || timeout == 0
        || id.len() != 32
        || !id.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let shortcut = protocol::shortcut(key.parse().map_err(io::Error::other)?, timeout)?;
    let pid = pid.parse().map_err(io::Error::other)?;
    let source = open_host(pid, PROCESS_DUP_HANDLE)?;
    let client = duplicate(&source, client, PROCESS_SYNCHRONIZE)?;
    let dismiss = duplicate(&source, dismiss, PROCESS_SYNCHRONIZE)?;
    let cancel = duplicate(&source, cancel, PROCESS_SYNCHRONIZE)?;
    let ready = duplicate(&source, ready, EVENT_MODIFY_STATE)?;
    let commit = duplicate(&source, commit, PROCESS_SYNCHRONIZE)?;
    // Retain only synchronization rights while the private desktop is visible.
    let owner = open_host(pid, PROCESS_SYNCHRONIZE)?;
    drop(source);
    let name: Vec<_> = name.encode_utf16().chain([0]).collect();
    let desktops = Desktops::open(&name)?;
    let mut listener = if let Some(key) = shortcut {
        desktops.require_local_console()?;
        Some(shortcut::Listener::start(name, key)?)
    } else {
        None
    };
    let handles = [
        client.as_raw_handle(),
        owner.as_raw_handle(),
        dismiss.as_raw_handle(),
        cancel.as_raw_handle(),
        commit.as_raw_handle(),
    ];
    // SAFETY: The host keeps its readiness event alive through startup.
    check(unsafe { SetEvent(ready.as_raw_handle()) })?;
    let signal = wait(&handles, protocol::STARTUP_MS)?.ok_or(io::ErrorKind::TimedOut)?;
    if signal != commit.as_raw_handle() {
        return Ok(interruption(signal, client.as_raw_handle()));
    }
    let stops = &handles[..handles.len() - 1];
    if let Some(keyboard) = &mut listener {
        desktops.require_local_console()?;
        if keyboard.returning() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        // The host or client may have exited during device enumeration.
        if let Some(signal) = wait(stops, 0)? {
            return Ok(interruption(signal, client.as_raw_handle()));
        }
    }
    desktops.enter()?;
    let result = monitor(&desktops, stops, listener, timeout);
    desktops.restore()?;
    result
}
