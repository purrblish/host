use base64::{Engine, prelude::BASE64_STANDARD};
use hyper::{HeaderMap, header};

use crate::error::RequestError;

pub(super) async fn authorize(
    headers: &HeaderMap,
    hashes: Vec<String>,
) -> Result<(), RequestError> {
    let password = basic_auth_password(headers).ok_or(RequestError::Unauthorized)?;
    let matches = tokio::task::spawn_blocking(move || {
        hashes
            .iter()
            .any(|hash| pwhash::unix::verify(&password, hash))
    })
    .await
    .map_err(|err| RequestError::Internal(format!("password check failed: {err}")))?;

    if matches {
        Ok(())
    } else {
        Err(RequestError::Unauthorized)
    }
}

fn basic_auth_password(headers: &HeaderMap) -> Option<Vec<u8>> {
    let credentials = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, encoded) = credentials.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }

    let mut decoded = BASE64_STANDARD.decode(encoded.trim()).ok()?;
    let colon = decoded.iter().position(|&b| b == b':')?;
    Some(decoded.split_off(colon + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    // `openssl passwd <mode> -salt saltsalt hunter2`
    const HASHES: [&str; 3] = [
        "$1$saltsalt$ZliGyAN3DciDHEkDboonh/",
        "$5$saltsalt$OIdfjX.u4Y3SJ4I2bX8w5BMf1VAUhHABNUirScDzZi3",
        "$6$saltsalt$8iYtNHxjWRl.NF6oNZ5tF.iKFlQREaXBLlSmZKP6dy9l5z3vsooWNW0/GZ6Nej73/TFug6pIPSqbJoCT6dfnj.",
    ];

    fn basic(user: &str, password: &str) -> HeaderMap {
        let encoded = BASE64_STANDARD.encode(format!("{user}:{password}"));
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            format!("Basic {encoded}").parse().unwrap(),
        );
        headers
    }

    #[tokio::test]
    async fn accepts_every_supported_openssl_scheme() {
        for hash in HASHES {
            let hashes = vec![hash.to_owned()];
            assert!(
                authorize(&basic("meow", "hunter2"), hashes.clone())
                    .await
                    .is_ok(),
                "{hash}"
            );
            assert!(
                authorize(&basic("meow", "hunter3"), hashes).await.is_err(),
                "{hash}"
            );
        }
    }

    #[test]
    fn password_may_contain_colons() {
        assert_eq!(
            basic_auth_password(&basic("user", "a:b:c")).unwrap(),
            b"a:b:c"
        );
    }
}
