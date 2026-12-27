use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows_sys::Win32::Foundation::{ERROR_INVALID_PARAMETER, FILETIME};
use windows_sys::Win32::System::Threading::{
    GetProcessId, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE,
};

use crate::{check, process};

pub(super) type Record = [u8; 12];

pub(super) fn record(process: &OwnedHandle) -> io::Result<Record> {
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: The process handle permits queries and all outputs are distinct.
    let pid = unsafe {
        check(GetProcessTimes(
            process.as_raw_handle(),
            &raw mut created,
            &raw mut exited,
            &raw mut kernel,
            &raw mut user,
        ))?;
        GetProcessId(process.as_raw_handle())
    };
    if pid == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut record = Record::default();
    record[..4].copy_from_slice(&pid.to_le_bytes());
    record[4..8].copy_from_slice(&created.dwLowDateTime.to_le_bytes());
    record[8..].copy_from_slice(&created.dwHighDateTime.to_le_bytes());
    Ok(record)
}

pub(super) fn can_recover(saved: &Record) -> io::Result<bool> {
    let pid = u32::from_le_bytes([saved[0], saved[1], saved[2], saved[3]]);
    if pid == 0 || saved[4..] == [0; 8] {
        return Ok(false);
    }
    // SAFETY: Recovery needs only query and wait rights and never terminates a process by PID.
    let raw = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if raw.is_null() {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_INVALID_PARAMETER.cast_signed()) {
            return Ok(true);
        }
        // A protected process may have reused the PID. Leave this lease for a later pass.
        if err.kind() == io::ErrorKind::PermissionDenied {
            return Ok(false);
        }
        return Err(err);
    }
    // SAFETY: OpenProcess returned a new non-null handle.
    let process = unsafe { OwnedHandle::from_raw_handle(raw) };
    if record(&process)? != *saved {
        return Ok(true);
    }
    process::exited(&process, 0)
}
