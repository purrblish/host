use std::{collections::HashMap, io::ErrorKind, path::Path};

use serde::{Deserialize, Serialize};
use tracing::{error, warn};

use crate::redirects;

/// Extension appended to a file's full name to get its sidecar's name.
pub const PURRMETA_EXTENSION: &str = "purrmeta";

/// Name of the deploy state file at the root of a deployed tree, containing
/// useful data for clients to do delta-syncs.
pub const STATE_FILE: &str = "purrblish.state.json";

/// Precompressed variants we know how to serve, as `(content-coding, appended
/// file extension)`, in server preference order. The first one gets preferred.
pub const ENCODINGS: [(&str, &str); 3] = [("br", "br"), ("zstd", "zst"), ("gzip", "gz")];

/// Whether a path inside a deployed tree has a name the server keeps for
/// itself, anywhere in it. Those can neither be uploaded nor fetched.
pub fn is_reserved(relative: &Path) -> bool {
    relative.iter().map(Path::new).any(|name| {
        let is_sidecar = name
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case(PURRMETA_EXTENSION));
        is_sidecar
            || [STATE_FILE, redirects::FILE_NAME]
                .iter()
                .any(|reserved| name.as_os_str().eq_ignore_ascii_case(reserved))
    })
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PurrMeta {
    pub headers: HashMap<String, String>,
    pub alternate_encodings: Vec<String>,
}

/// Reads the sidecar of the file at `file_path`, if it has a usable one.
/// Blocking on a filesystem read.
pub fn load_purrmeta(file_path: &Path) -> Option<PurrMeta> {
    let meta_path = file_path.with_added_extension(PURRMETA_EXTENSION);

    let bytes = std::fs::read(&meta_path)
        .inspect_err(|err| {
            if err.kind() != ErrorKind::NotFound {
                warn!("failed to read {}: {err}", meta_path.display());
            }
        })
        .ok()?;

    serde_json::from_slice(&bytes)
        .inspect_err(|err| error!("invalid purrmeta {}: {err}", meta_path.display()))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_files_are_reserved_at_any_depth() {
        for reserved in [
            "purrblish.state.json",
            "purrblish.redirects.json",
            "index.html.purrmeta",
            "INDEX.HTML.PURRMETA",
            "a/b/purrblish.state.json",
            "a.purrmeta/b.txt",
        ] {
            assert!(is_reserved(Path::new(reserved)), "{reserved}");
        }
        for fine in ["", "index.html", "purrmeta", "a/state.json"] {
            assert!(!is_reserved(Path::new(fine)), "{fine}");
        }
    }
}
