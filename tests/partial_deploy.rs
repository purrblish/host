mod support;

use chrono::{DateTime, Utc};
use reqwest::{Method, StatusCode};

use support::{TestServer, etag};

#[tokio::test]
async fn patch_changes_only_what_it_contains() {
    let server = TestServer::start().await;
    server
        .put_tar(
            "/patch.example.com/",
            &[
                ("index.html", b"v1"),
                ("keep.txt", b"keep"),
                ("old/gone.txt", b"gone"),
            ],
        )
        .await;
    let index_v1 = etag(&server.get("/patch.example.com/").await);
    let keep_v1 = etag(&server.get("/patch.example.com/keep.txt").await);

    let resp = server
        .patch_tar(
            "/patch.example.com/",
            &[
                ("index.html", b"v2"),
                ("new/added.txt", b"added"),
                ("purrblish.delete.json", br#"["old/gone.txt"]"#),
            ],
        )
        .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let index = server.get("/patch.example.com/").await;
    assert_ne!(etag(&index), index_v1);
    assert_eq!(index.text().await.unwrap(), "v2");

    let keep = server.get("/patch.example.com/keep.txt").await;
    assert_eq!(etag(&keep), keep_v1);
    assert_eq!(keep.text().await.unwrap(), "keep");

    let added = server.get("/patch.example.com/new/added.txt").await;
    assert_eq!(added.text().await.unwrap(), "added");

    let gone = server.get("/patch.example.com/old/gone.txt").await;
    assert_eq!(gone.status(), StatusCode::NOT_FOUND);

    assert_eq!(
        server.site_entries("patch.example.com"),
        ["live", "purrblish.siteconfig.json"]
    );
}

#[tokio::test]
async fn single_files_can_be_put_and_deleted() {
    let server = TestServer::start().await;
    server
        .put_tar("/file.example.com/", &[("index.html", b"home")])
        .await;

    let resp = server
        .put("/file.example.com/notes/today.txt", "meow")
        .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let file = server.get("/file.example.com/notes/today.txt").await;
    assert_eq!(file.status(), StatusCode::OK);
    assert_eq!(file.headers()["content-type"], "text/plain");
    assert_eq!(file.text().await.unwrap(), "meow");
    // The rest of the site is still there.
    let home = server.get("/file.example.com/").await;
    assert_eq!(home.text().await.unwrap(), "home");

    let resp = server
        .put("/file.example.com/notes/today.txt", "purr")
        .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let file = server.get("/file.example.com/notes/today.txt").await;
    assert_eq!(file.text().await.unwrap(), "purr");

    let resp = server.delete("/file.example.com/notes/today.txt").await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let file = server.get("/file.example.com/notes/today.txt").await;
    assert_eq!(file.status(), StatusCode::NOT_FOUND);

    let resp = server.delete("/file.example.com/notes/today.txt").await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn state_lists_files_for_deployers_only() {
    let server = TestServer::start_in_prod_mode().await;
    let deployed = server
        .put_tar(
            "/state.example.com/",
            &[("index.html", b"hi"), ("css/site.css", b"body {}")],
        )
        .await;

    let state = server.state("state.example.com").await;
    let files = state["files"].as_object().unwrap();
    assert_eq!(
        files.keys().collect::<Vec<_>>(),
        ["css/site.css", "index.html"]
    );
    let css = &files["css/site.css"];
    assert_eq!(css["hash"], blake3::hash(b"body {}").to_hex().to_string());
    assert_eq!(css["size"], 7);
    let modified: DateTime<Utc> = css["modified"].as_str().unwrap().parse().unwrap();
    let served = server
        .get_builder("/css/site.css")
        .header("host", "state.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(
        served.headers()["last-modified"],
        httpdate::fmt_http_date(modified.into()).as_str()
    );
    // The revision is what the deploy answered with.
    assert_eq!(
        format!("\"{}\"", state["revision"].as_str().unwrap()),
        etag(&deployed)
    );

    // Without credentials there is nothing to see, by any method.
    let resp = server.get("/state.example.com/purrblish.state.json").await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let resp = server.head("/state.example.com/purrblish.state.json").await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let resp = server.get("/state.example.com/index.html.purrmeta").await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn if_match_rejects_changes_to_another_revision() {
    let server = TestServer::start().await;
    let v1 = etag(
        &server
            .put_tar("/match.example.com/", &[("index.html", b"v1")])
            .await,
    );
    let put_index = |revision: &str, body: &'static str| {
        server
            .deploy_request(Method::PUT, "/match.example.com/index.html")
            .header("if-match", revision)
            .body(body)
            .send()
    };

    let resp = put_index(&v1, "v2").await.unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let v2 = etag(&resp);
    assert_ne!(v1, v2);

    // v1 is not live anymore.
    let resp = put_index(&v1, "stale").await.unwrap();
    assert_eq!(resp.status(), StatusCode::PRECONDITION_FAILED);
    let index = server.get("/match.example.com/").await;
    assert_eq!(index.text().await.unwrap(), "v2");

    let resp = put_index(&v2, "v3").await.unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn partial_changes_need_a_full_deploy_first() {
    let server = TestServer::start().await;

    let resp = server.put("/fresh.example.com/index.html", "hi").await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    let resp = server
        .patch_tar("/fresh.example.com/", &[("index.html", b"hi")])
        .await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);

    assert_eq!(
        server.site_entries("fresh.example.com"),
        ["purrblish.siteconfig.json"]
    );
}

#[tokio::test]
async fn failed_patch_changes_nothing() {
    let server = TestServer::start().await;
    server
        .put_tar("/fail.example.com/", &[("index.html", b"v1")])
        .await;
    let before = server.state("fail.example.com").await;

    let resp = server
        .patch_tar(
            "/fail.example.com/",
            &[("index.html", b"v2"), ("evil.purrmeta", b"{}")],
        )
        .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let index = server.get("/fail.example.com/").await;
    assert_eq!(index.text().await.unwrap(), "v1");
    assert_eq!(server.state("fail.example.com").await, before);
    assert_eq!(
        server.site_entries("fail.example.com"),
        ["live", "purrblish.siteconfig.json"]
    );
}

#[tokio::test]
async fn patch_can_replace_header_rules() {
    let server = TestServer::start().await;
    server
        .put_tar("/rules.example.com/", &[("index.html", b"hi")])
        .await;

    let rules = br#"{ "*.html": { "x-cat": "meow" } }"#;
    let resp = server
        .patch_tar("/rules.example.com/", &[("purrblish.headers.json", rules)])
        .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let index = server.get("/rules.example.com/").await;
    assert_eq!(index.headers()["x-cat"], "meow");

    // Files pushed later get the stored rules as well.
    server.put("/rules.example.com/about.html", "about").await;
    let about = server.get("/rules.example.com/about.html").await;
    assert_eq!(about.headers()["x-cat"], "meow");
}

#[tokio::test]
async fn deploy_cleans_up_leftovers_of_earlier_deploys() {
    let server = TestServer::start().await;
    server
        .put_tar("/mess.example.com/", &[("index.html", b"v1")])
        .await;

    let site = server.root().join("mess.example.com");
    let leftover = site.join("next-1700000000000-0000dead");
    std::fs::create_dir_all(leftover.join("sub")).unwrap();
    std::fs::write(leftover.join("sub/junk.txt"), "junk").unwrap();

    let resp = server.put("/mess.example.com/index.html", "v2").await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let index = server.get("/mess.example.com/").await;
    assert_eq!(index.text().await.unwrap(), "v2");
    assert_eq!(
        server.site_entries("mess.example.com"),
        ["live", "purrblish.siteconfig.json"]
    );
}

#[tokio::test]
async fn files_and_directories_can_trade_places() {
    let server = TestServer::start().await;
    server
        .put_tar(
            "/trade.example.com/",
            &[("index.html", b"home"), ("docs", b"file")],
        )
        .await;

    let resp = server
        .patch_tar(
            "/trade.example.com/",
            &[
                ("purrblish.delete.json", br#"["docs"]"#),
                ("docs/index.html", b"directory"),
            ],
        )
        .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let docs = server.get("/trade.example.com/docs/").await;
    assert_eq!(docs.text().await.unwrap(), "directory");

    let resp = server
        .patch_tar(
            "/trade.example.com/",
            &[
                ("purrblish.delete.json", br#"["docs/index.html"]"#),
                ("docs", b"file again"),
            ],
        )
        .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let docs = server.get("/trade.example.com/docs").await;
    assert_eq!(docs.text().await.unwrap(), "file again");
}
