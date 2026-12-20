mod support;

use reqwest::StatusCode;

use support::TestServer;

const HOST: &str = "moved.example.com";

const REDIRECTS: &[u8] = br#"[
    { "source": "/old.html", "destination": "/new.html", "code": 301 },
    { "source": "/temporary", "destination": "/new.html" },
    { "source": "/blog/*", "destination": "/posts/:splat", "code": 308 },
    { "source": "/chat", "destination": "https://chat.example.com/room" },
    { "source": "/search", "destination": "/find?engine=cat" },
    { "source": "/index.html", "destination": "/never" },
    { "source": "/go/*", "destination": "/:splat" }
]"#;

async fn server_with_redirects() -> TestServer {
    let server = TestServer::start().await;
    let resp = server
        .put_tar(
            &format!("/{HOST}/"),
            &[
                ("index.html", b"home"),
                ("new.html", b"new"),
                ("404.html", b"site: nope"),
                ("purrblish.redirects.json", REDIRECTS),
            ],
        )
        .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    server
}

/// The test server runs in dev mode, where a site's paths start after its
/// host segment.
fn to(status: StatusCode, location: &str) -> (StatusCode, Option<String>) {
    (status, Some(location.to_owned()))
}

#[tokio::test]
async fn missing_paths_follow_the_sites_redirects() {
    let server = server_with_redirects().await;
    let location = async |path: &str| server.location(&format!("/{HOST}{path}")).await;

    assert_eq!(
        location("/old.html").await,
        to(StatusCode::MOVED_PERMANENTLY, "/moved.example.com/new.html")
    );
    // 302 unless the rule says otherwise.
    assert_eq!(
        location("/temporary").await,
        to(StatusCode::FOUND, "/moved.example.com/new.html")
    );
    assert_eq!(
        location("/temporary/").await,
        to(StatusCode::FOUND, "/moved.example.com/new.html")
    );
    assert_eq!(
        location("/chat").await,
        to(StatusCode::FOUND, "https://chat.example.com/room")
    );

    // A client that follows along gets the new page.
    let resp = server.get(&format!("/{HOST}/old.html")).await;
    assert_eq!(resp.text().await.unwrap(), "new");
}

#[tokio::test]
async fn splat_carries_the_rest_of_the_path() {
    let server = server_with_redirects().await;
    let location = async |path: &str| server.location(&format!("/{HOST}{path}")).await;

    assert_eq!(
        location("/blog/2024/hello.html").await,
        to(
            StatusCode::PERMANENT_REDIRECT,
            "/moved.example.com/posts/2024/hello.html"
        )
    );
    assert_eq!(
        location("/blog/my%20caf%C3%A9").await,
        to(
            StatusCode::PERMANENT_REDIRECT,
            "/moved.example.com/posts/my%20caf%C3%A9"
        )
    );
    assert_eq!(
        location("/blog").await,
        to(StatusCode::PERMANENT_REDIRECT, "/moved.example.com/posts/")
    );

    // A splat can't be used to send somebody to another host.
    assert_eq!(
        location("/go//evil.example.com/").await,
        to(StatusCode::FOUND, "/moved.example.com/evil.example.com")
    );
}

#[tokio::test]
async fn query_tags_along_unless_the_destination_has_one() {
    let server = server_with_redirects().await;
    let location = async |path: &str| server.location(&format!("/{HOST}{path}")).await;

    assert_eq!(
        location("/old.html?ref=mail").await,
        to(
            StatusCode::MOVED_PERMANENTLY,
            "/moved.example.com/new.html?ref=mail"
        )
    );
    assert_eq!(
        location("/search?q=mice").await,
        to(StatusCode::FOUND, "/moved.example.com/find?engine=cat")
    );
}

#[tokio::test]
async fn existing_files_win_over_redirects() {
    let server = server_with_redirects().await;

    let (status, location) = server.location(&format!("/{HOST}/index.html")).await;
    assert_eq!((status, location), (StatusCode::OK, None));

    // And what matches no rule is still not found, with the site's page.
    let resp = server.get(&format!("/{HOST}/nothing-here")).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(resp.text().await.unwrap(), "site: nope");
}

#[tokio::test]
async fn redirect_files_are_not_content() {
    let server = server_with_redirects().await;

    let resp = server
        .get(&format!("/{HOST}/purrblish.redirects.json"))
        .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let state = server.state(HOST).await;
    assert!(state["files"].get("purrblish.redirects.json").is_none());
    assert_eq!(state["redirects"][0]["source"], "/old.html");
    assert_eq!(state["redirects"][1]["code"], 302);
}

#[tokio::test]
async fn redirects_stay_until_they_are_replaced() {
    let server = server_with_redirects().await;
    let old = async || server.location(&format!("/{HOST}/old.html")).await.0;

    // A partial deploy without the file leaves them alone.
    server.put(&format!("/{HOST}/other.html"), "other").await;
    assert_eq!(old().await, StatusCode::MOVED_PERMANENTLY);

    // An empty list removes them.
    let resp = server
        .patch_tar(&format!("/{HOST}/"), &[("purrblish.redirects.json", b"[]")])
        .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert_eq!(old().await, StatusCode::NOT_FOUND);
    assert!(
        !server
            .root()
            .join(HOST)
            .join("live/purrblish.redirects.json")
            .exists()
    );

    // A full deploy starts over, so without the file there are none.
    server
        .patch_tar(
            &format!("/{HOST}/"),
            &[("purrblish.redirects.json", REDIRECTS)],
        )
        .await;
    assert_eq!(old().await, StatusCode::MOVED_PERMANENTLY);
    server
        .put_tar(&format!("/{HOST}/"), &[("index.html", b"home")])
        .await;
    assert_eq!(old().await, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn broken_redirects_are_rejected() {
    let server = server_with_redirects().await;

    for (broken, complaint) in [
        (&b"not json"[..], "invalid purrblish.redirects.json"),
        (br#"[{ "source": "/a" }]"#, "missing field"),
        (
            br#"[{ "source": "/a", "destination": "javascript:alert(1)" }]"#,
            "has to be a path",
        ),
    ] {
        let resp = server
            .patch_tar(
                &format!("/{HOST}/"),
                &[("purrblish.redirects.json", broken)],
            )
            .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let message = resp.text().await.unwrap();
        assert!(message.contains(complaint), "{message}");
    }

    // The redirects from before are still in place.
    let (status, _) = server.location(&format!("/{HOST}/old.html")).await;
    assert_eq!(status, StatusCode::MOVED_PERMANENTLY);
}
