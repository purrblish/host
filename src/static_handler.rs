mod accept_encoding;

use std::{fs::File, io::ErrorKind, path::Path};

use futures_util::StreamExt;
use http_body_util::{StreamBody, combinators::BoxBody};
use hyper::{
    HeaderMap, Method, Request, Response, StatusCode, Uri,
    body::{Frame, Incoming},
    header::{self, HeaderValue},
};
use tokio_util::io::ReaderStream;

use self::accept_encoding::choose_encoding;

use crate::{
    ResponseBody, empty_body,
    error::RequestError,
    meta::{PurrMeta, is_reserved, load_purrmeta},
    paths::{append_safe_path, host_dir},
    redirects,
    settings::{AppState, LIVE_DIR},
    site_config::SiteConfig,
};

/// We special-case 404 inside the site so that folks can have their own custom
/// error page. If there's ever a password protection feature, this might have
/// to be rewritten.
const NOT_FOUND_PAGE: &str = "404.html";

/// The most a file is read and sent at a time. Every chunk is a trip to
/// the blocking pool, which makes small ones slow. Large ones cost memory:
/// a few of them are in flight per connection while a big file is sent.
/// nginx only has 4k or 8k chunks, but... let's try this.
const MAX_CHUNK_BYTES: u64 = 64 * 1024;

pub async fn handle(
    state: &AppState,
    req: Request<Incoming>,
    host: String,
    rel_path: String,
) -> Result<Response<ResponseBody>, RequestError> {
    if !matches!(*req.method(), Method::GET | Method::HEAD) {
        return Err(RequestError::MethodNotAllowed);
    }
    let host_root = host_dir(&state.root_dir, &host)
        .ok_or_else(|| RequestError::BadRequest("invalid host".into()))?;
    let dev = state.dev;

    // Finding what to answer with takes a handful of short filesystem
    // calls. They share one trip to the blocking pool instead of making
    // one each.
    // See https://github.com/tokio-rs/tokio/issues/3664
    tokio::task::spawn_blocking(move || respond(&req, dev, &host, &host_root, &rel_path))
        .await
        .map_err(|err| RequestError::Internal(format!("serving task failed: {err}")))?
}

fn respond(
    req: &Request<Incoming>,
    dev: bool,
    host: &str,
    host_root: &Path,
    rel_path: &str,
) -> Result<Response<ResponseBody>, RequestError> {
    let config = SiteConfig::load_blocking(host_root)?;
    if !config.enable_serve {
        return Err(RequestError::NotFound);
    }
    if let Some(domain_redirect) = config.domain_redirect {
        let rule = domain_redirect.rule();
        // `/de/` and `/de` can be different pages on the destination, so the
        // trailing slash survives the cleanup.
        let mut path = redirects::clean_path(rel_path);
        if rel_path.ends_with('/') && !path.is_empty() {
            path.push('/');
        }
        let location = rule
            .destination_for(&path)
            .unwrap_or_else(|| rule.destination.clone());
        return redirect_keeping_query(req, rule.status(), location);
    }

    let live = host_root.join(LIVE_DIR);
    match serve(req, &live, rel_path, StatusCode::OK) {
        Err(RequestError::NotFound) => {}
        served => return served,
    }

    if let Some((status, destination)) = redirects::find(&live, rel_path) {
        // in dev mode, the site's paths start after the host segment.
        let site_root = if dev {
            format!("/{host}")
        } else {
            String::new()
        };
        let location = match destination.strip_prefix('/') {
            // a single slash, because `//host/` would lead to another site.
            Some(path) => format!("{site_root}/{}", path.trim_start_matches('/')),
            None => destination,
        };
        return redirect_keeping_query(req, status, location);
    }

    serve(req, &live, NOT_FOUND_PAGE, StatusCode::NOT_FOUND)
}

/// A redirect for a rule of the site. The query tags along, unless the
/// destination has other plans. not that this is ever used anywhere on our
/// end, but...
fn redirect_keeping_query(
    req: &Request<Incoming>,
    status: StatusCode,
    location: String,
) -> Result<Response<ResponseBody>, RequestError> {
    let query = req.uri().query().filter(|_| !location.contains(['?', '#']));
    redirect(status, location, query)
}

fn redirect(
    status: StatusCode,
    mut location: String,
    query: Option<&str>,
) -> Result<Response<ResponseBody>, RequestError> {
    if let Some(query) = query {
        location = format!("{location}?{query}");
    }
    Response::builder()
        .status(status)
        .header(header::LOCATION, location)
        .body(empty_body())
        .map_err(|err| RequestError::Internal(format!("broken redirect: {err}")))
}

