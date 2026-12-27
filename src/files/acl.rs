use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    SECURITY_ATTRIBUTES,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, FILE_DELETE_CHILD, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_TRAVERSE,
    GetVolumeInformationByHandleW,
};
use windows_sys::Win32::System::SystemServices::FILE_PERSISTENT_ACLS;

use super::path;
use crate::{check, profile::ProfileSid, token};

const PRIVATE_INFO: u32 = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;

pub(crate) struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    pub(crate) fn parse(sddl: &str) -> io::Result<Self> {
        let text: Vec<_> = sddl.encode_utf16().chain([0]).collect();
        let mut descriptor = null_mut();
        // SAFETY: The input is terminated and the output receives a local allocation.
        check(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &raw mut descriptor,
                null_mut(),
            )
        })?;
        Ok(Self(descriptor))
    }

    pub(crate) fn attributes(&self) -> io::Result<SECURITY_ATTRIBUTES> {
        Ok(SECURITY_ATTRIBUTES {
            nLength: crate::win32_size(size_of::<SECURITY_ATTRIBUTES>())?,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        })
    }

    fn read(directory: &File) -> io::Result<Self> {
        let mut descriptor = null_mut();
        // SAFETY: The handle has READ_CONTROL. Only the complete descriptor is requested.
        let error = unsafe {
            GetSecurityInfo(
                directory.as_raw_handle(),
                SE_FILE_OBJECT,
                PRIVATE_INFO,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                &raw mut descriptor,
            )
        };
        if error != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(error.cast_signed()));
        }
        Ok(Self(descriptor))
    }

    fn owner_and_dacl(&self) -> io::Result<Vec<u16>> {
        let mut buffer = null_mut();
        let mut length = 0;
        // SAFETY: The descriptor is valid. Windows returns a local UTF-16 allocation.
        unsafe {
            check(ConvertSecurityDescriptorToStringSecurityDescriptorW(
                self.0,
                SDDL_REVISION_1,
                PRIVATE_INFO,
                &raw mut buffer,
                &raw mut length,
            ))?;
            let text = std::slice::from_raw_parts(buffer, length as usize).to_vec();
            LocalFree(buffer.cast());
            Ok(text)
        }
    }

    fn open_verified(&self, path: &Path) -> io::Result<File> {
        let directory = path::directory(path)?;
        if Descriptor::read(&directory)?.owner_and_dacl()? != self.owner_and_dacl()? {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Unexpected session directory owner or permissions",
            ));
        }
        Ok(directory)
    }

    fn create(&self, path: &Path) -> io::Result<File> {
        let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        let attributes = self.attributes()?;
        // SAFETY: Both the descriptor and terminated path outlive the call.
        check(unsafe { CreateDirectoryW(name.as_ptr(), &raw const attributes) })?;
        self.open_verified(path)
            .map_err(|error| crate::cleanup::report(error, std::fs::remove_dir(path)))
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: Both constructors transfer one LocalFree allocation.
        unsafe { LocalFree(self.0) };
    }
}

pub(super) struct Permissions {
    base_sddl: String,
    private: Descriptor,
}

impl Permissions {
    pub(super) fn current() -> io::Result<Self> {
        let user = token::current_user_sid()?;
        // OWNER RIGHTS suppresses implicit WRITE_DAC for the file owner.
        let base_sddl = format!("O:{user}D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;{user})(A;OICI;RC;;;OW)");
        let private = Descriptor::parse(&base_sddl)?;
        Ok(Self { base_sddl, private })
    }

    pub(super) fn create_private(&self, path: &Path) -> io::Result<File> {
        self.private.create(path)
    }

    pub(super) fn ensure_private(&self, path: &Path) -> io::Result<File> {
        match self.create_private(path) {
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => self.open_private(path),
            result => result,
        }
    }

    pub(super) fn open_private(&self, path: &Path) -> io::Result<File> {
        self.private.open_verified(path)
    }

    pub(super) fn layout(
        &self,
        build: &Path,
        input: &Path,
        data: &Path,
        sid: &ProfileSid,
    ) -> io::Result<()> {
        let package = token::package_sid(sid)?;
        let create = |path, grants: &str| {
            Descriptor::parse(&format!("{}{grants}", self.base_sddl))?
                .create(path)
                .map(drop)
        };
        create(build, &format!("(A;OICI;FRFX;;;{package})"))?;
        create(
            input,
            &format!("(A;CI;FRFX;;;{package})(A;OIIO;FR;;;{package})"),
        )?;

        // Only directories need traversal. New files inherit read/write and delete.
        let dirs = FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_TRAVERSE | FILE_DELETE_CHILD;
        create(
            data,
            &format!("(A;CI;0x{dirs:x};;;{package})(A;OIIO;FRFWSD;;;{package})S:(ML;OICI;NW;;;LW)"),
        )
    }
}

pub(super) fn require_persistent_acls(directory: &File) -> io::Result<()> {
    let mut flags = 0;
    // SAFETY: Only filesystem flags are requested for the open directory.
    check(unsafe {
        GetVolumeInformationByHandleW(
            directory.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            &raw mut flags,
            null_mut(),
            0,
        )
    })?;
    if flags & FILE_PERSISTENT_ACLS == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Session volume cannot enforce ACLs",
        ));
    }
    Ok(())
}
