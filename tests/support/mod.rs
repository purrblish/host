#![allow(dead_code)]

use std::{path::Path, sync::Arc};

use purrblish::{run_accept_loop, settings::AppState};
use tempfile::TempDir;
use tokio::{net::TcpListener, task::JoinHandle};

pub const DEPLOY_PASSWORD: &str = "hunter2";

/// `openssl passwd -5 -salt saltsalt hunter2`
const DEPLOY_PASSWORD_HASH: &str = "$5$saltsalt$OIdfjX.u4Y3SJ4I2bX8w5BMf1VAUhHABNUirScDzZi3";

/// A site config accepting [`DEPLOY_PASSWORD`].
pub fn site_config(enable_serve: bool, enable_deploy: bool) -> String {
    format!(
        r#"{{
            "enable_serve": {enable_serve},
            "enable_deploy": {enable_deploy},
            "deploy_passwords": ["{DEPLOY_PASSWORD_HASH}"]
        }}"#
    )
}

pub fn tar_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    for (name, contents) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len().try_into().unwrap());
        header.set_mode(0o644);
        tar.append_data(&mut header, name, *contents).unwrap();
    }
    tar.into_inner().unwrap()
}

pub fn etag(resp: &reqwest::Response) -> String {
    resp.headers()["etag"].to_str().unwrap().to_owned()
}

/// A server in dev mode on a random local port, with an empty root
/// directory.
pub struct TestServer {
    base: String,
    root_dir: TempDir,
    handle: JoinHandle<()>,
}

impl TestServer {
    pub async fn start() -> Self {
        Self::start_with(|_| {}).await
    }

    pub async fn start_in_prod_mode() -> Self {
        Self::start_with(|state| {
            state.dev = false;
            state.deploy_host = Some("127.0.0.1".into());
        })
        .await
    }

    /// Starts a server after `configure` had its way with the settings.
    pub async fn start_with(configure: impl FnOnce(&mut AppState)) -> Self {
        let root_dir = TempDir::new().unwrap();
        let mut state = AppState {
            dev: true,
            deploy_host: None,
            root_dir: root_dir.path().canonicalize().unwrap(),
            max_upload_bytes: 4 * 1024 * 1024,
        };
        configure(&mut state);
        let state = Arc::new(state);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(run_accept_loop(listener, state));

        Self {
            base: format!("http://127.0.0.1:{port}"),
            root_dir,
            handle,
        }
    }

    pub fn root(&self) -> &Path {
        self.root_dir.path()
    }

    /// Everything in a site's directory, to spot leftovers of a deploy.
    pub fn site_entries(&self, host: &str) -> Vec<String> {
        let mut entries: Vec<_> = std::fs::read_dir(self.root().join(host))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        entries.sort();
        entries
    }

    /// Writes `<host>/purrblish.siteconfig.json`.
    pub fn configure_site(&self, host: &str, config: &str) {
        let host_root = self.root().join(host);
        std::fs::create_dir_all(&host_root).unwrap();
        std::fs::write(host_root.join("purrblish.siteconfig.json"), config).unwrap();
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    pub fn get_builder(&self, path: &str) -> reqwest::RequestBuilder {
        reqwest::Client::new().get(self.url(path))
    }

    pub async fn get(&self, path: &str) -> reqwest::Response {
        self.get_builder(path).send().await.unwrap()
    }

    /// The status and `Location` of the answer to a GET, without following
    /// a redirect.
    pub async fn location(&self, path: &str) -> (reqwest::StatusCode, Option<String>) {
        let resp = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
            .get(self.url(path))
            .send()
            .await
            .unwrap();
        let location = resp.headers().get("location");
        (
            resp.status(),
            location.map(|l| l.to_str().unwrap().to_owned()),
        )
    }

    pub async fn head(&self, path: &str) -> reqwest::Response {
        reqwest::Client::new()
            .head(self.url(path))
            .send()
            .await
            .unwrap()
    }

    pub fn put_builder(&self, path: &str) -> reqwest::RequestBuilder {
        reqwest::Client::new().put(self.url(path))
    }

    /// Deploys with [`DEPLOY_PASSWORD`]. For convenience, a site that has
    /// no config yet gets one that enables everything.
    pub async fn put(&self, path: &str, body: impl Into<reqwest::Body>) -> reqwest::Response {
        let host = path.trim_start_matches('/').split('/').next().unwrap();
        if !self
            .root()
            .join(host)
            .join("purrblish.siteconfig.json")
            .exists()
        {
            self.configure_site(host, &site_config(true, true));
        }

        self.put_builder(path)
            .basic_auth("deploy", Some(DEPLOY_PASSWORD))
            .body(body)
            .send()
            .await
            .unwrap()
    }

    /// A request to the deploy API carrying [`DEPLOY_PASSWORD`].
    pub fn deploy_request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        reqwest::Client::new()
            .request(method, self.url(path))
            .basic_auth("deploy", Some(DEPLOY_PASSWORD))
    }

    pub async fn patch_tar(&self, path: &str, files: &[(&str, &[u8])]) -> reqwest::Response {
        self.deploy_request(reqwest::Method::PATCH, path)
            .body(tar_of(files))
            .send()
            .await
            .unwrap()
    }

    pub async fn delete(&self, path: &str) -> reqwest::Response {
        self.deploy_request(reqwest::Method::DELETE, path)
            .send()
            .await
            .unwrap()
    }

    /// The parsed statefile of a site.
    pub async fn state(&self, host: &str) -> serde_json::Value {
        let resp = self
            .deploy_request(
                reqwest::Method::GET,
                &format!("/{host}/purrblish.state.json"),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap()
    }

    pub async fn put_tar(&self, path: &str, files: &[(&str, &[u8])]) -> reqwest::Response {
        self.put(path, tar_of(files)).await
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}
