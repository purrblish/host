use std::path::Path;

use hyper::{
    Response,
    header::{self, HeaderValue},
};
use tracing::error;

use crate::{ResponseBody, error::RequestError, full_body};

/// Holds a `<status code>.html` for every error that has a page. It sits
/// among the sites, but has no config and so is never served as one. Note that
/// error pages or even this directory might not even exist.
pub const INTERNAL_DIR: &str = "_internal";

pub async fn respond(root_dir: &Path, err: RequestError) -> Response<ResponseBody> {
    let status = err.status();
    if status.is_server_error() {
        error!("{err}");
    }

    let page = root_dir
        .join(INTERNAL_DIR)
        .join(format!("{}.html", status.as_u16()));
    let mut response = err.into_response();
    if let Ok(html) = tokio::fs::read(page).await {
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
        *response.body_mut() = full_body(html);
    }
    response
}
