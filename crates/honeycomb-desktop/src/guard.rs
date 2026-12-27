use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_READOBJECTS, GetThreadDesktop, GetUserObjectInformationW, HDESK,
    OpenDesktopW, SwitchDesktop, UOI_IO,
};
use windows_sys::Win32::System::Threading::{
    EVENT_MODIFY_STATE, GetCurrentThreadId, OpenEventW, OpenProcess, PROCESS_SYNCHRONIZE, SetEvent,
    WaitForSingleObject,
};

struct Desktop(HDESK);

impl Drop for Desktop {
    fn drop(&mut self) {
        // SAFETY: Only a successful OpenDesktopW transfers ownership.
        unsafe { CloseDesktop(self.0) };
    }
}

fn active(desktop: HDESK) -> io::Result<bool> {
    let mut value = 0i32;
    // SAFETY: UOI_IO writes a BOOL to the supplied four-byte buffer.
    if unsafe { GetUserObjectInformationW(desktop, UOI_IO, (&raw mut value).cast(), 4, null_mut()) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(value != 0)
}

pub(super) fn run() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [name, pid, timeout] = args.as_slice() else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let id = name
        .strip_prefix("Honeycomb-")
        .ok_or(io::ErrorKind::InvalidInput)?;
    if id.len() != 32 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let pid = pid.parse().map_err(io::Error::other)?;
    let timeout = timeout.parse::<u32>().map_err(io::Error::other)?;
    if timeout == u32::MAX {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let ready: Vec<_> = format!(r"Local\{name}").encode_utf16().chain([0]).collect();
    let target: Vec<_> = name.encode_utf16().chain([0]).collect();

    // SAFETY: Both strings are terminated. Only non-null handles acquire owners.
    let (original, private, owner, signal) = unsafe {
        let original = GetThreadDesktop(GetCurrentThreadId());
        if original.is_null() || !active(original)? {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let private = OpenDesktopW(target.as_ptr(), 0, 0, DESKTOP_READOBJECTS);
        if private.is_null() {
            return Err(io::Error::last_os_error());
        }
        let private = Desktop(private);
        let owner = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if owner.is_null() {
            return Err(io::Error::last_os_error());
        }
        let owner = OwnedHandle::from_raw_handle(owner);
        let signal = OpenEventW(EVENT_MODIFY_STATE, 0, ready.as_ptr());
        if signal.is_null() {
            return Err(io::Error::last_os_error());
        }
        (
            original,
            private,
            owner,
            OwnedHandle::from_raw_handle(signal),
        )
    };
    // SAFETY: The handles remain owned during the signal and wait.
    unsafe {
        if SetEvent(signal.as_raw_handle()) == 0 {
            return Err(io::Error::last_os_error());
        }
        drop(signal);
        match WaitForSingleObject(owner.as_raw_handle(), timeout) {
            WAIT_OBJECT_0 | WAIT_TIMEOUT => (),
            _ => return Err(io::Error::last_os_error()),
        }
    }
    // Never switch away from a different desktop, including the secure desktop.
    if active(private.0)? {
        // SAFETY: The original desktop belongs to this live thread.
        if unsafe { SwitchDesktop(original) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}
