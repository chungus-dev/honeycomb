use std::io;
use std::path::Path;

pub(crate) const MAX_DEPTH: usize = 64;

pub(crate) fn output_depth(relative: &str, directory: bool) -> io::Result<usize> {
    let count = relative.split(['/', '\\']).count() - usize::from(!directory);
    MAX_DEPTH.checked_sub(count).ok_or_else(invalid)
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "Invalid local file name")
}

pub(crate) fn application_directory(id: &str) -> io::Result<String> {
    const PREFIX: &str = "Honeycomb.";
    const MAX_COMPONENT: usize = 255;
    if id.len() > MAX_COMPONENT - PREFIX.len()
        || id.split('.').any(|part| {
            part.is_empty()
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
    {
        return Err(invalid());
    }
    Ok(format!("{PREFIX}{}", id.to_ascii_lowercase()))
}

fn device(component: &str) -> bool {
    let stem = component
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ');
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "CLOCK$"]
        .iter()
        .any(|device| stem.eq_ignore_ascii_case(device))
    {
        return true;
    }
    let Some((prefix, number)) = stem.split_at_checked(3) else {
        return false;
    };
    (prefix.eq_ignore_ascii_case("COM") || prefix.eq_ignore_ascii_case("LPT"))
        && (matches!(number.as_bytes(), [b'0'..=b'9']) || matches!(number, "¹" | "²" | "³"))
}

fn validate(relative: &str) -> io::Result<()> {
    // Path::components would silently normalize dots and repeated separators.
    for name in relative.split(['/', '\\']) {
        if name.is_empty()
            || name.ends_with(['.', ' '])
            || name.bytes().any(|b| b < 32 || b"<>:\"|?*".contains(&b))
            || device(name)
        {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(crate) fn destination(path: &Path) -> io::Result<()> {
    validate(path.to_str().ok_or_else(invalid)?)
}

pub(crate) struct LocalPath<'a> {
    pub(crate) original: &'a str,
    pub(crate) drive: &'a str,
    pub(crate) tail: &'a str,
}

pub(crate) fn parse(path: &Path) -> io::Result<LocalPath<'_>> {
    let original = path.to_str().ok_or_else(invalid)?;
    let text = match original.strip_prefix(r"\\?\") {
        Some(verbatim) if verbatim.contains('/') => return Err(invalid()),
        Some(verbatim) => verbatim,
        None => original,
    };
    let Some((drive, tail)) = text.split_at_checked(3) else {
        return Err(invalid());
    };
    if !drive.as_bytes()[0].is_ascii_alphabetic() || !matches!(&drive[1..], ":\\" | ":/") {
        return Err(invalid());
    }
    validate(tail)?;
    Ok(LocalPath {
        original,
        drive,
        tail,
    })
}

#[cfg(test)]
#[path = "../tests/unit/local_path.rs"]
mod tests;
