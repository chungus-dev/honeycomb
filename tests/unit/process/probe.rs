use std::env;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use super::{Command, native::system_root};

pub(crate) const IMAGE: &str = "probe.exe";

pub(crate) fn path() -> io::Result<PathBuf> {
    let root = PathBuf::from(std::ffi::OsString::from_wide(&system_root()?));
    Ok(root.join("System32").join("whoami.exe"))
}

pub(crate) fn arguments(test: &str) -> [&str; 3] {
    ["--include-ignored", "--exact", test]
}

pub(crate) fn stage(files: &crate::files::Files) -> io::Result<Command> {
    let directory = files.paths().read_only_build;
    let name = crate::fixtures::test_name()?;

    // Keep Cargo's output directory outside the probe's grants.
    let image = directory.join(IMAGE);
    std::fs::copy(env::current_exe()?, &image)?;
    Command::new(&image)?.arguments(&arguments(&name))
}

pub(crate) fn is_child() -> bool {
    env::args_os()
        .next()
        .is_some_and(|path| Path::new(&path).ends_with(IMAGE))
}

pub(crate) fn verify_helper(helper: &std::os::windows::io::OwnedHandle) -> io::Result<()> {
    super::mitigations::verify(helper, true, crate::ProcessPolicy::Single)
}
