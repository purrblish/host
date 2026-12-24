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

#[tokio::test]
async fn every_variant_has_an_etag_of_its_own() {
    let server = TestServer::start().await;
    let files: [(&str, &[u8]); 3] = [
        ("index.html", b"plain"),
        ("index.html.br", b"brotli-bytes"),
        ("index.html.gz", b"gzip-bytes"),
    ];
    server.put_tar("/variants.example.com/", &files).await;
    let get = async |accept_encoding: &str, if_none_match: Option<&str>| {
        let mut request = server
            .get_builder("/variants.example.com/")
            .header("accept-encoding", accept_encoding);
        if let Some(if_none_match) = if_none_match {
            request = request.header("if-none-match", if_none_match);
        }
        request.send().await.unwrap()
    };
    let hash_of = |contents: &[u8]| format!("\"{}\"", blake3::hash(contents).to_hex());

    let mut etags = Vec::new();
    for (accept_encoding, (_, contents)) in ["identity", "br", "gzip"].into_iter().zip(files) {
        let resp = get(accept_encoding, None).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(etag(&resp), hash_of(contents), "{accept_encoding}");
        assert_eq!(resp.bytes().await.unwrap().as_ref(), contents);
        etags.push(hash_of(contents));
    }
    let [plain, br, gzip] = etags.try_into().unwrap();

    let resp = get("br", Some(&br)).await;
    assert_eq!(resp.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(etag(&resp), br);
    assert_eq!(resp.headers()["vary"], "Accept-Encoding");

    // what a client has cached of another variant is of no use.
    for stale in [&plain, &gzip] {
        let resp = get("br", Some(stale)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(etag(&resp), br);
        assert_eq!(resp.headers()["content-encoding"], "br");
    }
    let resp = get("identity", Some(&br)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(etag(&resp), plain);
}
