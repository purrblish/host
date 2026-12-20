mod support;

use reqwest::StatusCode;

use support::{TestServer, etag};

#[tokio::test]
async fn conditional_get_with_if_none_match_returns_304() {
    let server = TestServer::start().await;

    server
        .put_tar("/etag.example.com/", &[("index.html", b"<h1>etag</h1>")])
        .await;

    let first = server.get("/etag.example.com/").await;
    assert_eq!(first.status(), StatusCode::OK);
    let etag = etag(&first);

    // A proxy that compresses on the fly makes the ETag a weak one.
    for if_none_match in [etag.clone(), format!("W/{etag}")] {
        let second = server
            .get_builder("/etag.example.com/")
            .header("if-none-match", if_none_match)
            .send()
            .await
            .unwrap();
        assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
        assert!(second.bytes().await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn precompressed_variants_go_to_clients_that_accept_them() {
    let server = TestServer::start().await;
    server
        .put_tar(
            "/enc.example.com/",
            &[
                ("index.html", b"plain"),
                ("index.html.br", b"brotli-bytes"),
                ("index.html.gz", b"gzip-bytes"),
            ],
        )
        .await;
    let get = async |accept_encoding: &str| {
        server
            .get_builder("/enc.example.com/")
            .header("accept-encoding", accept_encoding)
            .send()
            .await
            .unwrap()
    };

    let resp = get("br, gzip;q=0.8").await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["content-encoding"], "br");
    assert_eq!(resp.headers()["vary"], "Accept-Encoding");
    assert_eq!(resp.bytes().await.unwrap().as_ref(), b"brotli-bytes");

    let resp = get("zstd").await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp.headers().get("content-encoding").is_none());
    // Caches still have to know that other clients get something else.
    assert_eq!(resp.headers()["vary"], "Accept-Encoding");
    assert_eq!(resp.bytes().await.unwrap().as_ref(), b"plain");
}
