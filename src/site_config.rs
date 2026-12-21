use std::{
    io::{self, ErrorKind},
    path::Path,
};

use anyhow::ensure;
use serde::Deserialize;

use crate::{error::RequestError, redirects::Redirect};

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

    /// Turns the whole site into a redirect to another domain. If set, every
    /// request is answered with it, and the site's content is never looked at.
    pub domain_redirect: Option<DomainRedirect>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainRedirect {
    /// An http(s) URL. `:splat` in it is replaced with the request's path,
    /// without the leading slash.
    pub destination: String,

    #[serde(default = "default_code")]
    pub code: u16,
}

fn default_code() -> u16 {
    302
}

impl DomainRedirect {
    pub fn rule(&self) -> Redirect {
        Redirect {
            source: "/*".into(),
            destination: self.destination.clone(),
            code: self.code,
        }
    }

    fn validate(&self) -> anyhow::Result<()> {
        let destination = &self.destination;
        ensure!(
            destination.starts_with("http://") || destination.starts_with("https://"),
            "domain_redirect destination {destination:?} has to be an http(s) URL"
        );
        self.rule().validate()
    }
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
            Ok(bytes) => {
                let invalid = |err: &dyn std::fmt::Display| {
                    RequestError::Internal(format!("invalid site config {}: {err}", path.display()))
                };
                let config: Self = serde_json::from_slice(&bytes).map_err(|err| invalid(&err))?;
                if let Some(domain_redirect) = &config.domain_redirect {
                    domain_redirect.validate().map_err(|err| invalid(&err))?;
                }
                Ok(config)
            }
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
        for broken in [
            "not json",
            r#"{"enable_serv": true}"#,
            r#"{"domain_redirect": {"destination": "/elsewhere"}}"#,
            r#"{"domain_redirect": {"destination": "https://example.com/", "code": 200}}"#,
            r#"{"domain_redirect": {"destination": "https://example.com/", "kode": 301}}"#,
        ] {
            std::fs::write(dir.path().join(SITE_CONFIG_FILE), broken).unwrap();
            assert!(SiteConfig::load(dir.path()).await.is_err(), "{broken}");
        }
    }

    #[tokio::test]
    async fn domain_redirect_is_optional() {
        let dir = tempfile::tempdir().unwrap();
        let config = r#"{"domain_redirect": {"destination": "https://example.com/:splat"}}"#;
        std::fs::write(dir.path().join(SITE_CONFIG_FILE), config).unwrap();
        let redirect = SiteConfig::load(dir.path()).await.unwrap().domain_redirect;
        assert_eq!(redirect.unwrap().code, 302);

        std::fs::write(dir.path().join(SITE_CONFIG_FILE), "{}").unwrap();
        let redirect = SiteConfig::load(dir.path()).await.unwrap().domain_redirect;
        assert!(redirect.is_none());
    }
}
