mod support;

use reqwest::StatusCode;

use support::TestServer;

const DEPLOY_HOST: &str = "deploy.example.net";

#[tokio::test]
async fn certificates_are_only_for_names_the_server_answers_for() {
    let server = TestServer::start_with(|state| {
        state.dev = false;
        state.deploy_host = Some(DEPLOY_HOST.into());
    })
    .await;
    server.configure_site("served.example.com", &support::site_config(true, false));
    server.configure_site(
        "deploy-only.example.com",
        &support::site_config(false, true),
    );
    server.configure_site("off.example.com", &support::site_config(false, false));
    std::fs::create_dir(server.root().join("no-config.example.com")).unwrap();
    std::fs::create_dir(server.root().join("_internal")).unwrap();

    for (query, status) in [
        ("?domain=served.example.com", StatusCode::OK),
        ("?domain=Served.Example.com.", StatusCode::OK),
        ("?x=1&domain=served%2Eexample.com", StatusCode::OK),
        ("?domain=deploy-only.example.com", StatusCode::OK),
        ("?domain=deploy.example.net", StatusCode::OK),
        ("?domain=off.example.com", StatusCode::NOT_FOUND),
        ("?domain=no-config.example.com", StatusCode::NOT_FOUND),
        ("?domain=unknown.example.com", StatusCode::NOT_FOUND),
        ("?domain=_internal", StatusCode::NOT_FOUND),
        ("?domain=..", StatusCode::NOT_FOUND),
        (
            "?domain=served.example.com%2F..%2Foff.example.com",
            StatusCode::NOT_FOUND,
        ),
        ("?domain=", StatusCode::NOT_FOUND),
        ("", StatusCode::NOT_FOUND),
    ] {
        let resp = server.get(&format!("/_internal/tls-ask{query}")).await;
        assert_eq!(resp.status(), status, "{query:?}");
    }
}
