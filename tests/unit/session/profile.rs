use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::ptr::null_mut;

use honeycomb_core::SandboxSession;
use windows_sys::Win32::Globalization::lstrlenW;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_LocalAppData,
    FOLDERID_RoamingAppData, SHGetKnownFolderPath,
};
use windows_sys::core::GUID;

use crate::{process, profile::new_id};

fn known_folder(id: &GUID) -> io::Result<PathBuf> {
    let mut buffer = null_mut();
    // SAFETY: The folder ID is valid. The shell returns a terminated COM allocation.
    unsafe {
        let hr = SHGetKnownFolderPath(id, 0, null_mut(), &raw mut buffer);
        let path = if hr >= 0 && !buffer.is_null() {
            let length = lstrlenW(buffer).cast_unsigned() as usize;
            Ok(PathBuf::from(OsString::from_wide(
                std::slice::from_raw_parts(buffer, length),
            )))
        } else {
            Err(io::Error::other(format!(
                "SHGetKnownFolderPath failed ({hr:#x})"
            )))
        };
        CoTaskMemFree(buffer.cast());
        path
    }
}

struct Marker(PathBuf);

impl Drop for Marker {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[test]
#[ignore = "creates synthetic files in a disposable Windows user profile"]
fn client_cannot_access_host_profile_markers() -> io::Result<()> {
    if process::probe::is_child() {
        for path in fs::read_to_string("markers")?.lines() {
            super::files::denied(fs::File::open(path));
            super::files::denied(fs::File::options().write(true).open(path));
        }
        return fs::write("../data/checked", []);
    }

    let mut markers = Vec::new();
    let mut paths = String::new();
    for folder in [
        FOLDERID_Desktop,
        FOLDERID_Documents,
        FOLDERID_Downloads,
        FOLDERID_LocalAppData,
        FOLDERID_RoamingAppData,
    ] {
        let path = known_folder(&folder)?.join(format!("Honeycomb-{:032x}.test", new_id()?));
        let mut file = fs::File::create_new(&path)?;
        let marker = Marker(path);
        file.write_all(b"synthetic session data")?;
        drop(file);
        assert_eq!(fs::read(&marker.0)?, b"synthetic session data");
        paths.push_str(marker.0.to_str().ok_or(io::ErrorKind::InvalidData)?);
        paths.push('\n');
        markers.push(marker);
    }
    let client = super::current_test()?;
    fs::write(
        client.session.paths().read_only_build.join("markers"),
        paths,
    )?;
    super::run_probe(client)?;
    for marker in &markers {
        assert_eq!(fs::read(&marker.0)?, b"synthetic session data");
    }
    Ok(())
}
