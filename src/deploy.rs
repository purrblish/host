mod archive;
mod auth;
mod commit;
mod deployment;
mod headers_manifest;

use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};

use futures_util::StreamExt;
use http_body_util::BodyDataStream;
use hyper::{HeaderMap, Method, Request, Response, StatusCode, body::Incoming, header};
use tokio::io::{AsyncWriteExt, DuplexStream};
use tokio_util::io::SyncIoBridge;
use tracing::{error, info, warn};

use crate::{
    ResponseBody, empty_body,
    error::RequestError,
    full_body,
    meta::STATE_FILE,
    paths::{append_safe_path, host_dir},
    settings::{AppState, LIVE_DIR},
    site_config::SiteConfig,
};

use self::{
    archive::{apply_file, apply_tar},
    commit::DeployLock,
    deployment::{DeployState, Deployment},
};

enum Operation {
    /// Replace the whole site with the contents of a tar archive.
    Replace,

    /// Apply the contents of a tar archive on top of the current site.
    Patch,

    /// PUT query on a single file, not touching others.
    PutFile(PathBuf),

    /// DELETE request on a single file, not touching others.
    DeleteFile(PathBuf),
}

impl Operation {
    fn parse(method: &Method, path: &str) -> Result<Self, RequestError> {
        let file = || {
            append_safe_path(Path::new(""), path)
                .filter(|path| !path.as_os_str().is_empty())
                .ok_or_else(|| RequestError::BadRequest("invalid path".into()))
        };

        Ok(match (method, path.is_empty()) {
            (&Method::PUT, true) => Self::Replace,
            (&Method::PATCH, true) => Self::Patch,
            (&Method::PUT, false) => Self::PutFile(file()?),
            (&Method::DELETE, false) => Self::DeleteFile(file()?),
            _ => return Err(RequestError::MethodNotAllowed),
        })
    }
}

pub async fn handle(
    state: &AppState,
    req: Request<Incoming>,
    host: &str,
    path: &str,
) -> Response<ResponseBody> {
    let mut response = match respond(state, req, host, path).await {
        Ok(response) => response,
        Err(err) => {
            if err.status().is_server_error() {
                error!("deploy {host}: {err}");
            } else {
                warn!("deploy {host}: {err}");
            }
            err.into_response()
        }
    };
    allow_cross_origin(response.headers_mut());
    response
}

/// Answers a CORS preflight. We want browser-based tools to be able to do
/// deployments, too, since that makes creating UI for folks easier. :)
pub fn preflight() -> Response<ResponseBody> {
    let mut response = Response::builder()
        .status(StatusCode::NO_CONTENT)
        .header(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            "GET, PUT, PATCH, DELETE",
        )
        // `*` doesn't cover `authorization`, so the list is spelled out.
        .header(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            "authorization, content-type, if-match",
        )
        .header(header::ACCESS_CONTROL_MAX_AGE, "86400")
        .body(empty_body())
        .expect("static response must build");
    allow_cross_origin(response.headers_mut());
    response
}

fn allow_cross_origin(headers: &mut HeaderMap) {
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        header::HeaderValue::from_static("*"),
    );

    // tools might want the revision for `If-Match`, and don't get to see it
    // unless told otherwise
    headers.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        header::HeaderValue::from_static("etag"),
    );
}

async fn respond(
    state: &AppState,
    req: Request<Incoming>,
    host: &str,
    path: &str,
) -> Result<Response<ResponseBody>, RequestError> {
    let host_root = host_dir(&state.root_dir, host)
        .ok_or_else(|| RequestError::BadRequest("invalid host".into()))?;

    let config = SiteConfig::load(&host_root).await?;
    if !config.enable_deploy {
        return Err(RequestError::DeployDisabled);
    }

    if !state.dev {
        auth::authorize(req.headers(), config.deploy_passwords).await?;
    }

    if req.method() == Method::GET && path == STATE_FILE {
        return serve_state(&host_root.join(LIVE_DIR)).await;
    }
    let operation = Operation::parse(req.method(), path)?;
    let revision = deploy(state, req, host, &host_root, operation).await?;
    info!("deploy {host}: live is now {revision}");

    Ok(Response::builder()
        .status(StatusCode::NO_CONTENT)
        .header(header::ETAG, revision_etag(&revision))
        .body(empty_body())
        .expect("static response must build"))
}

async fn deploy(
    state: &AppState,
    req: Request<Incoming>,
    host: &str,
    host_root: &Path,
    operation: Operation,
) -> Result<String, RequestError> {
    let lock = Arc::new(DeployLock::acquire(host_root)?);
    let live = host_root.join(LIVE_DIR);

    let current = {
        let host_root = host_root.to_owned();
        locked(&lock, move || {
            commit::recover(&host_root)?;
            DeployState::load(&live)
        })
        .await?
        .map_err(|err| RequestError::Io("recover from earlier deploys", err))?
    };
    check_if_match(req.headers(), current.as_ref())?;
    let base = match operation {
        Operation::Replace => DeployState::default(),
        _ => current.ok_or(RequestError::Conflict(
            "this site needs a full deploy before it can be changed partially",
        ))?,
    };

    let revision = commit::unique_id();
    let staging = commit::staging_dir(host_root, &revision);

    let stage = {
        let (staging, revision) = (staging.clone(), revision.clone());
        let lock = Arc::clone(&lock);
        move |body| {
            let _lock = lock;
            stage(operation, base, &staging, revision, body)
        }
    };
    // only an upload that arrived in full gets committed: the job can't
    // tell one that was cut off from one that ended.
    match receive(req.into_body(), state.max_upload_bytes, stage).await {
        Ok(received) => info!("deploy {host}: received {received} bytes"),
        Err(err) => {
            let _ = tokio::fs::remove_dir_all(&staging).await;
            return Err(err);
        }
    }

    let host_root = host_root.to_owned();
    let committed = revision.clone();
    locked(&lock, move || commit::commit(&host_root, &committed))
        .await?
        .map_err(|err| RequestError::Io("commit deploy", err))?;
    Ok(revision)
}

