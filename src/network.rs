use std::io;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::NetworkManagement::WindowsFirewall::NetworkIsolationGetAppContainerConfig;
use windows_sys::Win32::Security::EqualSid;
use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapFree};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_HANDLE,
    SC_MANAGER_CONNECT, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS,
};
use windows_sys::core::w;

use crate::{check, profile::ProfileSid};

/// The token has already been checked for zero capabilities. Windows maintains
/// loopback exemptions independently of that token.
pub(crate) fn verify_offline(sid: &ProfileSid) -> io::Result<()> {
    verify_services()?;
    if loopback_exempt(sid)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "AppContainer has a loopback exemption",
        ));
    }
    Ok(())
}

struct ServiceHandle(SC_HANDLE);

impl Drop for ServiceHandle {
    fn drop(&mut self) {
        // SAFETY: Each wrapper owns one successfully opened SCM handle.
        unsafe { CloseServiceHandle(self.0) };
    }
}

fn verify_services() -> io::Result<()> {
    // SAFETY: Null selects the local, active service database.
    let manager = unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT) };
    if manager.is_null() {
        return Err(io::Error::last_os_error());
    }
    let manager = ServiceHandle(manager);
    require_services(|name| {
        // SAFETY: The manager is live and both service names are static UTF-16 strings.
        let service = unsafe { OpenServiceW(manager.0, name, SERVICE_QUERY_STATUS) };
        if service.is_null() {
            return Err(io::Error::last_os_error());
        }
        let service = ServiceHandle(service);
        let mut status = SERVICE_STATUS::default();
        // SAFETY: The service handle has query rights and status is writable.
        check(unsafe { QueryServiceStatus(service.0, &raw mut status) })?;
        Ok(status.dwCurrentState)
    })
}

pub(crate) fn require_services(
    mut query: impl FnMut(*const u16) -> io::Result<u32>,
) -> io::Result<()> {
    for (name, error) in [
        (w!("BFE"), "Base Filtering Engine is not running"),
        (w!("MpsSvc"), "Windows Firewall is not running"),
    ] {
        if query(name)? != SERVICE_RUNNING {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, error));
        }
    }
    Ok(())
}

fn loopback_exempt(sid: &ProfileSid) -> io::Result<bool> {
    let mut count = 0;
    let mut entries = null_mut();
    // SAFETY: Windows initializes both outputs on success.
    let result = unsafe { NetworkIsolationGetAppContainerConfig(&raw mut count, &raw mut entries) };
    if result != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(result.cast_signed()));
    }
    if entries.is_null() {
        return if count == 0 {
            Ok(false)
        } else {
            Err(io::ErrorKind::InvalidData.into())
        };
    }

    let mut exempt = false;
    // SAFETY: The API returns count entries. Each SID and the array are separate
    // process-heap allocations. Release all entries even after a match.
    unsafe {
        let heap = GetProcessHeap();
        for index in 0..count as usize {
            let current = (*entries.add(index)).Sid;
            if current.is_null() {
                exempt = true;
                continue;
            }
            exempt |= EqualSid(current, sid.as_ptr()) != 0;
            HeapFree(heap, 0, current);
        }
        HeapFree(heap, 0, entries.cast());
    }
    Ok(exempt)
}
