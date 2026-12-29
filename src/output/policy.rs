use std::collections::BTreeSet;
use std::io;
use std::path::Path;

/// One file or directory relative to the session's data directory.
/// Rule paths are case-sensitive. Extensions use ASCII case folding.
#[derive(Clone, Copy, Debug)]
pub struct OutputRule<'a> {
    pub(super) path: &'a Path,
    pub(super) extensions: Option<&'a [&'a str]>,
    pub(super) diagnostics: bool,
}

impl<'a> OutputRule<'a> {
    /// Select a single file by its full relative name.
    #[must_use]
    pub fn file(path: &'a str) -> Self {
        Self {
            path: Path::new(path),
            extensions: None,
            diagnostics: false,
        }
    }

    /// Select files with one of the listed extensions, without leading dots.
    #[must_use]
    pub fn directory(path: &'a str, extensions: &'a [&'a str]) -> Self {
        Self {
            extensions: Some(extensions),
            ..Self::file(path)
        }
    }

    /// Also allow this rule after an independent nonzero exit.
    #[must_use]
    pub const fn on_failure(mut self) -> Self {
        self.diagnostics = true;
        self
    }

    pub(super) fn matches(self, name: &Path) -> bool {
        self.extensions.is_none_or(|allowed| {
            name.extension()
                .is_some_and(|ext| allowed.iter().any(|value| ext.eq_ignore_ascii_case(value)))
        })
    }
}

/// A bounded selection of untrusted session outputs. Rule roots must be disjoint.
#[derive(Clone, Copy, Debug)]
pub struct OutputPolicy<'a> {
    /// Explicit file and directory rules, processed in order.
    pub rules: &'a [OutputRule<'a>],
    /// Maximum number of matching files, including empty files.
    pub max_files: usize,
    /// Maximum logical size of one file in bytes.
    pub max_file_bytes: u64,
    /// Maximum combined logical size in bytes.
    pub max_total_bytes: u64,
    /// Directory levels below a rule root. Zero selects immediate files only.
    pub max_depth: usize,
}

impl OutputPolicy<'_> {
    pub(crate) fn validate(&self) -> io::Result<()> {
        if self.rules.is_empty()
            || self.max_files == 0
            || self.max_depth > crate::local_path::MAX_DEPTH
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut roots = BTreeSet::new();
        for rule in self.rules {
            crate::local_path::destination(rule.path)?;
            if rule.extensions.is_some_and(|extensions| {
                extensions.is_empty()
                    || extensions.iter().any(|ext| {
                        ext.is_empty()
                            || !ext
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                    })
            }) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            let name = rule
                .path
                .to_str()
                .ok_or(io::ErrorKind::InvalidInput)?
                .replace('\\', "/");
            crate::local_path::output_depth(&name, rule.extensions.is_some())?;
            if !roots.insert(name) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
        }
        for name in &roots {
            if name
                .match_indices('/')
                .any(|(end, _)| roots.contains(&name[..end]))
            {
                return Err(io::ErrorKind::InvalidInput.into());
            }
        }
        Ok(())
    }
}
