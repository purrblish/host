mod support;

use reqwest::StatusCode;

use support::TestServer;

#[tokio::test]
async fn deploy_creates_live_tree_and_replaces_it_on_redeploy() {
    let server = TestServer::start().await;

    let resp = server
        .put_tar(
            "/new.example.com/",
            &[
                ("index.html", b"<h1>v1</h1>"),
                ("only-in-v1.txt", b"gone later"),
            ],
        )
        .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let resp = server.get("/new.example.com/").await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["content-type"], "text/html");
    for header in ["etag", "last-modified"] {
        assert!(resp.headers().contains_key(header), "{header}");
    }
    assert_eq!(resp.text().await.unwrap(), "<h1>v1</h1>");

    let resp = server
        .put_tar("/new.example.com/", &[("index.html", b"<h1>v2</h1>")])
        .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let resp = server.get("/new.example.com/").await;
    assert_eq!(resp.text().await.unwrap(), "<h1>v2</h1>");

    let resp = server.get("/new.example.com/only-in-v1.txt").await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    assert_eq!(
        server.site_entries("new.example.com"),
        ["live", "purrblish.siteconfig.json"]
    );
}

#[tokio::test]
async fn deploy_enforces_upload_size_limit() {
    let server = TestServer::start_with(|state| state.max_upload_bytes = 1024).await;

    let resp = server.put("/x.example.com/", vec![0u8; 4096]).await;
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn deploy_headers_manifest_controls_response_headers() {
    let server = TestServer::start().await;

    let manifest = br#"{
        "*.custom": {
            "custom-header": "value"
        },
        "/test.html": {
            "cache-control": "no-cache",
            "content-type": "text/plain"
        },
        "/downloads/*/*.exe": {
            "content-disposition": "attachment"
        }
    }"#;

    let deploy_resp = server
        .put_tar(
            "/hdr.example.com/",
            &[
                // The rules are for the files on either side of them.
                ("test.custom", b"custom"),
                ("purrblish.headers.json", manifest),
                ("test.html", b"html"),
                ("downloads/v1/app.exe", b"bin"),
            ],
        )
        .await;
    assert_eq!(deploy_resp.status(), StatusCode::NO_CONTENT);

    assert!(
        !server
            .root()
            .join("hdr.example.com/live/purrblish.headers.json")
            .exists()
    );

    let custom = server.get("/hdr.example.com/test.custom").await;
    assert_eq!(custom.headers()["custom-header"], "value");

    let html = server.get("/hdr.example.com/test.html").await;
    assert_eq!(html.headers()["cache-control"], "no-cache");
    assert_eq!(html.headers()["content-type"], "text/plain");

    let exe = server.get("/hdr.example.com/downloads/v1/app.exe").await;
    assert_eq!(exe.headers()["content-disposition"], "attachment");
}

#[tokio::test]
async fn deploy_rejects_header_rules_that_cannot_be_served() {
    let server = TestServer::start().await;

    for (broken, complaint) in [
        (&br#"{ "*": { "x cat": "meow" } }"#[..], "not a header"),
        (
            br#"{ "*": { "transfer-encoding": "chunked" } }"#,
            "not a header",
        ),
        (br#"{ "*": { "x-cat": "me\now" } }"#, "invalid value"),
        (br#"{ "[": { "x-cat": "meow" } }"#, "pattern"),
    ] {
        let resp = server
            .put_tar(
                "/badrules.example.com/",
                &[("index.html", b"hi"), ("purrblish.headers.json", broken)],
            )
            .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let message = resp.text().await.unwrap();
        assert!(message.contains(complaint), "{message}");
    }
    assert_eq!(
        server.site_entries("badrules.example.com"),
        ["purrblish.siteconfig.json"]
    );
}

#[tokio::test]
async fn deploy_requires_a_matching_password() {
    let server = TestServer::start_in_prod_mode().await;
    server.configure_site("auth.example.com", &support::site_config(true, true));
    let tar = support::tar_of(&[("index.html", b"secret")]);

    let resp = server
        .put_builder("/auth.example.com/")
        .body(tar.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert!(
        resp.headers()
            .get("www-authenticate")
            .is_some_and(|v| v.as_bytes().starts_with(b"Basic"))
    );

    let resp = server
        .put_builder("/auth.example.com/")
        .basic_auth("deploy", Some("wrong"))
        .body(tar.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert!(!server.root().join("auth.example.com/live").exists());

    // The username doesn't matter.
    let resp = server
        .put_builder("/auth.example.com/")
        .basic_auth("whoever", Some(support::DEPLOY_PASSWORD))
        .body(tar)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn deploy_is_refused_unless_enabled() {
    let server = TestServer::start().await;
    server.configure_site("off.example.com", &support::site_config(true, false));

    // Valid credentials, but the site has deploys turned off...
    let resp = server
        .put_tar("/off.example.com/", &[("index.html", b"x")])
        .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // ...or has no config at all.
    let resp = server
        .put_builder("/unconfigured.example.com/")
        .basic_auth("deploy", Some(support::DEPLOY_PASSWORD))
        .body(support::tar_of(&[("index.html", b"x")]))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert!(!server.root().join("unconfigured.example.com").exists());
}

#[tokio::test]
async fn browsers_may_deploy_from_any_origin() {
    let server = TestServer::start_in_prod_mode().await;

    // The preflight carries no password and is approved for any site.
    let resp = reqwest::Client::new()
        .request(reqwest::Method::OPTIONS, server.url("/cors.example.com/"))
        .header("origin", "https://tool.example")
        .header("access-control-request-method", "PUT")
        .header("access-control-request-headers", "authorization, if-match")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let headers = resp.headers();
    assert_eq!(headers["access-control-allow-origin"], "*");
    assert!(
        headers["access-control-allow-methods"]
            .to_str()
            .unwrap()
            .contains("PUT")
    );
    let allowed = headers["access-control-allow-headers"].to_str().unwrap();
    for header in ["authorization", "content-type", "if-match"] {
        assert!(allowed.contains(header), "{header}");
    }

    // The requests themselves, and their errors, can be read, revision
    // included.
    let resp = server
        .put_tar("/cors.example.com/", &[("index.html", b"hi")])
        .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert_eq!(resp.headers()["access-control-allow-origin"], "*");
    assert_eq!(resp.headers()["access-control-expose-headers"], "etag");

    let resp = server
        .put_builder("/cors.example.com/")
        .basic_auth("deploy", Some("wrong"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(resp.headers()["access-control-allow-origin"], "*");

    // Serving the site is left to its header rules.
    let resp = server
        .get_builder("/")
        .header("host", "cors.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(!resp.headers().contains_key("access-control-allow-origin"));
    // An OPTIONS that isn't a preflight is not for the deploy API.
    let resp = reqwest::Client::new()
        .request(reqwest::Method::OPTIONS, server.url("/"))
        .header("host", "cors.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
}
