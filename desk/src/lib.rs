pub mod analytics;
pub mod api;
pub mod backfill;
pub mod config;
pub mod detect;
pub mod entry;
pub mod exec;
pub mod feed;
pub mod gas;
pub mod nonce;
pub mod position;
pub mod runtime;
pub mod store;
pub mod types;
pub mod wallet;
pub mod watcher;

#[cfg(test)]
mod source_tests {
    #[test]
    fn rpc_fallback_uses_crawl_predicate_and_cheap_http() {
        let src = include_str!("main.rs");
        assert!(src.contains("rpc_fallback_should_crawl"));
        assert!(src.contains("cheap_http"));
        assert!(src.contains("cheap_rpc_url"));
        assert!(!src.contains("fn wallet_rpc_url"));
    }

    #[test]
    fn desk_sources_have_no_call_tracer() {
        let wallet = include_str!("wallet.rs");
        let main = include_str!("main.rs");
        assert!(!wallet.contains("callTracer"));
        assert!(!wallet.contains("debug_traceTransaction"));
        assert!(!main.contains("callTracer"));
        assert!(!main.contains("debug_traceTransaction"));
    }

    #[test]
    fn buy_and_sell_use_exec_provider() {
        let src = include_str!("exec/v4.rs");
        assert!(src.contains("exec_provider"));
        assert!(src.contains("cheap_http") || src.contains("cheap_rpc_url"));
    }
}
