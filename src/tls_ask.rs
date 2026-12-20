use hyper::{Response, StatusCode};

use crate::{
    ResponseBody, empty_body, error::RequestError, normalize_host, paths::host_dir,
    settings::AppState, site_config::SiteConfig,
};

pub const PATH: &str = "/_internal/tls-ask";

pub async fn handle(
    state: &AppState,
    query: Option<&str>,
) -> Result<Response<ResponseBody>, RequestError> {
    let status = if is_answered_here(state, query).await? {
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    };
    Ok(Response::builder()
        .status(status)
        .body(empty_body())
        .expect("static response must build"))
}

/// Whether the `domain` of the query is the deploy host, or a site that is
/// served or takes deploys under its own name.
async fn is_answered_here(state: &AppState, query: Option<&str>) -> Result<bool, RequestError> {
    let domain = query
        .unwrap_or_default()
        .split('&')
        .find_map(|pair| pair.strip_prefix("domain="))
        .and_then(|domain| {
            percent_encoding::percent_decode_str(domain)
                .decode_utf8()
                .ok()
        });
    let Some(domain) = domain.as_deref().map(normalize_host) else {
        return Ok(false);
    };

    if state.deploy_host.as_deref() == Some(domain.as_str()) {
        return Ok(true);
    }
    let Some(host_root) = host_dir(&state.root_dir, &domain) else {
        return Ok(false);
    };
    let config = SiteConfig::load(&host_root).await?;
    Ok(config.enable_serve || config.enable_deploy)
}
