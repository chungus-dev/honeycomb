use super::*;

#[test]
fn staged_names_cannot_escape_or_select_windows_devices() {
    for name in [
        "",
        ".",
        "..",
        "a/../b",
        "a/./b",
        "a//b",
        r"a\b\",
        r"\root",
        r"C:\absolute",
        "C:relative",
        r"\\server\file",
        r"\\?\C:\file",
        "file:stream",
        "a\0b",
        "x ",
        "a./b",
        "con.txt",
        "aux",
        "PRN",
        "NUL .log",
        "COM1",
        "lpt².bin",
        "CONOUT$",
        "x*.exe",
        "a/b?",
    ] {
        assert!(destination(Path::new(name)).is_err(), "Accepted {name:?}");
    }
    for name in ["Program Files/app.exe", r"данные\文件", "console", "COM10"] {
        assert!(destination(Path::new(name)).is_ok(), "Rejected {name:?}");
    }
}

#[test]
fn absolute_paths_require_a_drive_and_an_unambiguous_name() -> io::Result<()> {
    for path in [
        r"\\server\share\file",
        r"\\.\pipe\file",
        r"\\?\C:/file",
        r"\\?\C:\folder/file",
        r"1:\file",
        r"中:\file",
        r"C:relative",
        r"\\?\C:",
        r"C:\folder\",
        r"C:\folder\.",
        r"C:\folder\..",
        "C:/folder/",
        r"C:\",
        r"C:\dir\\file",
        r"C:\folder\..\file",
        r"C:\backup.\file",
        r"C:\file ",
        r"C:\file:stream",
        r"C:\lPt³.txt",
        "C:/bad\0name",
    ] {
        assert!(parse(Path::new(path)).is_err(), "Accepted {path:?}");
    }
    for (path, drive, name) in [
        (r"\\?\C:\dir\file", r"C:\", r"dir\file"),
        ("d:/данные/文件", "d:/", "данные/文件"),
        (r"E:\新\demo.exe", r"E:\", r"新\demo.exe"),
    ] {
        let parsed = parse(Path::new(path))?;
        assert_eq!(parsed.original, path);
        assert_eq!((parsed.drive, parsed.tail), (drive, name));
    }
    Ok(())
}

#[test]
fn application_ids_select_one_stable_directory() -> io::Result<()> {
    assert_eq!(
        application_directory("Vendor.Test-1")?,
        "Honeycomb.vendor.test-1"
    );
    for id in [
        "",
        ".",
        "..",
        "name.",
        ".name",
        "a..b",
        "other/dir",
        r"..\x",
        "a:b",
        "a ",
        "x\0",
        &"a".repeat(256),
    ] {
        assert!(application_directory(id).is_err(), "{id:?}");
    }
    Ok(())
}
