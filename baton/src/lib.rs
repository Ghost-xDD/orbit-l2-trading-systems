pub mod api;
pub mod config;
pub mod constants;
pub mod detect;
pub mod entry;
pub mod exec;
pub mod feed;
pub mod follow;
pub mod position;
pub mod runtime;
pub mod store;
pub mod types;

/// Strip http(s) URLs from an error Display so logs never leak RPC / Yellowstone endpoints.
pub fn redact_error_urls(displayed: &str) -> String {
    let mut out = String::with_capacity(displayed.len());
    let mut rest = displayed;
    while !rest.is_empty() {
        match find_url_scheme(rest) {
            Some((at, scheme_len)) => {
                out.push_str(&rest[..at]);
                out.push_str("[redacted]");
                let after_scheme = &rest[at + scheme_len..];
                let end = after_scheme
                    .find(|c: char| {
                        c.is_whitespace() || matches!(c, ')' | '\'' | '"' | ']' | '<' | '>')
                    })
                    .unwrap_or(after_scheme.len());
                rest = &after_scheme[end..];
            }
            None => {
                out.push_str(rest);
                break;
            }
        }
    }
    out
}

/// Map a Displayed error to an anyhow value whose Display contains no URLs.
pub fn url_free_error(err: impl std::fmt::Display) -> anyhow::Error {
    anyhow::anyhow!("{}", redact_error_urls(&err.to_string()))
}

fn find_url_scheme(s: &str) -> Option<(usize, usize)> {
    const SCHEMES: &[&str] = &["https://", "http://", "wss://", "ws://"];
    let mut best: Option<(usize, usize)> = None;
    for scheme in SCHEMES {
        if let Some(i) = s.find(scheme) {
            if best.map(|(b, _)| i < b).unwrap_or(true) {
                best = Some((i, scheme.len()));
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_urls_from_reqwest_display() {
        let raw = "error sending request for url (https://example.invalid/secret)";
        let redacted = redact_error_urls(raw);
        assert!(!redacted.contains("https://"), "{redacted}");
        assert!(!redacted.contains("example.invalid"), "{redacted}");
        assert!(!redacted.contains("/secret"), "{redacted}");
        assert!(redacted.contains("[redacted]"), "{redacted}");
        assert!(
            redacted.contains("error sending request for url"),
            "{redacted}"
        );
    }

    #[test]
    fn url_free_error_strips_reqwest_url() {
        let err = url_free_error("error sending request for url (https://example.invalid/secret)");
        let s = format!("{err}");
        assert!(!s.contains("https://"), "{s}");
        assert!(!s.contains("example.invalid"), "{s}");
        assert!(!s.contains("/secret"), "{s}");
    }
}
