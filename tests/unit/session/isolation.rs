use honeycomb_core::SandboxSession;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::{env, fs, io};
use windows_sys::Win32::Foundation::{
    CompareObjectHandles, DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_ACCESS_DENIED,
    ERROR_FILE_NOT_FOUND, ERROR_INVALID_HANDLE, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND};
use windows_sys::Win32::System::Pipes::{CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_USERS, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_CREATED_NEW_KEY,
    REG_OPTION_VOLATILE, RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegOpenKeyExW,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE, PROCESS_TERMINATE,
    PROCESS_VM_READ, PROCESS_VM_WRITE,
};

use crate::{process, profile, win32_size};

fn inherited_event(client: &OwnedHandle, event: &OwnedHandle) -> io::Result<bool> {
    let mut copy = null_mut();
    // Inherited handles keep their value. An unrelated object can occupy the same slot.
    // SAFETY: The client is suspended and both handles remain open during the query.
    let result = unsafe {
        DuplicateHandle(
            client.as_raw_handle(),
            event.as_raw_handle(),
            GetCurrentProcess(),
            &raw mut copy,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if result == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_INVALID_HANDLE.cast_signed()) {
            return Ok(false);
        }
        return Err(error);
    }

    // SAFETY: DuplicateHandle returned a new local handle to compare with the original.
    let copy = unsafe { OwnedHandle::from_raw_handle(copy) };
    // SAFETY: Both objects are held open by the test.
    Ok(unsafe { CompareObjectHandles(event.as_raw_handle(), copy.as_raw_handle()) } != 0)
}

#[test]
fn client_cannot_use_host_process_or_inherit_handles() -> io::Result<()> {
    if process::probe::is_child() {
        let pid = u32::from_le_bytes(
            fs::read("parent")?
                .try_into()
                .map_err(|_| io::ErrorKind::InvalidData)?,
        );
        for right in [
            PROCESS_VM_READ,
            PROCESS_VM_WRITE,
            PROCESS_DUP_HANDLE,
            PROCESS_TERMINATE,
        ] {
            // SAFETY: Only request rights to this test's living parent. Never use a granted handle.
            let handle = unsafe { OpenProcess(right, 0, pid) };
            assert!(handle.is_null(), "Host process access granted: {right:#x}");
            assert_eq!(
                io::Error::last_os_error().kind(),
                io::ErrorKind::PermissionDenied
            );
        }
        return fs::write("../data/checked", []);
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: win32_size(size_of::<SECURITY_ATTRIBUTES>())?,
        bInheritHandle: 1,
        ..Default::default()
    };
    // SAFETY: The event is unnamed, manual-reset, initially clear and inheritable.
    let raw = unsafe { CreateEventW(&raw const attributes, 1, 0, null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The successful create transferred a handle to this test.
    let event = unsafe { OwnedHandle::from_raw_handle(raw) };
    let client = super::current_test()?;
    assert!(!inherited_event(&client.session.process, &event)?);
    let build = client.session.paths().read_only_build;
    fs::write(build.join("parent"), std::process::id().to_le_bytes())?;
    super::run_probe(client)
}

#[test]
fn client_cannot_write_to_a_private_host_pipe() -> io::Result<()> {
    let child = process::probe::is_child();
    let path = if child {
        fs::read_to_string("pipe")?
    } else {
        format!(r"\\.\pipe\Honeycomb-{:032x}", profile::new_id()?)
    };
    let connect = || fs::OpenOptions::new().write(true).open(&path);
    if child {
        let err = connect()
            .err()
            .ok_or_else(|| io::Error::other("Client connected to host pipe"))?;
        assert!(
            matches!(
                err.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
            ),
            "{err}"
        );
        return fs::write("../data/checked", []);
    }

    let name: Vec<_> = path.encode_utf16().chain([0]).collect();
    // SAFETY: A local-only pipe with one instance, no inherited handles and a unique name.
    let raw = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_REJECT_REMOTE_CLIENTS,
            1,
            0,
            0,
            0,
            null(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateNamedPipeW returned a new valid pipe handle.
    let _pipe = unsafe { OwnedHandle::from_raw_handle(raw) };
    let client = super::current_test()?;
    fs::write(client.session.paths().read_only_build.join("pipe"), &path)?;
    super::run_probe(client)?;
    drop(connect()?);
    Ok(())
}

fn open_key(root: HKEY, name: &str, rights: u32) -> u32 {
    let name: Vec<_> = name.encode_utf16().chain([0]).collect();
    let mut key = null_mut();
    // SAFETY: The name is terminated. Only access rights are checked.
    unsafe {
        let status = RegOpenKeyExW(root, name.as_ptr(), 0, rights, &raw mut key);
        if status == ERROR_SUCCESS {
            RegCloseKey(key);
        }
        status
    }
}

#[test]
fn client_cannot_open_private_host_registry_key() -> io::Result<()> {
    let child = process::probe::is_child();
    let id = if child {
        fs::read_to_string("key")?
    } else {
        format!("{:032x}", profile::new_id()?)
    };
    let path = format!(r"Software\Honeycomb-{id}");
    if child {
        for right in [KEY_QUERY_VALUE, KEY_SET_VALUE] {
            assert!(matches!(
                open_key(HKEY_CURRENT_USER, &path, right),
                ERROR_ACCESS_DENIED | ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND
            ));
        }
        return fs::write("../data/checked", []);
    }

    let client = super::current_test()?;
    fs::write(client.session.paths().read_only_build.join("key"), id)?;
    let mut key = null_mut();
    let name: Vec<_> = path.encode_utf16().chain([0]).collect();
    let mut disposition = 0;
    // SAFETY: The probe creates only an empty volatile test key. Both outputs are writable.
    unsafe {
        assert_eq!(
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                name.as_ptr(),
                0,
                null(),
                REG_OPTION_VOLATILE,
                KEY_QUERY_VALUE | KEY_SET_VALUE,
                null(),
                &raw mut key,
                &raw mut disposition
            ),
            ERROR_SUCCESS
        );
        RegCloseKey(key);
    }
    assert_eq!(disposition, REG_CREATED_NEW_KEY);
    let result = super::run_probe(client);
    let control = open_key(HKEY_CURRENT_USER, &path, KEY_QUERY_VALUE | KEY_SET_VALUE);
    assert_eq!(
        // SAFETY: Delete only the key created by this invocation.
        unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, name.as_ptr()) },
        ERROR_SUCCESS
    );
    assert_eq!(control, ERROR_SUCCESS);
    result
}

