use std::error::Error;
use std::fmt;

const LOCAL_HOSTS: &[&str] = &["127.0.0.1", "localhost"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalFeedError;

impl fmt::Display for LocalFeedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("refusing non-local mirror feed host")
    }
}

impl Error for LocalFeedError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirectTokenError;

impl fmt::Display for DirectTokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid direct feed token")
    }
}

impl Error for DirectTokenError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeedTierError;

impl fmt::Display for FeedTierError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid MIRROR_FEED_TIER")
    }
}

impl Error for FeedTierError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedTier {
    Direct,
    Ultra,
}

impl FeedTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Ultra => "ultra",
        }
    }
}

pub const DIRECT_FEED_HOST: &str = "us.robinhood-feeder.blockrazor.io";

/// `MIRROR_FEED_TIER`: empty/`direct` = standard Direct, `ultra` = `/ws/direct/ultra/`.
pub fn parse_feed_tier(raw: &str) -> Result<FeedTier, FeedTierError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "direct" => Ok(FeedTier::Direct),
        "ultra" => Ok(FeedTier::Ultra),
        _ => Err(FeedTierError),
    }
}

pub fn feed_tier_from_env() -> Result<FeedTier, FeedTierError> {
    parse_feed_tier(&std::env::var("MIRROR_FEED_TIER").unwrap_or_default())
}

/// Same auth token for Direct and Ultra (`MIRROR_DIRECT_TOKEN`). Tier only changes the path.
pub fn feed_token(token: Option<&str>) -> Option<String> {
    let t = token?.trim();
    if t.is_empty() {
        return None;
    }
    Some(t.to_string())
}

pub fn feed_token_from_env() -> Option<String> {
    feed_token(std::env::var("MIRROR_DIRECT_TOKEN").ok().as_deref())
}

/// Build the Ohio sequencer-feed URL for `tier`. Never include the token in errors.
pub fn feed_url(token: &str, tier: FeedTier) -> Result<String, DirectTokenError> {
    let t = token.trim();
    if t.len() < 16 || t.len() > 256 {
        return Err(DirectTokenError);
    }
    if !t.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(DirectTokenError);
    }
    let path = match tier {
        FeedTier::Direct => "/ws/direct/",
        FeedTier::Ultra => "/ws/direct/ultra/",
    };
    Ok(format!("wss://{DIRECT_FEED_HOST}{path}{t}"))
}

pub fn direct_feed_url(token: &str) -> Result<String, DirectTokenError> {
    feed_url(token, FeedTier::Direct)
}

pub fn require_local_feed_url(url: &str) -> Result<(), LocalFeedError> {
    let parsed = ::url::Url::parse(url).map_err(|_| LocalFeedError)?;
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if LOCAL_HOSTS.iter().any(|h| *h == host) {
        Ok(())
    } else {
        Err(LocalFeedError)
    }
}

#[cfg(test)]
mod tests {
    use super::require_local_feed_url;

    #[test]
    fn allows_loopback() {
        require_local_feed_url("ws://127.0.0.1:9642/feed").unwrap();
        require_local_feed_url("ws://localhost:9642/feed").unwrap();
    }

    #[test]
    fn rejects_remote_and_does_not_echo_the_url() {
        let err = require_local_feed_url("wss://feed.mainnet.chain.robinhood.com").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("non-local"));
        assert!(!msg.contains("robinhood"));
        assert!(!msg.contains("wss://"));
        let err = require_local_feed_url("ws://example.com/feed").unwrap_err();
        assert!(!err.to_string().contains("example.com"));
    }

    #[test]
    fn direct_feed_url_accepts_alphanumeric_token() {
        let tok = "A".repeat(96);
        let url = super::direct_feed_url(&tok).unwrap();
        assert!(url.starts_with("wss://us.robinhood-feeder.blockrazor.io/ws/direct/"));
        assert!(!url.contains("/ultra/"));
        assert!(url.ends_with(&tok));
    }

    #[test]
    fn feed_url_ultra_inserts_the_ultra_path_segment() {
        let tok = "B".repeat(96);
        let url = super::feed_url(&tok, super::FeedTier::Ultra).unwrap();
        assert_eq!(
            url,
            format!("wss://us.robinhood-feeder.blockrazor.io/ws/direct/ultra/{tok}")
        );
        let direct = super::feed_url(&tok, super::FeedTier::Direct).unwrap();
        assert_eq!(direct, super::direct_feed_url(&tok).unwrap());
        assert!(!direct.contains("/ultra/"));
    }

    #[test]
    fn parse_feed_tier_defaults_direct_and_rejects_unknown() {
        assert_eq!(super::parse_feed_tier(""), Ok(super::FeedTier::Direct));
        assert_eq!(
            super::parse_feed_tier("direct"),
            Ok(super::FeedTier::Direct)
        );
        assert_eq!(
            super::parse_feed_tier("DIRECT"),
            Ok(super::FeedTier::Direct)
        );
        assert_eq!(
            super::parse_feed_tier(" ultra "),
            Ok(super::FeedTier::Ultra)
        );
        let err = super::parse_feed_tier("node").unwrap_err();
        assert_eq!(err.to_string(), "invalid MIRROR_FEED_TIER");
        assert!(!err.to_string().contains("node"));
    }

    #[test]
    fn feed_token_is_the_same_auth_for_both_tiers() {
        let tok = "D".repeat(96);
        assert_eq!(super::feed_token(Some(&tok)).as_deref(), Some(tok.as_str()));
        let ultra = super::feed_url(&tok, super::FeedTier::Ultra).unwrap();
        let direct = super::feed_url(&tok, super::FeedTier::Direct).unwrap();
        assert!(ultra.ends_with(&tok) && direct.ends_with(&tok));
        assert!(ultra.contains("/ultra/"));
        assert!(!direct.contains("/ultra/"));
        assert!(super::feed_token(None).is_none());
        assert!(super::feed_token(Some("  ")).is_none());
    }

    #[test]
    fn feed_url_errors_never_echo_the_token() {
        let err = super::feed_url("wss://evil.example/ws/direct/abcd", super::FeedTier::Ultra)
            .unwrap_err();
        let msg = err.to_string();
        assert_eq!(msg, "invalid direct feed token");
        assert!(!msg.contains("wss://"));
        assert!(!msg.contains("evil"));
        assert!(super::feed_url("short", super::FeedTier::Ultra).is_err());
    }

    #[test]
    fn detect_resolves_tier_then_token_then_url() {
        let detect = include_str!("bin/mirror-detect.rs");
        assert!(
            detect.contains("MIRROR_FEED_TIER") && detect.contains("feed_token_from_env"),
            "live detect must pick the SKU from env, not a hardcoded path"
        );
        assert!(
            detect.contains("feed_url") && detect.contains("feed_tier_from_env"),
            "live detect must build the URL for that SKU"
        );
        assert!(
            !detect.contains("MIRROR_ULTRA_TOKEN") && !detect.contains("/ws/direct/ultra/"),
            "same MIRROR_DIRECT_TOKEN; path switch lives in url.rs"
        );
    }

    #[test]
    fn direct_feed_url_rejects_url_shaped_and_does_not_echo() {
        let err = super::direct_feed_url("wss://evil.example/ws/direct/abcd").unwrap_err();
        let msg = err.to_string();
        assert_eq!(msg, "invalid direct feed token");
        assert!(!msg.contains("wss://"));
        assert!(!msg.contains("evil"));
        assert!(super::direct_feed_url("").is_err());
        assert!(super::direct_feed_url("short").is_err());
    }
}