/// Runs `job` on a blocking thread. If the client goes away, this request
/// is dropped while the job is still at it. The host has to stay locked
/// until then, or the next deploy would get in its way.
async fn locked<T: Send + 'static>(
    lock: &Arc<DeployLock>,
    job: impl FnOnce() -> T + Send + 'static,
) -> Result<T, RequestError> {
    let lock = Arc::clone(lock);
    tokio::task::spawn_blocking(move || {
        let _lock = lock;
        job()
    })
    .await
    .map_err(|err| RequestError::Internal(format!("deploy task failed: {err}")))
}

async fn serve_state(live: &Path) -> Result<Response<ResponseBody>, RequestError> {
    let live = live.to_owned();
    let state = tokio::task::spawn_blocking(move || DeployState::load(&live))
        .await
        .map_err(|err| RequestError::Internal(format!("state task failed: {err}")))?
        .map_err(|err| RequestError::Io("read deploy state", err))?
        .ok_or(RequestError::NotFound)?;
    let json = serde_json::to_vec(&state)
        .map_err(|err| RequestError::Internal(format!("serialize deploy state: {err}")))?;

    Ok(Response::builder()
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ETAG, revision_etag(&state.revision))
        .body(full_body(json))
        .expect("static response must build"))
}

fn revision_etag(revision: &str) -> String {
    format!("\"{revision}\"")
}

/// A request with `If-Match` only goes through if it names the revision
/// that is live right now. It's not really needed, but it might be a good
/// sanity check for clients if they have automated their deployments.
fn check_if_match(headers: &HeaderMap, current: Option<&DeployState>) -> Result<(), RequestError> {
    let Some(expected) = headers.get(header::IF_MATCH) else {
        return Ok(());
    };
    match current {
        Some(state) if expected == revision_etag(&state.revision).as_str() => Ok(()),
        _ => Err(RequestError::PreconditionFailed),
    }
}

type BodyReader = SyncIoBridge<DuplexStream>;

/// Streams the request body into `job`, which runs on a blocking thread,
/// without buffering all of it. Returns the number of bytes received.
async fn receive(
    body: Incoming,
    max_bytes: u64,
    job: impl FnOnce(BodyReader) -> Result<(), RequestError> + Send + 'static,
) -> Result<u64, RequestError> {
    let (mut tx, rx) = tokio::io::duplex(64 * 1024);
    let job = tokio::task::spawn_blocking(move || job(SyncIoBridge::new(rx)));

    let received = async {
        let mut received = 0;
        let mut chunks = BodyDataStream::new(body);
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk.map_err(|_| RequestError::PayloadTooLarge)?;
            received += chunk.len() as u64;
            if received > max_bytes {
                return Err(RequestError::PayloadTooLarge);
            }
            // a failed write means the job stopped reading, either because
            // it is done or because it rejected the upload
            if tx.write_all(&chunk).await.is_err() {
                break;
            }
        }
        Ok(received)
    }
    .await;

    // closing our end of the pipe is what lets the job see EOF.
    drop(tx);
    let done = job
        .await
        .map_err(|err| RequestError::Internal(format!("deploy task failed: {err}")))?;

    // an aborted upload usually breaks the job as well, and then the upload
    // error is the more useful one to report
    let received = received?;
    done?;
    Ok(received)
}

/// Stages what the upload changes about the `base` state in `staging`.
fn stage(
    operation: Operation,
    base: DeployState,
    staging: &Path,
    revision: String,
    mut body: impl Read,
) -> Result<(), RequestError> {
    let mut deployment = Deployment::stage(staging, base)
        .map_err(|err| RequestError::Io("set up deployment", err))?;

    match operation {
        Operation::Replace | Operation::Patch => apply_tar(body, &mut deployment)
            .map_err(|err| RequestError::BadRequest(format!("invalid archive: {err:#}")))?,
        Operation::PutFile(path) => apply_file(&mut deployment, path, &mut body)
            .map_err(|err| RequestError::BadRequest(format!("{err:#}")))?,
        Operation::DeleteFile(path) => {
            let existed = deployment
                .delete(&path)
                .map_err(|err| RequestError::Io("delete file", err))?;
            if !existed {
                return Err(RequestError::NotFound);
            }
        }
    }

    deployment
        .finish(revision)
        .map_err(|err| RequestError::Io("finish deployment", err))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operations_are_told_apart_by_method_and_path() {
        use Operation::*;
        let parse = |method, path| Operation::parse(&method, path);

        assert!(matches!(parse(Method::PUT, ""), Ok(Replace)));
        assert!(matches!(parse(Method::PATCH, ""), Ok(Patch)));
        assert!(
            matches!(parse(Method::PUT, "a/b.txt"), Ok(PutFile(p)) if p == Path::new("a/b.txt"))
        );
        assert!(matches!(parse(Method::DELETE, "a.txt"), Ok(DeleteFile(_))));

        assert!(parse(Method::DELETE, "").is_err());
        assert!(parse(Method::PATCH, "a.txt").is_err());
        assert!(parse(Method::PUT, "../a.txt").is_err());
        assert!(parse(Method::PUT, "./").is_err());
    }
}