/// Answers with the file at `rel_path` in the `live` directory, using the
/// given status if all goes well.
fn serve(
    req: &Request<Incoming>,
    live: &Path,
    rel_path: &str,
    status: StatusCode,
) -> Result<Response<ResponseBody>, RequestError> {
    let mut path = append_safe_path(live, rel_path)
        .ok_or_else(|| RequestError::BadRequest("invalid path".into()))?;
    if is_reserved(Path::new(rel_path)) {
        return Err(RequestError::NotFound);
    }

    let is_dir = std::fs::metadata(&path)
        .map_err(|_| RequestError::NotFound)?
        .is_dir();
    if is_dir {
        // the relative links of an index page only work if the URL of its
        // directory ends with a slash. so let's redirect that. technically
        // not default server behavior, but this is one of those things that
        // just make sense imho.
        if !req.uri().path().ends_with('/') {
            return redirect_to_directory(req.uri());
        }
        path.push("index.html");
    }

    let meta = load_purrmeta(&path).unwrap_or_default();
    let (file, variant) = open(req.headers(), &path, &meta)?;
    let file_meta = file
        .metadata()
        .map_err(|err| RequestError::Io("stat file", err))?;
    if !file_meta.is_file() {
        return Err(RequestError::NotFound);
    }

    // the sidecar has the headers shared by `200` and `304` responses. what
    // is left for us depends on the request.
    let mut headers = HeaderMap::try_from(&meta.headers)
        .map_err(|err| RequestError::Internal(format!("broken headers: {err}")))?;

    // a variant has other bytes than the file it stands in for, so it is
    // validated with an `ETag` of its own. the rest of the headers are shared,
    // because it'd be a bit of a pain to users otherwise.
    let content_encoding = variant.map(|variant| {
        headers.insert(header::ETAG, variant.etag);
        variant.encoding
    });

    // early bail for valid requests with current cache tags.
    if status == StatusCode::OK && etag_matches(req.headers(), headers.get(header::ETAG)) {
        return Ok(response(StatusCode::NOT_MODIFIED, headers, empty_body()));
    }

    if let Some(encoding) = content_encoding {
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static(encoding));
    }

    // explicitly set, because the answer to a HEAD has no body to take it from
    headers.insert(header::CONTENT_LENGTH, file_meta.len().into());

    let body = if req.method() == Method::HEAD {
        empty_body()
    } else {
        // a file that fits into one chunk gets a buffer of just its size
        let chunk_bytes = file_meta.len().min(MAX_CHUNK_BYTES) as usize;
        let chunks = ReaderStream::with_capacity(tokio::fs::File::from_std(file), chunk_bytes);
        BoxBody::new(StreamBody::new(chunks.map(|chunk| chunk.map(Frame::data))))
    };
    Ok(response(status, headers, body))
}

fn response(status: StatusCode, headers: HeaderMap, body: ResponseBody) -> Response<ResponseBody> {
    let mut response = Response::new(body);
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}

/// Sends the client to the same URL with a slash at the end of the path.
fn redirect_to_directory(uri: &Uri) -> Result<Response<ResponseBody>, RequestError> {
    let location = format!("/{}/", uri.path().trim_start_matches('/'));
    redirect(StatusCode::MOVED_PERMANENTLY, location, uri.query())
}

struct Variant {
    encoding: &'static str,
    etag: HeaderValue,
}

/// Opens the file to send for `path`: a precompressed variant if the file
/// was deployed with one the client accepts, the file itself otherwise.
fn open(
    request_headers: &HeaderMap,
    path: &Path,
    meta: &PurrMeta,
) -> Result<(File, Option<Variant>), RequestError> {
    let variant = request_headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|accepted| choose_encoding(accepted.to_str().ok()?, &meta.alternate_encodings));
    if let Some((encoding, extension)) = variant {
        let variant_path = path.with_added_extension(extension);
        // a variant that can't be told apart from the file it stands in for
        // would poison caches, so without an `ETag` it does not get served.
        let etag = load_purrmeta(&variant_path)
            .and_then(|meta| HeaderValue::try_from(meta.headers.get("etag")?).ok());
        if let Some(etag) = etag
            && let Ok(file) = File::open(&variant_path)
        {
            return Ok((file, Some(Variant { encoding, etag })));
        }
    }

    match File::open(path) {
        Ok(file) => Ok((file, None)),
        Err(err) if err.kind() == ErrorKind::NotFound => Err(RequestError::NotFound),
        Err(err) => Err(RequestError::Io("open file", err)),
    }
}

/// Whether `If-None-Match` names the ETag. The comparison is the weak one:
/// a proxy that compresses on the fly hands our ETag out as `W/"..."`.
fn etag_matches(request_headers: &HeaderMap, etag: Option<&HeaderValue>) -> bool {
    let if_none_match = request_headers
        .get(header::IF_NONE_MATCH)
        .and_then(|h| h.to_str().ok());
    let (Some(etag), Some(if_none_match)) = (etag, if_none_match) else {
        return false;
    };

    if_none_match
        .split(',')
        .map(|candidate| candidate.trim().trim_start_matches("W/"))
        .any(|candidate| candidate == "*" || etag == candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn if_none_match_is_compared_weakly() {
        let etag = HeaderValue::from_static("\"abc\"");
        let matches = |if_none_match: &'static str| {
            let mut headers = HeaderMap::new();
            headers.insert(
                header::IF_NONE_MATCH,
                HeaderValue::from_static(if_none_match),
            );
            etag_matches(&headers, Some(&etag))
        };

        assert!(matches("\"abc\""));
        assert!(matches("W/\"abc\""));
        assert!(matches("\"other\", W/\"abc\""));
        assert!(matches("*"));
        assert!(!matches("\"other\""));
        assert!(!matches("abc"));
        assert!(!etag_matches(&HeaderMap::new(), Some(&etag)));
    }
}
