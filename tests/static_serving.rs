mod support;

use reqwest::StatusCode;

use support::TestServer;

#[tokio::test]
async fn host_is_matched_case_insensitively() {
    let server = TestServer::start().await;
    // Site directories are lowercase, however the host is spelled.
    server.configure_site("case.example.com", &support::site_config(true, true));
    let resp = server
        .deploy_request(reqwest::Method::PUT, "/Case.Example.com/")
        .body(support::tar_of(&[("index.html", b"<h1>case</h1>")]))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    for path in ["/case.example.com/", "/CASE.example.COM/"] {
        let resp = server.get(path).await;
        assert_eq!(resp.status(), StatusCode::OK, "{path}");
        assert_eq!(resp.text().await.unwrap(), "<h1>case</h1>");
    }
    assert!(server.root().join("case.example.com/live").exists());
}

#[tokio::test]
async fn head_returns_headers_without_body() {
    let server = TestServer::start().await;
    server
        .put_tar("/head.example.com/", &[("index.html", b"meow meow!")])
        .await;

    let resp = server.head("/head.example.com/").await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["content-length"], "10");
    assert!(resp.bytes().await.unwrap().is_empty());
}

#[tokio::test]
async fn files_of_any_size_arrive_whole() {
    let server = TestServer::start().await;
    // Around the size that files are read in chunks of, and well past it.
    let sizes = [0, 1, 64 * 1024 - 1, 64 * 1024, 64 * 1024 + 1, 300 * 1024];
    let files: Vec<(String, Vec<u8>)> = sizes
        .into_iter()
        .map(|size| {
            let contents = (0..size).map(|i| (i % 251) as u8).collect();
            (format!("{size}.bin"), contents)
        })
        .collect();
    let entries: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(name, contents)| (name.as_str(), contents.as_slice()))
        .collect();
    let resp = server.put_tar("/sizes.example.com/", &entries).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    for (name, contents) in &files {
        let resp = server.get(&format!("/sizes.example.com/{name}")).await;
        assert_eq!(resp.status(), StatusCode::OK, "{name}");
        assert_eq!(
            resp.headers()["content-length"],
            contents.len().to_string().as_str(),
            "{name}"
        );
        assert_eq!(resp.bytes().await.unwrap().as_ref(), contents.as_slice());
    }
}

