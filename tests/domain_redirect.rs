mod support;

use reqwest::StatusCode;

use support::TestServer;

const HOST: &str = "old.example.com";

fn server_redirecting(server: &TestServer, domain_redirect: &str) {
    server.configure_site(
        HOST,
        &format!(r#"{{ "enable_serve": true, "domain_redirect": {domain_redirect} }}"#),
    );
}

fn to(status: StatusCode, location: &str) -> (StatusCode, Option<String>) {
    (status, Some(location.to_owned()))
}

#[tokio::test]
async fn splat_keeps_the_path() {
    let server = TestServer::start().await;
    server_redirecting(
        &server,
        r#"{ "destination": "https://new.example.com/:splat", "code": 301 }"#,
    );
    let location = async |path: &str| server.location(&format!("/{HOST}{path}")).await;

    assert_eq!(
        location("/").await,
        to(StatusCode::MOVED_PERMANENTLY, "https://new.example.com/")
    );
    assert_eq!(
        location("/de/").await,
        to(StatusCode::MOVED_PERMANENTLY, "https://new.example.com/de/")
    );
    assert_eq!(
        location("/de").await,
        to(StatusCode::MOVED_PERMANENTLY, "https://new.example.com/de")
    );
    assert_eq!(
        location("/blog//2024/caf%C3%A9?ref=mail").await,
        to(
            StatusCode::MOVED_PERMANENTLY,
            "https://new.example.com/blog/2024/caf%C3%A9?ref=mail"
        )
    );
}

#[tokio::test]
async fn without_splat_everything_goes_to_one_place() {
    let server = TestServer::start().await;
    server_redirecting(&server, r#"{ "destination": "https://new.example.com/" }"#);
    let location = async |path: &str| server.location(&format!("/{HOST}{path}")).await;

    // 302 unless the config says otherwise.
    assert_eq!(
        location("/some/page.html").await,
        to(StatusCode::FOUND, "https://new.example.com/")
    );
    assert_eq!(
        location("/?q=mice").await,
        to(StatusCode::FOUND, "https://new.example.com/?q=mice")
    );
}

#[tokio::test]
async fn the_sites_content_is_ignored() {
    let server = TestServer::start().await;
    let resp = server
        .put_tar(&format!("/{HOST}/"), &[("index.html", b"home")])
        .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    server_redirecting(&server, r#"{ "destination": "https://new.example.com/" }"#);

    assert_eq!(
        server.location(&format!("/{HOST}/index.html")).await,
        to(StatusCode::FOUND, "https://new.example.com/")
    );
}

#[tokio::test]
async fn a_site_that_is_off_does_not_redirect() {
    let server = TestServer::start().await;
    server.configure_site(
        HOST,
        r#"{ "domain_redirect": { "destination": "https://new.example.com/" } }"#,
    );

    let (status, location) = server.location(&format!("/{HOST}/")).await;
    assert_eq!((status, location), (StatusCode::NOT_FOUND, None));
}
