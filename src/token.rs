use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{HANDLE, LocalFree};
use windows_sys::Win32::Globalization::lstrlenW;
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{
    EqualSid, GetTokenInformation, IsWellKnownSid, PSID, SECURITY_MAX_SID_SIZE,
    TOKEN_APPCONTAINER_INFORMATION, TOKEN_ELEVATION, TOKEN_GROUPS, TOKEN_INFORMATION_CLASS,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER, TokenAppContainerSid, TokenCapabilities,
    TokenElevation, TokenIntegrityLevel, TokenIsAppContainer, TokenUIAccess, TokenUser,
    WinLowLabelSid, WinUntrustedLabelSid,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::{check, profile::ProfileSid, win32_size};

// GetTokenInformation stores the SID in the same buffer as its header.
#[repr(C)]
struct WithSid<T> {
    info: T,
    sid: [u8; SECURITY_MAX_SID_SIZE as usize],
}

impl<T: Default> WithSid<T> {
    fn new() -> Self {
        Self {
            info: T::default(),
            sid: [0; SECURITY_MAX_SID_SIZE as usize],
        }
    }
}

fn open(process: HANDLE) -> io::Result<OwnedHandle> {
    let mut handle = null_mut();
    // SAFETY: Both callers keep the process alive through OpenProcessToken.
    check(unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut handle) })?;
    // SAFETY: Success transfers a new token handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

// The output must match the class and stay in place while its SID is in use.
unsafe fn query<T>(
    token: &OwnedHandle,
    class: TOKEN_INFORMATION_CLASS,
    output: &mut T,
) -> io::Result<()> {
    let mut size = 0;
    // SAFETY: The caller selects the output type. Windows rejects undersized buffers.
    check(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
            std::ptr::from_mut(output).cast(),
            win32_size(size_of::<T>())?,
            &raw mut size,
        )
    })
}

pub(crate) fn current_user_sid() -> io::Result<String> {
    let mut user = WithSid::<TOKEN_USER>::new();
    // SAFETY: The process pseudo-handle is always valid. The SID stays in user.
    unsafe {
        let token = open(GetCurrentProcess())?;
        query(&token, TokenUser, &mut user)?;
        sid_string(user.info.User.Sid)
    }
}

pub(crate) fn package_sid(sid: &ProfileSid) -> io::Result<String> {
    // SAFETY: The profile owns the SID through conversion.
    unsafe { sid_string(sid.as_ptr()) }
}

unsafe fn sid_string(sid: PSID) -> io::Result<String> {
    let mut buffer = null_mut();
    // SAFETY: The caller holds a valid SID. Conversion returns a terminated local allocation.
    unsafe {
        check(ConvertSidToStringSidW(sid, &raw mut buffer))?;
        let length = lstrlenW(buffer).cast_unsigned() as usize;
        let text = String::from_utf16(std::slice::from_raw_parts(buffer, length));
        LocalFree(buffer.cast());
        text.map_err(io::Error::other)
    }
}

pub(crate) fn verify(process: &OwnedHandle, sid: &ProfileSid) -> io::Result<()> {
    // SAFETY: The profile owns the SID for the duration of verification.
    unsafe { verify_sid(process, sid.as_ptr()) }
}

#[cfg(test)]
pub(crate) fn verify_descendant(process: &OwnedHandle, root: &OwnedHandle) -> io::Result<()> {
    let token = open(root.as_raw_handle())?;
    let mut identity = WithSid::<TOKEN_APPCONTAINER_INFORMATION>::new();
    // SAFETY: The queried SID stays in identity until verification completes.
    unsafe {
        query(&token, TokenAppContainerSid, &mut identity)?;
        if identity.info.TokenAppContainer.is_null() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        verify_sid(process, identity.info.TokenAppContainer)
    }
}

unsafe fn verify_sid(process: &OwnedHandle, expected: PSID) -> io::Result<()> {
    let token = open(process.as_raw_handle())?;
    let mut isolated = 0u32;
    let mut ui_access = 0u32;
    let mut elevation = TOKEN_ELEVATION::default();
    let mut integrity = WithSid::<TOKEN_MANDATORY_LABEL>::new();
    let mut identity = WithSid::<TOKEN_APPCONTAINER_INFORMATION>::new();
    let mut capabilities = TOKEN_GROUPS::default();
    // SAFETY: Outputs match their classes. An oversized capability list fails the query.
    unsafe {
        query(&token, TokenIsAppContainer, &mut isolated)?;
        query(&token, TokenUIAccess, &mut ui_access)?;
        query(&token, TokenElevation, &mut elevation)?;
        query(&token, TokenIntegrityLevel, &mut integrity)?;
        query(&token, TokenAppContainerSid, &mut identity)?;
        query(&token, TokenCapabilities, &mut capabilities)?;
    }

    let label = integrity.info.Label.Sid;
    // SAFETY: TokenIntegrityLevel returned this SID in the live integrity buffer.
    let low = !label.is_null()
        && unsafe {
            IsWellKnownSid(label, WinLowLabelSid) != 0
                || IsWellKnownSid(label, WinUntrustedLabelSid) != 0
        };
    if !low || ui_access != 0 || elevation.TokenIsElevated != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Unexpected client privilege level",
        ));
    }

    let actual = identity.info.TokenAppContainer;
    if isolated == 0 || capabilities.GroupCount != 0 || actual.is_null()
        // SAFETY: The caller holds expected and identity owns the queried SID.
        || unsafe { EqualSid(actual, expected) } == 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Unexpected client token",
        ));
    }
    Ok(())
}