#[tokio::test]
async fn disabled_site_looks_like_a_missing_one() {
    let server = TestServer::start().await;
    server
        .put_tar("/hidden.example.com/", &[("index.html", b"boo")])
        .await;
    assert_eq!(
        server.get("/hidden.example.com/").await.status(),
        StatusCode::OK
    );

    server.configure_site("hidden.example.com", &support::site_config(false, true));
    let disabled = server.get("/hidden.example.com/").await;
    let missing = server.get("/nobody.example.com/").await;
    assert_eq!(disabled.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        disabled.text().await.unwrap(),
        missing.text().await.unwrap()
    );

    // Without a config, a site isn't served either.
    std::fs::remove_file(
        server
            .root()
            .join("hidden.example.com/purrblish.siteconfig.json"),
    )
    .unwrap();
    assert_eq!(
        server.get("/hidden.example.com/").await.status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn percent_encoded_paths_are_decoded() {
    let server = TestServer::start().await;
    server
        .put_tar(
            "/enc.example.com/",
            &[
                ("my file.txt", b"spaces"),
                ("caf\u{e9}/men\u{fc}.txt", b"unicode"),
                ("100%.txt", b"percent"),
            ],
        )
        .await;

    let resp = server.get("/enc.example.com/my%20file.txt").await;
    assert_eq!(resp.text().await.unwrap(), "spaces");
    let resp = server.get("/enc.example.com/caf%C3%A9/men%C3%BC.txt").await;
    assert_eq!(resp.text().await.unwrap(), "unicode");
    let resp = server.get("/enc.example.com/100%25.txt").await;
    assert_eq!(resp.text().await.unwrap(), "percent");

    // An encoded slash is still a slash, and can't be used to get out.
    let resp = server
        .get("/enc.example.com/..%2Fpurrblish.siteconfig.json")
        .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn directory_without_trailing_slash_redirects() {
    let server = TestServer::start().await;
    server
        .put_tar(
            "/redir.example.com/",
            &[("index.html", b"home"), ("blog/index.html", b"blog")],
        )
        .await;

    let location = async |path: &str| server.location(path).await;
    let moved = |to: &str| (StatusCode::MOVED_PERMANENTLY, Some(to.to_owned()));

    assert_eq!(
        location("/redir.example.com/blog").await,
        moved("/redir.example.com/blog/")
    );
    assert_eq!(
        location("/redir.example.com/blog?page=2").await,
        moved("/redir.example.com/blog/?page=2")
    );
    // In dev mode, the site's root is a directory like any other.
    assert_eq!(
        location("/redir.example.com").await,
        moved("/redir.example.com/")
    );
    // The redirect always stays on this server.
    assert_eq!(
        location("//redir.example.com/blog").await,
        moved("/redir.example.com/blog/")
    );

    assert_eq!(location("/redir.example.com/blog/").await.0, StatusCode::OK);
    assert_eq!(
        location("/redir.example.com/blog/index.html").await.0,
        StatusCode::OK
    );
    assert_eq!(
        location("/redir.example.com/nope").await.0,
        StatusCode::NOT_FOUND
    );

    // A client that follows the redirect ends up at the index page.
    let resp = server.get("/redir.example.com/blog").await;
    assert_eq!(resp.text().await.unwrap(), "blog");
}

#[tokio::test]
async fn site_can_bring_its_own_404_page() {
    let server = TestServer::start().await;
    server
        .put_tar(
            "/own404.example.com/",
            &[
                ("index.html", b"home"),
                ("404.html", b"<h1>site: nope</h1>"),
            ],
        )
        .await;

    let resp = server.get("/own404.example.com/missing/page.html").await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(resp.headers()["content-type"], "text/html");
    let etag = resp.headers()["etag"].clone();
    assert_eq!(resp.text().await.unwrap(), "<h1>site: nope</h1>");

    // A 404 is never "not modified", even if the client has seen the page.
    let resp = server
        .get_builder("/own404.example.com/missing/page.html")
        .header("if-none-match", etag)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let resp = server.head("/own404.example.com/missing").await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // The page itself is a regular file.
    let resp = server.get("/own404.example.com/404.html").await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn server_error_pages_come_from_the_internal_directory() {
    let server = TestServer::start().await;
    let internal = server.root().join("_internal");
    std::fs::create_dir(&internal).unwrap();
    std::fs::write(internal.join("404.html"), "<h1>server: nope</h1>").unwrap();
    std::fs::write(internal.join("400.html"), "<h1>server: what</h1>").unwrap();

    // An unknown site.
    let resp = server.get("/nobody.example.com/").await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(resp.headers()["content-type"], "text/html");
    assert_eq!(resp.text().await.unwrap(), "<h1>server: nope</h1>");

    // A site without a 404 page of its own.
    server
        .put_tar("/plain.example.com/", &[("index.html", b"home")])
        .await;
    let resp = server.get("/plain.example.com/missing.html").await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(resp.text().await.unwrap(), "<h1>server: nope</h1>");

    // A disabled site doesn't get to show its own page.
    server
        .put_tar("/hidden404.example.com/", &[("404.html", b"site page")])
        .await;
    server.configure_site("hidden404.example.com", &support::site_config(false, true));
    let resp = server.get("/hidden404.example.com/missing.html").await;
    assert_eq!(resp.text().await.unwrap(), "<h1>server: nope</h1>");

    // Other errors have their own page...
    let resp = server.get("/plain.example.com/..%2Fescape").await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(resp.text().await.unwrap(), "<h1>server: what</h1>");

    // ...or, without one, a line of text.
    let resp = reqwest::Client::new()
        .request(reqwest::Method::OPTIONS, server.url("/plain.example.com/"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(resp.text().await.unwrap(), "method not allowed");

    // The directory itself is not a site.
    let resp = server.get("/_internal/404.html").await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn deploy_api_errors_stay_plain_text() {
    let server = TestServer::start_in_prod_mode().await;
    let internal = server.root().join("_internal");
    std::fs::create_dir(&internal).unwrap();
    for code in [401, 403, 404] {
        std::fs::write(internal.join(format!("{code}.html")), "<h1>html</h1>").unwrap();
    }

    let resp = server
        .put_builder("/noconfig.example.com/")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        resp.text().await.unwrap(),
        "deployments are not enabled for this site"
    );

    server.configure_site("api.example.com", &support::site_config(true, true));
    let resp = server.get("/api.example.com/purrblish.state.json").await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(resp.text().await.unwrap(), "unauthorized");
}

#[tokio::test]
async fn content_type_is_never_left_to_guessing() {
    let server = TestServer::start().await;
    let rules = br#"{
        "/custom.bin": { "content-type": "application/x-cat", "x-content-type-options": "meow" },
        "/typed.unknown": { "content-type": "text/plain" }
    }"#;
    server
        .put_tar(
            "/types.example.com/",
            &[
                ("index.html", b"home"),
                ("data.bin", b"\x00\x01"),
                ("no-extension", b"<script>alert(1)</script>"),
                ("mystery.unknownext", b"\x00\x01"),
                ("typed.unknown", b"hi"),
                ("custom.bin", b"\x00\x01"),
                ("purrblish.headers.json", rules),
            ],
        )
        .await;
    let headers = async |path: &str| {
        let resp = server.get(&format!("/types.example.com/{path}")).await;
        let header = |name: &str| {
            resp.headers()
                .get(name)
                .map(|value| value.to_str().unwrap().to_owned())
        };
        (
            header("content-type").unwrap(),
            header("x-content-type-options"),
        )
    };
    let plain = |content_type: &str| (content_type.to_owned(), None);
    let nosniff = |content_type: &str| (content_type.to_owned(), Some("nosniff".to_owned()));

    // known types get their content type
    assert_eq!(headers("").await, plain("text/html"));
    assert_eq!(headers("data.bin").await, plain("application/octet-stream"));

    // unknown type that falls back to octet-stream gets `nosniff`
    assert_eq!(
        headers("no-extension").await,
        nosniff("application/octet-stream")
    );
    assert_eq!(
        headers("mystery.unknownext").await,
        nosniff("application/octet-stream")
    );

    // whatever the user sets is left untouched
    assert_eq!(headers("typed.unknown").await, plain("text/plain"));
    assert_eq!(
        headers("custom.bin").await,
        ("application/x-cat".to_owned(), Some("meow".to_owned()))
    );
}
