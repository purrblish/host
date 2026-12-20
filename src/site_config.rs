use std::{
    io::{self, ErrorKind},
    path::Path,
};

use serde::Deserialize;

use crate::error::RequestError;

/// A admin-written file next to a site's `live` directory, required for the
/// to be served from or deployed into.
pub const SITE_CONFIG_FILE: &str = "purrblish.siteconfig.json";

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SiteConfig {
    /// Whether the site is served. A site that isn't looks exactly like
    /// one that doesn't exist.
    pub enable_serve: bool,

    /// Whether deployment into the site should be possible. If disabled, the
    /// site is read-only.
    pub enable_deploy: bool,

    /// crypt(3)-style hashes, like from `openssl passwd -5`. A deploy has
    /// to authenticate with a password matching any one of them.
    pub deploy_passwords: Vec<String>,
}

impl SiteConfig {
    pub async fn load(host_root: &Path) -> Result<Self, RequestError> {
        let path = host_root.join(SITE_CONFIG_FILE);
        Self::parse(&path, tokio::fs::read(&path).await)
    }

    pub fn load_blocking(host_root: &Path) -> Result<Self, RequestError> {
        let path = host_root.join(SITE_CONFIG_FILE);
        Self::parse(&path, std::fs::read(&path))
    }

    fn parse(path: &Path, contents: io::Result<Vec<u8>>) -> Result<Self, RequestError> {
        match contents {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|err| {
                RequestError::Internal(format!("invalid site config {}: {err}", path.display()))
            }),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(RequestError::Io("read site config", err)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn broken_config_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        for broken in ["not json", r#"{"enable_serv": true}"#] {
            std::fs::write(dir.path().join(SITE_CONFIG_FILE), broken).unwrap();
            assert!(SiteConfig::load(dir.path()).await.is_err(), "{broken}");
        }
    }
}
