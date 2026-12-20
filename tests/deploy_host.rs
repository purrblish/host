mod support;

use reqwest::{Method, StatusCode};

use support::TestServer;

const DEPLOY_HOST: &str = "deploy.example.net";
const SITE: &str = "early.example.com";

/// A server that tells sites apart by `Host` header, with a deploy host.
async fn server() -> TestServer {
    let server = TestServer::start_with(|state| {
        state.dev = false;
        state.deploy_host = Some(DEPLOY_HOST.into());
    })
    .await;
    server.configure_site(SITE, &support::site_config(true, true));
    server
}

#[tokio::test]
async fn deploy_host_takes_deploys_for_the_site_in_the_path() {
    let server = server().await;

    // However the host is spelled.
    let resp = server
        .deploy_request(Method::PUT, &format!("/{SITE}/"))
        .header("host", "Deploy.Example.net:443")
        .body(support::tar_of(&[("index.html", b"early")]))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let resp = server
        .deploy_request(Method::PUT, &format!("/{SITE}/about.html"))
        .header("host", DEPLOY_HOST)
        .body("about")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let resp = server
        .deploy_request(Method::GET, &format!("/{SITE}/purrblish.state.json"))
        .header("host", DEPLOY_HOST)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // The site is served under its own name...
    let resp = server.get_builder("/").header("host", SITE).send().await;
    assert_eq!(resp.unwrap().text().await.unwrap(), "early");
    let resp = server
        .get_builder("/about.html")
        .header("host", SITE)
        .send()
        .await;
    assert_eq!(resp.unwrap().text().await.unwrap(), "about");

    // ...and only there.
    let resp = server
        .get_builder(&format!("/{SITE}/"))
        .header("host", DEPLOY_HOST)
        .send()
        .await;
    assert_eq!(resp.unwrap().status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn deploy_host_still_wants_the_password_of_the_site() {
    let server = server().await;

    let resp = server
        .put_builder(&format!("/{SITE}/"))
        .header("host", DEPLOY_HOST)
        .basic_auth("deploy", Some("wrong"))
        .body(support::tar_of(&[("index.html", b"nope")]))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // Without a site in the path, there is nothing to deploy to.
    let resp = server
        .deploy_request(Method::PUT, "/")
        .header("host", DEPLOY_HOST)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}
