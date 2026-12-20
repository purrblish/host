mod content_type;
mod deploy;
mod error;
mod error_pages;
mod meta;
mod paths;
mod redirects;
pub mod settings;
mod site_config;
mod static_handler;
mod tls_ask;

use std::{convert::Infallible, io, sync::Arc, time::Duration};

use http_body_util::{BodyExt, Full, combinators::BoxBody};
use hyper::{
    Method, Request, Response,
    body::{Bytes, Incoming},
    header::{self, ACCESS_CONTROL_REQUEST_METHOD},
};
use tracing::{info, warn};

use crate::{error::RequestError, settings::AppState};

/// The one body type used everywhere. Something like axum's `Body` would be
/// nicer to use, but this works well enough for now.
pub(crate) type ResponseBody = BoxBody<Bytes, io::Error>;

pub(crate) fn empty_body() -> ResponseBody {
    full_body(Bytes::new())
}

pub(crate) fn full_body(data: impl Into<Bytes>) -> ResponseBody {
    Full::new(data.into())
        .map_err(|never| match never {})
        .boxed()
}

/// How long open requests get to finish after a shutdown signal.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(30);

/// Answers requests until the process is asked to stop.
//
// [ToDo] Support UnixListeners, too. The overhead of a TcpListener is kinda
// bonkers when the reverse proxy runs on the same host, but unix sockets are
// painful in development.
pub async fn run_accept_loop(listener: tokio::net::TcpListener, state: Arc<AppState>) {
    let connections = hyper_util::server::graceful::GracefulShutdown::new();
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);

    loop {
        let stream = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                // Most likely we are out of file descriptors, which passes.
                // Giving up here would take every site down.
                Err(err) => {
                    warn!("accept failed: {err}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
            _ = &mut shutdown => break,
        };

        let io = hyper_util::rt::TokioIo::new(stream);
        let state = Arc::clone(&state);
        let service = hyper::service::service_fn(move |req| {
            let state = Arc::clone(&state);
            async move { Ok::<_, Infallible>(handle_request(&state, req).await) }
        });

        // [ToDo] nginx supports http/2 upstreams for a while now. I don't
        // yet know if that's a significant perf increase, but it's easy
        // to make this support both.
        let connection = hyper::server::conn::http1::Builder::new().serve_connection(io, service);
        let connection = connections.watch(connection);
        tokio::spawn(async move {
            if let Err(err) = connection.await {
                warn!("connection error: {err}");
            }
        });
    }

    info!("shutdown signal received, finishing open requests");
    drop(listener);
    tokio::select! {
        _ = connections.shutdown() => info!("all requests finished, exiting"),
        _ = tokio::time::sleep(SHUTDOWN_GRACE) => {
            warn!("requests still open after {SHUTDOWN_GRACE:?}, exiting anyway");
        }
    }
}

/// Resolves on Ctrl-C, or on the SIGTERM of systemd, Docker and friends.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        let mut terminate = signal(SignalKind::terminate()).expect("SIGTERM handler must install");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
    }

    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

async fn handle_request(state: &AppState, req: Request<Incoming>) -> Response<ResponseBody> {
    match route(state, req).await {
        Ok(response) => response,
        Err(err) => error_pages::respond(&state.root_dir, err).await,
    }
}

async fn route(
    state: &AppState,
    req: Request<Incoming>,
) -> Result<Response<ResponseBody>, RequestError> {
    // the reverse proxy asks under whatever name it knows the server by, so
    // this is answered before the `Host` gets to mean anything.
    if req.method() == Method::GET && req.uri().path() == tls_ask::PATH {
        return tls_ask::handle(state, req.uri().query()).await;
    }

    let on_deploy_host = state.deploy_host.is_some() && header_host(&req) == state.deploy_host;
    let (host, rel_path) = resolve_host_and_path(state.dev || on_deploy_host, &req)?;

    let is_preflight = req.method() == Method::OPTIONS
        && req.headers().contains_key(ACCESS_CONTROL_REQUEST_METHOD);
    if is_preflight {
        return Ok(deploy::preflight());
    }

    let is_deploy = match *req.method() {
        Method::PUT | Method::PATCH | Method::DELETE => true,
        Method::GET => rel_path == meta::STATE_FILE,
        _ => false,
    };
    if is_deploy {
        return Ok(deploy::handle(state, req, &host, &rel_path).await);
    }

    // serving every site from the one origin of the deploy host would let
    // them at each other's cookies and storage, so that's not just annoying,
    // but maybe even a security issue. Let's not.
    if on_deploy_host {
        return Err(RequestError::NotFound);
    }
    static_handler::handle(state, req, host, rel_path).await
}

