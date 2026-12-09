//! Preflight checks to keep output files from overwriting inputs or other artifacts.

use std::path::{Component, Path, PathBuf};

/// Rejects output aliases before any file is created or removed. Multiple read-only inputs may
/// share a path; only an output paired with an input or another output is a conflict.
pub(super) fn validate_paths<'a>(
    spec: &'a Path,
    har_files: &'a [String],
    outputs: impl IntoIterator<Item = (&'a str, &'a Path)>,
) -> Result<(), String> {
    let mut locations = vec![("--spec", spec, resolved_path(spec))];
    for har in har_files.iter().filter(|path| path.as_str() != "-") {
        let path = Path::new(har);
        locations.push(("HAR input", path, resolved_path(path)));
    }
    for (flag, path) in outputs {
        let resolved = resolved_path(path);
        for (previous_flag, previous_path, previous_resolved) in &locations {
            if resolved == *previous_resolved || same_existing_file(path, previous_path) {
                return Err(format!(
                    "`{flag}` (`{}`) must not point to the same file as `{previous_flag}` (`{}`)",
                    path.display(),
                    previous_path.display()
                ));
            }
        }
        locations.push((flag, path, resolved));
    }
    Ok(())
}

fn same_existing_file(a: &Path, b: &Path) -> bool {
    let (Ok(meta_a), Ok(meta_b)) = (a.metadata(), b.metadata()) else {
        return false;
    };
    // Only compare regular file identities; never open a FIFO or device during validation.
    if !meta_a.is_file() || !meta_b.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        meta_a.dev() == meta_b.dev() && meta_a.ino() == meta_b.ino()
    }
    #[cfg(not(unix))]
    {
        same_file::is_same_file(a, b).unwrap_or(false)
    }
}

fn resolved_path(path: &Path) -> PathBuf {
    let mut candidate = path.to_owned();
    // Canonicalization fails on a dangling symlink. Follow its final component separately
    // so opening the output cannot accidentally create an input that does not yet exist.
    for _ in 0..40 {
        if let Ok(path) = candidate.canonicalize() {
            return path;
        }
        let Ok(target) = candidate.read_link() else {
            break;
        };
        candidate = if target.is_absolute() {
            target
        } else {
            candidate
                .parent()
                .unwrap_or_else(|| Path::new(""))
                .join(target)
        };
    }
    let path = candidate.as_path();
    // The output may not exist. Resolve its existing parent too so aliases of that directory
    // are detected before any output file is created.
    if let Some((parent, name)) = path.parent().zip(path.file_name()) {
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        if let Ok(parent) = parent.canonicalize() {
            return parent.join(name);
        }
    }
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}