#[test]
fn client_cannot_write_host_autorun_keys() -> io::Result<()> {
    if process::probe::is_child() {
        let sid = crate::token::current_user_sid()?;
        for key in ["Run", "RunOnce"] {
            let path = format!(r"{sid}\Software\Microsoft\Windows\CurrentVersion\{key}");
            assert!(matches!(
                open_key(HKEY_USERS, &path, KEY_SET_VALUE),
                ERROR_ACCESS_DENIED | ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND
            ));
        }
        return fs::write("../data/checked", []);
    }
    super::run_probe(super::current_test()?)
}

#[test]
fn temporary_storage_is_session_local() -> io::Result<()> {
    if process::probe::is_child() {
        let local = env::var_os("LOCALAPPDATA").ok_or(io::ErrorKind::NotFound)?;
        let temp = env::temp_dir();
        assert!(temp.starts_with(local));
        assert!(env::var_os("HONEYCOMB_TEST_CLIPBOARD").is_none());
        assert!(env::var_os("HONEYCOMB_TEST_SERVER").is_none());
        fs::write(temp.join("honeycomb-test"), b"private")?;
        return fs::write(
            "../data/checked",
            temp.to_str().ok_or(io::ErrorKind::InvalidData)?,
        );
    }

    let sandbox = super::sandbox()?;
    let client = sandbox
        .suspend(process::probe::stage)
        .map_err(io::Error::other)?;
    let session = client.start().map_err(io::Error::other)?;
    let marker = session.finish_output(process::STOP_TIMEOUT_MS, |data| {
        let temp = std::path::PathBuf::from(fs::read_to_string(data.join("checked"))?);
        assert!(temp.starts_with(sandbox.local_data.join("Packages")));
        let marker = temp.join("honeycomb-test");
        assert_eq!(fs::read(&marker)?, b"private");
        Ok(marker)
    })?;
    assert!(!marker.try_exists()?);
    Ok(())
}
