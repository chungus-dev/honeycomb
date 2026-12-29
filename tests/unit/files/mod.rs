mod recovery;

use super::*;
use crate::process;

#[test]
fn existing_workspace_requires_private_permissions() -> io::Result<()> {
    let base = crate::fixtures::new_home()?;
    fs::create_dir(&base)?;
    let sentinel = base.join("untouched");
    fs::write(&sentinel, b"private")?;
    let result = Permissions::current()?.ensure_private(&base);
    assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::PermissionDenied));
    assert_eq!(fs::read(&sentinel)?, b"private");
    fs::remove_file(sentinel)?;
    fs::remove_dir(base)
}

fn junction(directory: &Path) -> io::Result<()> {
    // All command tokens are constants. Both directories belong to this test.
    let output = std::process::Command::new(process::probe::path()?.with_file_name("cmd.exe"))
        .current_dir(directory)
        .args(["/d", "/c", "mklink", "/J", "redirect", "target"])
        .output()?;
    assert!(
        output.status.success(),
        "Failed to create a test junction: {output:?}"
    );
    Ok(())
}

#[test]
fn links_are_rejected_on_input_and_cleanup_preserves_external_files() -> io::Result<()> {
    let base = crate::fixtures::new_home()?;
    let permissions = Permissions::current()?;
    let (mut files, _) = Files::prepare_in(&base, &permissions)?;
    let target = base.join("target");
    fs::create_dir(&target)?;
    let marker = target.join("marker");
    fs::write(&marker, b"private")?;
    junction(&base)?;
    let redirect = base.join("redirect");
    assert_eq!(fs::read(redirect.join("marker"))?, b"private");
    assert!(path::source(&redirect.join("marker")).is_err());
    assert!(permissions.ensure_private(&redirect).is_err());
    assert!(path::source(&marker).is_ok());

    fs::rename(&redirect, files.data.join("redirect"))?;
    assert_eq!(fs::read(files.data.join("redirect/marker"))?, b"private");
    fs::hard_link(&marker, files.data.join("alias"))?;
    for name in ["redirect/marker", "alias"] {
        assert!(path::source(&files.data.join(name)).is_err());
    }
    assert!(path::source(&marker).is_err());
    let original = fs::metadata(&marker)?.permissions();
    let mut read_only = original.clone();
    read_only.set_readonly(true);
    fs::set_permissions(&marker, read_only)?;
    files.cleanup()?;
    assert!(fs::metadata(&marker)?.permissions().readonly());
    fs::set_permissions(&marker, original)?;
    assert_eq!(fs::read(&marker)?, b"private");
    assert!(path::source(&marker).is_ok());
    fs::remove_file(marker)?;
    fs::remove_dir(target)?;
    fs::remove_dir(base)
}

#[test]
fn lease_cannot_be_replaced_or_recovered_through_a_second_link() -> io::Result<()> {
    let base = crate::fixtures::new_home()?;
    fs::create_dir(&base)?;
    let id = profile::new_id()?;
    let locked = Lease::create(&base, id)?;
    let root = locked.root();
    let lease = root.with_extension("lease");
    let other = base.join("other");
    assert!(fs::rename(&lease, &other).is_err());
    drop(locked);
    fs::hard_link(&lease, &other)?;
    assert!(matches!(
        Lease::abandoned(lease.clone()),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied
    ));
    fs::remove_file(other)?;
    fs::remove_file(lease)?;
    fs::remove_dir(base)
}

#[test]
fn cleanup_removes_read_only_work_files() -> io::Result<()> {
    let base = crate::fixtures::new_home()?;
    let (mut files, _) = Files::prepare_in(&base, &Permissions::current()?)?;
    let path = files.data.join("locked");
    fs::write(&path, b"temporary")?;
    let mut permissions = fs::metadata(&path)?.permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&path, permissions)?;
    files.cleanup()?;
    fs::remove_dir(base)
}

#[test]
fn staging_copies_only_the_default_stream_and_requires_a_stable_source() -> io::Result<()> {
    use honeycomb_core::{FileArea, StagedFile};
    let base = crate::fixtures::new_home()?;
    let (mut files, _) = Files::prepare_in(&base, &Permissions::current()?)?;
    let source = base.join("source");
    let stream = base.join("source:hidden");
    fs::write(&source, b"visible")?;
    fs::write(&stream, b"private")?;
    assert_eq!(fs::read(&stream)?, b"private");
    assert!(matches!(path::source(&stream), Err(e) if e.kind() == io::ErrorKind::InvalidInput));

    let writer = File::options().write(true).open(&source)?;
    assert!(matches!(
        path::source(&source),
        Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION.cast_signed())
    ));
    drop(writer);
    let entry = Path::new("program.exe");
    let manifest = [StagedFile {
        source: &source,
        destination: entry,
        area: FileArea::Build,
    }];
    let full = crate::disk::Limits::new(1, u64::MAX)?;
    assert!(
        matches!(files.stage(entry, &manifest, 7, full), Err(err) if err.kind() == io::ErrorKind::StorageFull)
    );
    assert!(!files.build.join(entry).try_exists()?);
    let (image, remaining) = files.stage(entry, &manifest, 7, crate::disk::Limits::default())?;
    assert_eq!(remaining, 0);
    assert_eq!(fs::read(image)?, b"visible");
    assert!(!files.build.join("program.exe:hidden").try_exists()?);
    files.cleanup()?;
    assert_eq!(fs::read(&stream)?, b"private");
    fs::remove_file(source)?;
    fs::remove_dir(base)
}

#[test]
fn export_rejects_junctions_extra_links_and_named_streams() -> io::Result<()> {
    let root = crate::fixtures::new_home()?;
    fs::create_dir(&root)?;
    let target = root.join("target");
    fs::create_dir(&target)?;
    let file = target.join("entry");
    fs::write(&file, b"visible")?;
    fs::hard_link(&file, root.join("alias"))?;
    junction(&root)?;
    let mut walk = walk::Walk::new(&root)?;
    let mut open =
        |relative: &str| walk.visit(Path::new(relative), None, || Ok(()), |_, _, _| Ok(()));
    assert!(open("alias").is_err());
    fs::remove_file(root.join("alias"))?;
    assert!(open("target/entry")?);
    assert!(!open("target/ENTRY")?);
    assert!(open("redirect/entry").is_err());
    fs::write(target.join("entry:extra"), b"hidden")?;
    assert!(open("target/entry").is_err());
    fs::remove_file(&file)?;
    fs::write(&file, b"visible")?;
    fs::write(root.join("target:extra"), b"hidden")?;
    assert!(open("target/entry").is_err());
    drop(walk);
    fs::remove_dir_all(&root)
}