/// The normalized `Host` header, if the request has a usable one.
fn header_host<B>(req: &Request<B>) -> Option<String> {
    req.headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(normalize_host)
        .filter(|h| !h.is_empty())
}

/// The site a request is for, and the path within it. The `Host` header
/// names the site, unless `host_in_path` says the first path segment does.
fn resolve_host_and_path<B>(
    host_in_path: bool,
    req: &Request<B>,
) -> Result<(String, String), RequestError> {
    // whatever comes out of the decoding still has to pass the path checks
    // of the handlers, so an encoded `../` gets nowhere.
    let path = percent_encoding::percent_decode_str(req.uri().path())
        .decode_utf8()
        .map_err(|_| RequestError::BadRequest("invalid path".into()))?;
    let path = path.trim_start_matches('/');

    if host_in_path {
        if path.is_empty() {
            return Err(RequestError::BadRequest(
                "the first path segment has to be the host of a site".into(),
            ));
        }
        let (host, rest) = path.split_once('/').unwrap_or((path, ""));
        return Ok((normalize_host(host), rest.to_owned()));
    }

    let host =
        header_host(req).ok_or_else(|| RequestError::BadRequest("missing Host header".into()))?;
    Ok((host, path.to_owned()))
}

/// The one spelling of a host that names its site directory: lowercase,
/// without a port, and without the dot of a fully qualified `example.com.`.
pub(crate) fn normalize_host(host: &str) -> String {
    // only digits after the last colon are a port. the colons of an IPv6
    // address like `[::1]` are not. there could be easier ways of doing this,
    // like throwing it to a proper URL parse library, but... I think this is
    // good enough?
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    name.trim_end_matches('.').to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use hyper::StatusCode;

    use super::*;

    fn req(path: &str, host: Option<&str>) -> Request<()> {
        let mut builder = Request::builder().uri(path);
        if let Some(host) = host {
            builder = builder.header(header::HOST, host);
        }
        builder.body(()).unwrap()
    }

    #[test]
    fn hosts_are_normalized() {
        for (written, normalized) in [
            ("example.com", "example.com"),
            ("Example.COM", "example.com"),
            ("example.com:8080", "example.com"),
            ("example.com.", "example.com"),
            ("EXAMPLE.com.:443", "example.com"),
            ("127.0.0.1:8080", "127.0.0.1"),
            ("[::1]", "[::1]"),
            ("[::1]:8080", "[::1]"),
        ] {
            assert_eq!(normalize_host(written), normalized, "{written}");
        }
    }

    #[test]
    fn host_header_and_dev_segment_name_the_same_site() {
        let site = ("kittens.example.com".to_owned(), "a.html".to_owned());

        let r = req("/a.html", Some("Kittens.Example.com:8080"));
        assert_eq!(resolve_host_and_path(false, &r).unwrap(), site);

        let r = req("/Kittens.Example.com/a.html", Some("localhost:8080"));
        assert_eq!(resolve_host_and_path(true, &r).unwrap(), site);
    }

    #[test]
    fn requests_that_name_no_site_or_path_are_rejected() {
        for (host_in_path, path, host) in [
            (false, "/", None),
            (false, "/", Some(":8080")),
            (true, "/", Some("localhost:8080")),
            // Not UTF-8.
            (false, "/caf%E9.txt", Some("a.example.com")),
        ] {
            let err = resolve_host_and_path(host_in_path, &req(path, host)).unwrap_err();
            assert_eq!(err.status(), StatusCode::BAD_REQUEST, "{path} {host:?}");
        }
    }
}
