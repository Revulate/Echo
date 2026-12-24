//! Web search for selected chat text, with the address the user set.

/// Search addresses offered by name. The text is added at the end.
pub const SEARCH_ENGINES: [(&str, &str); 3] = [
    ("DuckDuckGo", "https://duckduckgo.com/?q="),
    ("Google", "https://www.google.com/search?q="),
    ("Bing", "https://www.bing.com/search?q="),
];

const MAX_QUERY_CHARS: usize = 200;

/// Check an address that search text is added to. The text has to land in the
/// query: elsewhere it could change the site, and only the query is kept out
/// of logs.
pub fn parse_search_address(address: &str) -> Result<url::Url, &'static str> {
    let parsed =
        url::Url::parse(address.trim()).map_err(|_| "Enter a full address, such as https://…")?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("Only http and https addresses work");
    }
    if parsed.query().is_none() || parsed.fragment().is_some() {
        return Err("End the address with the search parameter, such as ?q=");
    }
    Ok(parsed)
}

/// The name shown for a search address: the engine's, or the site's.
pub fn search_name(address: &str) -> Option<String> {
    let parsed = parse_search_address(address).ok()?;
    if let Some((name, _)) = SEARCH_ENGINES
        .iter()
        .find(|(_, url)| *url == address.trim())
    {
        return Some((*name).to_string());
    }
    let host = parsed.host_str()?;
    Some(host.strip_prefix("www.").unwrap_or(host).to_string())
}

/// The page that searches for `text`, or `None` when the address is unusable
/// or the text is blank.
pub fn search_url(address: &str, text: &str) -> Option<String> {
    parse_search_address(address).ok()?;
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let query: String = words.chars().take(MAX_QUERY_CHARS).collect();
    let query = query.trim_end();
    (!query.is_empty()).then(|| format!("{}{}", address.trim(), urlencoding::encode(query)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn selected_text_becomes_one_encoded_query() {
        let duck = SEARCH_ENGINES[0].1;
        for (text, query) in [
            ("song name", Some("song%20name")),
            ("  a&b=c#d?e  ", Some("a%26b%3Dc%23d%3Fe")),
            ("two\r\nlines\there", Some("two%20lines%20here")),
            ("é😀", Some("%C3%A9%F0%9F%98%80")),
            (" \n ", None),
        ] {
            assert_eq!(
                search_url(duck, text),
                query.map(|query| format!("{duck}{query}")),
                "{text:?}"
            );
        }

        let long = search_url(duck, &"é".repeat(MAX_QUERY_CHARS + 50)).unwrap();
        assert_eq!(long.matches("%C3%A9").count(), MAX_QUERY_CHARS);
    }

    #[test]
    fn search_addresses_must_take_the_text_as_a_query() {
        for (_, address) in SEARCH_ENGINES {
            assert!(parse_search_address(address).is_ok(), "{address}");
        }
        assert!(parse_search_address(" http://localhost:8080/search?q= ").is_ok());
        for address in [
            "",
            "duckduckgo.com/?q=",
            "https://duckduckgo.com",
            "https://example.com/search/",
            "https://example.com/?q=#",
            "file:///C:/search?q=",
            "javascript:alert(1)?q=",
        ] {
            assert!(parse_search_address(address).is_err(), "{address}");
            assert_eq!(search_url(address, "text"), None, "{address}");
            assert_eq!(search_name(address), None, "{address}");
        }
    }

    #[test]
    fn search_is_named_after_the_engine_or_the_site() {
        assert_eq!(search_name(SEARCH_ENGINES[1].1).as_deref(), Some("Google"));
        assert_eq!(
            search_name("https://www.example.com/find?text=").as_deref(),
            Some("example.com")
        );
    }
}
