use std::path::{Component, Path, PathBuf};

/// `<root_dir>/<host>`, if `host` is a safe single path segment.
pub fn host_dir(root_dir: &Path, host: &str) -> Option<PathBuf> {
    is_safe_segment(host).then(|| root_dir.join(host))
}

/// Appends an untrusted relative path (from a URL or a tar entry) to
/// `base`, rejecting anything that would escape it via `..`, absolute
/// roots, or Windows prefixes. Pass an empty `base` to sanitize the path.
pub fn append_safe_path(base: &Path, rel_path: impl AsRef<Path>) -> Option<PathBuf> {
    let mut out = base.to_path_buf();
    for component in rel_path.as_ref().components() {
        match component {
            Component::Normal(part) if is_safe_segment(part.to_str()?) => out.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(out)
}

pub fn is_safe_segment(segment: &str) -> bool {
    !matches!(segment, "" | "." | "..") && !segment.contains(['/', '\\', '\0'])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_must_be_plain_names() {
        for fine in ["foo.example.com", "index.html", ".hidden"] {
            assert!(is_safe_segment(fine), "{fine:?}");
        }
        for bad in ["", ".", "..", "a/b", "a\\b", "null\0byte"] {
            assert!(!is_safe_segment(bad), "{bad:?}");
        }
    }

    #[test]
    fn append_safe_path_stays_inside_the_base() {
        let base = Path::new("/srv/site");
        assert_eq!(
            append_safe_path(base, "./a/./b/c.html"),
            Some(PathBuf::from("/srv/site/a/b/c.html"))
        );

        // an empty base just sanitizes.
        assert_eq!(
            append_safe_path(Path::new(""), "./a/b"),
            Some(PathBuf::from("a/b"))
        );

        for bad in ["../escape", "a/../../etc/passwd", "/etc/passwd"] {
            assert_eq!(append_safe_path(base, bad), None, "{bad:?}");
        }
    }
}
