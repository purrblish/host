use crate::meta::ENCODINGS;

/// Picks the precompressed variant to serve for an `Accept-Encoding` header
/// value, out of the content-codings in `available`. Returns its
/// `(content-coding, file extension)`. The client's highest q-value wins;
/// ties go to the server's preference order.
pub fn choose_encoding(
    accept_encoding: &str,
    available: &[String],
) -> Option<(&'static str, &'static str)> {
    if available.is_empty() {
        return None;
    }

    let mut explicit = [None::<f32>; ENCODINGS.len()];
    let mut wildcard = None::<f32>;
    for (name, q) in accept_encoding.split(',').map(parse_item) {
        let known = ENCODINGS
            .iter()
            .position(|encoding| name.eq_ignore_ascii_case(encoding.0));
        match known {
            Some(index) => explicit[index] = Some(explicit[index].unwrap_or(0.0).max(q)),
            None if name == "*" => wildcard = Some(wildcard.unwrap_or(0.0).max(q)),
            None => {}
        }
    }

    let mut best = None;
    let mut best_q = 0.0;
    for (encoding, explicit) in ENCODINGS.into_iter().zip(explicit) {
        let q = explicit.or(wildcard).unwrap_or(0.0);
        if q > best_q && available.iter().any(|a| a == encoding.0) {
            (best, best_q) = (Some(encoding), q);
        }
    }
    best
}

/// Splits one header item, such as `gzip;q=0.8`, into its coding and
/// q-value, which is 1 when the item gives none.
fn parse_item(item: &str) -> (&str, f32) {
    let mut params = item.split(';').map(str::trim);
    let name = params.next().unwrap_or_default();
    let q = params
        .filter_map(|p| p.strip_prefix("q=")?.trim().parse::<f32>().ok())
        .next_back()
        .map_or(1.0, |q| q.clamp(0.0, 1.0));
    (name, q)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choose(accept_encoding: &str, available: &[&str]) -> Option<&'static str> {
        let available: Vec<_> = available.iter().map(|a| a.to_string()).collect();
        choose_encoding(accept_encoding, &available).map(|(coding, _)| coding)
    }

    #[test]
    fn chooses_best_quality_supported_encoding() {
        assert_eq!(choose("gzip;q=0.5, br;q=1", &["gzip", "br"]), Some("br"));
        assert_eq!(choose("gzip, br;q=0.5", &["gzip", "br"]), Some("gzip"));
    }

    #[test]
    fn ties_go_to_server_preference() {
        assert_eq!(choose("gzip, zstd, br", &["gzip", "zstd"]), Some("zstd"));
    }

    #[test]
    fn wildcard_is_used_for_supported_encoding() {
        assert_eq!(choose("*;q=0.7", &["gzip"]), Some("gzip"));
        assert_eq!(choose("*, gzip;q=0", &["gzip"]), None);
    }

    #[test]
    fn unavailable_or_zero_quality_returns_none() {
        assert_eq!(choose("br;q=0, gzip;q=0", &["br", "gzip"]), None);
        assert_eq!(choose("br", &["gzip"]), None);
        assert_eq!(choose("", &["gzip"]), None);
    }
}
