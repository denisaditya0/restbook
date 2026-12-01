//! Moving a URL's query string into the Params table.
//!
//! `prepare()` treats a param as *text* and percent-encodes it on the way out,
//! so a query lifted off the URL has to be decoded on the way in. This module is
//! the one place that conversion happens, and it refuses the cases that would
//! not survive the round trip: a rewritten URL is worse than one left as typed.

use url::form_urlencoded;

/// The URL without its query, and the query's decoded pairs.
///
/// `None` when there is no query, when it is empty, or when moving it would
/// change what is sent — a segment without `=`, a `+` (which decodes to a space
/// and re-encodes as `%20`), or an escape that is not `%XX`. The fragment stays
/// on the URL, because `prepare()` never touches it.
pub fn split(url: &str) -> Option<(String, Vec<(String, String)>)> {
    let (before_fragment, fragment) = match url.split_once('#') {
        Some((head, tail)) => (head, Some(tail)),
        None => (url, None),
    };
    let (base, query) = before_fragment.split_once('?')?;
    if query.is_empty() || !round_trips(query) {
        return None;
    }

    let pairs = form_urlencoded::parse(query.as_bytes())
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    let stripped = match fragment {
        Some(fragment) => format!("{base}#{fragment}"),
        None => base.to_owned(),
    };

    Some((stripped, pairs))
}

/// Whether every segment would come back out of `append_pair` unchanged.
fn round_trips(query: &str) -> bool {
    // `+` decodes to a space and re-encodes as `%20`, so the bytes would change
    // even though the meaning would not.
    !query.contains('+')
        && query
            .split('&')
            .all(|segment| segment.contains('=') && complete_escapes(segment))
}

/// Every `%` begins a two-digit hex escape. `form_urlencoded` replaces a
/// malformed escape with U+FFFD instead of failing, so this is checked first.
fn complete_escapes(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    let mut index = 0;

    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len()
                || !bytes[index + 1].is_ascii_hexdigit()
                || !bytes[index + 2].is_ascii_hexdigit()
            {
                return false;
            }
            index += 3;
        } else {
            index += 1;
        }
    }

    true
}

#[cfg(test)]
mod tests {
    use super::split;

    fn pairs(url: &str) -> Option<(String, Vec<(String, String)>)> {
        split(url)
    }

    fn pair(key: &str, value: &str) -> (String, String) {
        (key.to_owned(), value.to_owned())
    }

    #[test]
    fn a_query_moves_off_the_url_and_keeps_its_order() {
        let (base, pairs) =
            pairs("https://api.test/v2/things?mpeNumber=MPEAXR26359-1&page=2").unwrap();

        assert_eq!(base, "https://api.test/v2/things");
        assert_eq!(
            pairs,
            vec![pair("mpeNumber", "MPEAXR26359-1"), pair("page", "2")]
        );
    }

    #[test]
    fn escapes_are_decoded_so_append_pair_can_re_encode_them() {
        let (_, pairs) = pairs("https://api.test/x?a=b%20c&d=%2B&e=%26").unwrap();

        // A space, a literal `+`, and a literal `&`: each comes back through
        // `append_pair` as the escape it started as.
        assert_eq!(
            pairs,
            vec![pair("a", "b c"), pair("d", "+"), pair("e", "&")]
        );
    }

    #[test]
    fn the_fragment_stays_on_the_url() {
        let (base, _) = pairs("https://api.test/x?a=1#section").unwrap();
        assert_eq!(base, "https://api.test/x#section");
    }

    #[test]
    fn a_url_without_a_query_is_left_alone() {
        assert!(split("https://api.test/x").is_none());
        assert!(split("https://api.test/x#frag").is_none());
    }

    #[test]
    fn an_empty_query_is_left_alone() {
        assert!(split("https://api.test/x?").is_none());
    }

    #[test]
    fn a_segment_without_an_equals_sign_is_left_alone() {
        // `?flag` sends as `?flag`, but a param row would send `?flag=`.
        assert!(split("https://api.test/x?flag").is_none());
        assert!(split("https://api.test/x?a=1&flag").is_none());
    }

    #[test]
    fn a_plus_is_left_alone_because_it_would_come_back_as_percent_20() {
        assert!(split("https://api.test/x?a=b+c").is_none());
    }

    #[test]
    fn a_malformed_escape_is_left_alone() {
        assert!(split("https://api.test/x?a=%zz").is_none());
        assert!(split("https://api.test/x?a=%2").is_none());
    }

    #[test]
    fn an_empty_value_is_a_pair_not_a_flag() {
        let (_, pairs) = pairs("https://api.test/x?a=").unwrap();
        assert_eq!(pairs, vec![pair("a", "")]);
    }

    #[test]
    fn a_repeated_key_keeps_both_rows() {
        let (_, pairs) = pairs("https://api.test/x?a=1&a=2").unwrap();
        assert_eq!(pairs, vec![pair("a", "1"), pair("a", "2")]);
    }

    #[test]
    fn an_encoded_question_mark_is_not_the_query() {
        let (base, pairs) = pairs("https://api.test/x%3Fy?z=1").unwrap();
        assert_eq!(base, "https://api.test/x%3Fy");
        assert_eq!(pairs, vec![pair("z", "1")]);
    }
}
