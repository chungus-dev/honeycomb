use std::io;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NOT_FOUND, ERROR_PATH_NOT_FOUND};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeleteAppContainerProfile,
};
use windows_sys::Win32::Security::{FreeSid, PSID};

pub(crate) struct ProfileSid(PSID);

// SAFETY: The SID is an exclusively owned allocation. FreeSid has no thread affinity.
unsafe impl Send for ProfileSid {}

pub(crate) fn new_id() -> io::Result<u128> {
    let mut id = [0u8; 16];
    // SAFETY: The system RNG accepts a null provider and writes exactly id.len() bytes.
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            id.as_mut_ptr(),
            crate::win32_size(id.len())?,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status < 0 {
        return Err(io::Error::other(format!(
            "BCryptGenRandom failed ({status:#x})"
        )));
    }
    Ok(u128::from_le_bytes(id))
}

fn name(id: u128) -> Vec<u16> {
    format!("Honeycomb.{id:032x}")
        .encode_utf16()
        .chain([0])
        .collect()
}

pub(crate) fn create(id: u128) -> io::Result<ProfileSid> {
    let name = name(id);
    let mut sid = null_mut();
    // SAFETY: All strings are NUL-terminated. No capabilities are requested.
    let result = unsafe {
        CreateAppContainerProfile(
            name.as_ptr(),
            name.as_ptr(),
            name.as_ptr(),
            null(),
            0,
            &raw mut sid,
        )
    };
    if result < 0 {
        return Err(io::Error::other(format!(
            "CreateAppContainerProfile failed ({result:#x})"
        )));
    }
    Ok(ProfileSid(sid))
}

pub(crate) fn delete(id: u128) -> io::Result<()> {
    const WIN32_FAILURE: u32 = 0x8007_0000;
    // SAFETY: The name is terminated and derived only from a locked session record.
    let result = unsafe { DeleteAppContainerProfile(name(id).as_ptr()) };
    if result >= 0
        || [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_NOT_FOUND]
            .into_iter()
            .any(|code| result.cast_unsigned() == (WIN32_FAILURE | code))
    {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "DeleteAppContainerProfile failed ({result:#x})"
    )))
}

impl ProfileSid {
    pub(crate) const fn as_ptr(&self) -> PSID {
        self.0
    }
}

impl Drop for ProfileSid {
    fn drop(&mut self) {
        // SAFETY: CreateAppContainerProfile allocated this SID and it is freed exactly once.
        unsafe { FreeSid(self.0) };
    }
}

pub(crate) fn folder(sid: &ProfileSid) -> io::Result<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Globalization::lstrlenW;
    use windows_sys::Win32::Security::Isolation::GetAppContainerFolderPath;
    use windows_sys::Win32::System::Com::CoTaskMemFree;

    let sid: Vec<_> = crate::token::package_sid(sid)?
        .encode_utf16()
        .chain([0])
        .collect();
    let mut buffer = null_mut();
    // SAFETY: The SID string is terminated. Success transfers a CoTaskMem string.
    unsafe {
        let hr = GetAppContainerFolderPath(sid.as_ptr(), &raw mut buffer);
        if hr < 0 || buffer.is_null() {
            return Err(io::Error::other(format!(
                "GetAppContainerFolderPath failed ({hr:#x})"
            )));
        }
        let text = std::slice::from_raw_parts(buffer, lstrlenW(buffer).cast_unsigned() as usize);
        let path = std::ffi::OsString::from_wide(text);
        CoTaskMemFree(buffer.cast());
        Ok(path.into())
    }
}
