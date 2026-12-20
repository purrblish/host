use std::io;

use hyper::{Response, StatusCode, header};
use thiserror::Error;

use crate::{ResponseBody, full_body};

/// Everything a request handler can fail with. The `Display` output of the
/// 4xx variants is sent to the client; 5xx details only ever go to the logs.
#[derive(Debug, Error)]
pub enum RequestError {
    #[error("{0}")]
    BadRequest(String),

    #[error("unauthorized")]
    Unauthorized,

    #[error("deployments are not enabled for this site")]
    DeployDisabled,

    #[error("not found")]
    NotFound,

    #[error("method not allowed")]
    MethodNotAllowed,

    #[error("{0}")]
    Conflict(&'static str),

    #[error("the site has been deployed to in the meantime")]
    PreconditionFailed,

    #[error("upload too large or aborted")]
    PayloadTooLarge,

    /// A failed filesystem operation, labelled with what was attempted.
    #[error("{0}: {1}")]
    Io(&'static str, #[source] io::Error),

    #[error("{0}")]
    Internal(String),
}

impl RequestError {
    pub fn status(&self) -> StatusCode {
        match self {
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::DeployDisabled => StatusCode::FORBIDDEN,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::MethodNotAllowed => StatusCode::METHOD_NOT_ALLOWED,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::PreconditionFailed => StatusCode::PRECONDITION_FAILED,
            Self::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::Io(..) | Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn into_response(self) -> Response<ResponseBody> {
        let status = self.status();
        let message = if status.is_server_error() {
            "internal error".to_owned()
        } else {
            self.to_string()
        };

        let mut response = Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "text/plain");
        if status == StatusCode::UNAUTHORIZED {
            response = response.header(header::WWW_AUTHENTICATE, r#"Basic realm="purrblish""#);
        }
        response
            .body(full_body(message))
            .expect("static error response must build")
    }
}

#[cfg(test)]
mod tests {
    use http_body_util::BodyExt;

    use super::*;

    #[tokio::test]
    async fn server_errors_are_redacted() {
        let io = io::Error::other("/etc/shadow not readable");
        for err in [
            RequestError::Internal("very secret".into()),
            RequestError::Io("read", io),
        ] {
            let response = err.into_response();
            assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
            let body = response.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(body, "internal error");
        }
    }
}
