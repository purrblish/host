use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
};

use anyhow::{Context, ensure};
use hyper::header::{HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};

pub(super) const MANIFEST_FILE: &str = "purrblish.headers.json";

/// These are headers that users are not allowed to set, becausde that'd kinda
/// mess up the connection. :) we also don't want users to set cookies!
const BLOCKED_HEADERS: [&str; 9] = [
    "connection",
    "content-length",
    "keep-alive",
    "set-cookie",
    "set-cookie2",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Maps glob patterns to the extra response headers of every file they
/// match. Where rules disagree about a header, the pattern that sorts last
/// wins.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct HeadersManifest(BTreeMap<String, BTreeMap<String, String>>);

impl HeadersManifest {
    pub(super) fn validate(&self) -> anyhow::Result<()> {
        for (pattern, headers) in &self.0 {
            glob::Pattern::new(pattern.trim_start_matches('/'))
                .with_context(|| format!("pattern {pattern:?}"))?;

            for (name, value) in headers {
                let settable = HeaderName::from_bytes(name.as_bytes())
                    .is_ok_and(|name| !BLOCKED_HEADERS.contains(&name.as_str()));
                ensure!(settable, "{name:?} is not a header a site can set");
                ensure!(
                    HeaderValue::from_str(value).is_ok(),
                    "header {name:?} has an invalid value"
                );
            }
        }
        Ok(())
    }

    pub(super) fn headers_for(&self, rel_path: &Path) -> HashMap<String, String> {
        self.0
            .iter()
            .filter(|(pattern, _)| pattern_matches(pattern, rel_path))
            .flat_map(|(_, headers)| headers)
            .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
            .collect()
    }
}

/// Checks if a glob pattern matches a file path.
/// Patterns without a slash are about the file name (`*.custom`), the
/// others about the whole path (`/index.html`, `downloads/*.exe`).
fn pattern_matches(pattern: &str, rel_path: &Path) -> bool {
    // I really shouldn't be parsing running the glbos for each file, there
    // probably is a better way. but in reality, this didn't yet show up in
    // a profile as a significant perf hit, so I'll just ignore it for now.
    let Ok(glob) = glob::Pattern::new(pattern.trim_start_matches('/')) else {
        return false;
    };

    if pattern.contains('/') {
        glob.matches_path(rel_path)
    } else {
        rel_path
            .file_name()
            .is_some_and(|name| glob.matches_path(Path::new(name)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn later_patterns_win_and_names_are_lowercased() {
        let rules: HeadersManifest = serde_json::from_str(
            r#"{
                "/index.html": { "cache-control": "no-cache" },
                "*.html": { "Cache-Control": "max-age=60", "X-Cat": "meow" }
            }"#,
        )
        .unwrap();

        let headers = rules.headers_for(Path::new("index.html"));
        assert_eq!(headers.len(), 2);
        assert_eq!(headers["cache-control"], "no-cache");
        assert_eq!(headers["x-cat"], "meow");

        // a slash at the start ties a pattern to the root
        let headers = rules.headers_for(Path::new("blog/index.html"));
        assert_eq!(headers["cache-control"], "max-age=60");
    }
}
