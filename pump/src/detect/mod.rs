mod callback;
mod dedup;
mod desk;
mod drip;
mod v3;

pub use callback::{
    callback_arm_candidate, callback_resolve_sleep, callback_trace_should_retry, classify_callback,
    classify_callback_drain, decode_leftover_batch, discovered_callback_sink, fail_open_is_contract,
    fail_open_is_fresh, is_rpc_capacity_error, looks_like_leftover_code, parse_call_tracer,
    rpc_fallback_resume_cursor, rpc_fallback_should_crawl, should_fetch_callback_internals,
    should_keep_callback_tx, should_notice_callback_sink, should_upsert_discovered_sink,
    sink_323ebaf1, CallbackDecision, CallbackHop, CALLBACK_BUY_WETH, CALLBACK_DRAIN_WEI,
    CALLBACK_FETCH_WEI, CALLBACK_MIN_WEI, CALLBACK_NOTICE_WEI, CALLBACK_TRACE_ATTEMPTS,
    CALLBACK_TRACE_BUDGET, LEFTOVER_BATCH_SELECTORS,
};
pub use dedup::{AttemptDedup, TraceDedup};
pub use desk::{
    ad398_desk, c0e40_desk, callback_desk_banks, callback_sinks, canonical_hubs, ecb429,
    is_spray_hub, never_arm, spinner, spray_hubs, treasury_7e35, working_cap,
};
pub use drip::{
    classify_drip, classify_hopper_out, classify_leader_out, wei_to_eth, DestStatus, DripDecision,
    HopperOut, LeaderOut,
};
pub use v3::{
    decode_exact_input_single, looks_like_copy, looks_like_fat_copy, router, weth, CopySignal,
    ExactInputSingle, CALLBACK_COPY_MIN_WEI, FAT_COPY_WEI, ROUTER,
};

use alloy::primitives::Address;

pub fn addr(s: &str) -> Address {
    s.parse().expect("static address")
}
