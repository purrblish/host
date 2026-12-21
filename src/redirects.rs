use std::path::Path;

use anyhow::ensure;
use hyper::{StatusCode, header::HeaderValue};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use tracing::error;

/// Name of the redirects file in an upload. Is also optional, so don't rely
/// on it being there.
pub const FILE_NAME: &str = "purrblish.redirects.json";

const PATH_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}');

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Redirect {
    pub source: String,

    pub destination: String,

    #[serde(default = "default_code")]
    pub code: u16,
}

fn default_code() -> u16 {
    302
}

impl Redirect {
    pub fn validate(&self) -> anyhow::Result<()> {
        let Self {
            source,
            destination,
            code,
        } = self;

        ensure!(
            source.starts_with('/'),
            "source {source:?} has to start with a slash"
        );
        ensure!(
            source.find('*').is_none_or(|star| star + 1 == source.len()),
            "source {source:?} can only have one * and only at its end"
        );
        let is_url = destination.starts_with("http://") || destination.starts_with("https://");
        ensure!(
            (is_url || destination.starts_with('/')) && HeaderValue::from_str(destination).is_ok(),
            "destination {destination:?} has to be a path starting with a slash or an http(s) URL"
        );
        ensure!(
            matches!(code, 301 | 302 | 303 | 307 | 308),
            "code {code} is not one of 301, 302, 303, 307, 308"
        );
        Ok(())
    }

    pub fn status(&self) -> StatusCode {
        StatusCode::from_u16(self.code).unwrap_or(StatusCode::FOUND)
    }

    /// The destination for a request path, if this rule is about it. The
    /// path is the decoded one, without slashes at either end.
    pub fn destination_for(&self, path: &str) -> Option<String> {
        let source = self.source.trim_matches('/');
        let Some(prefix) = source.strip_suffix('*') else {
            return (path == source).then(|| self.destination.clone());
        };

        // `/blog/*` is also about `/blog` itself
        let splat = path
            .strip_prefix(prefix)
            .or_else(|| (path == prefix.trim_end_matches('/')).then_some(""))?;
        let splat = utf8_percent_encode(splat, PATH_ENCODE_SET).to_string();
        Some(self.destination.replace(":splat", &splat))
    }
}

/// Finds where a site wants a request for `rel_path` to go instead, if
/// anywhere: the status and the destination of the first matching rule.
/// Blocking on a filesystem read.
pub fn find(live: &Path, rel_path: &str) -> Option<(StatusCode, String)> {
    let stored = live.join(FILE_NAME);
    let json = std::fs::read(&stored).ok()?;
    let redirects: Vec<Redirect> = serde_json::from_slice(&json)
        .inspect_err(|err| error!("invalid redirects {}: {err}", stored.display()))
        .ok()?;

    let path = clean_path(rel_path);
    redirects
        .iter()
        .find_map(|rule| Some((rule.status(), rule.destination_for(&path)?)))
}

/// The path to match rules against: the same path can be written with more
/// slashes than it needs.
pub fn clean_path(rel_path: &str) -> String {
    rel_path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(source: &str, destination: &str) -> Redirect {
        Redirect {
            source: source.into(),
            destination: destination.into(),
            code: default_code(),
        }
    }

    #[test]
    fn exact_sources_match_the_whole_path() {
        let rule = rule("/old/page", "/new");
        assert_eq!(rule.destination_for("old/page").as_deref(), Some("/new"));
        assert_eq!(rule.destination_for("old/page/more"), None);
        assert_eq!(rule.destination_for("old"), None);

        // a slash at the end of the source makes no difference.
        let rule = self::rule("/old/", "/new");
        assert_eq!(rule.destination_for("old").as_deref(), Some("/new"));
    }

    #[test]
    fn splat_carries_the_rest_of_the_path_over() {
        let rule = rule("/blog/*", "/posts/:splat");
        assert_eq!(
            rule.destination_for("blog/2024/hello").as_deref(),
            Some("/posts/2024/hello")
        );
        assert_eq!(rule.destination_for("blog").as_deref(), Some("/posts/"));
        assert_eq!(rule.destination_for("blogroll"), None);

        // what was decoded on the way in is encoded again on the way out.
        assert_eq!(
            rule.destination_for("blog/caf\u{e9} au lait?").as_deref(),
            Some("/posts/caf%C3%A9%20au%20lait%3F")
        );

        let everything = self::rule("/*", "https://new.example.com/:splat");
        assert_eq!(
            everything.destination_for("a/b").as_deref(),
            Some("https://new.example.com/a/b")
        );
    }

    #[test]
    fn validation_catches_broken_rules() {
        assert!(rule("/a", "/b").validate().is_ok());
        assert!(
            rule("/a/*", "https://example.com/:splat")
                .validate()
                .is_ok()
        );

        for (source, destination, code) in [
            ("a", "/b", 302),
            ("/a/*/b", "/b", 302),
            ("/a/**", "/b", 302),
            ("/a", "b", 302),
            ("/a", "ftp://example.com/", 302),
            ("/a", "/b\nx-evil: 1", 302),
            ("/a", "/b", 200),
            ("/a", "/b", 404),
        ] {
            let rule = Redirect {
                code,
                ..rule(source, destination)
            };
            assert!(rule.validate().is_err(), "{rule:?}");
        }
    }
}
