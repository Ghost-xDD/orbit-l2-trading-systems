use crate::roster::Decision;
use crate::types::{
    phase2_execute, FeedTx, LeaderTrade, MinOutBasis, Route, UnadaptedReason, VenueId,
};
use alloy::primitives::{Address, B256, U256};

#[derive(Debug, Clone)]
pub struct TapeRow {
    pub tx_hash: B256,
    pub leader: Address,
    pub venue: Option<VenueId>,
    pub token: Option<Address>,
    pub command_types: Vec<u8>,
    pub phase2_ok: bool,
    pub tier: &'static str,
    pub decision: String,
    pub min_out_basis: MinOutBasis,
    pub to: Option<Address>,
    pub selector: Option<[u8; 4]>,
    pub signed: Option<Vec<u8>>,
    pub signed_sell: Option<Vec<u8>>,
    pub sell_hash: Option<B256>,
    pub exit: Option<String>,
    pub claim_index: Option<usize>,
    pub our_hash: Option<B256>,
    pub entry_delta: Option<i64>,
    pub queue_ns: Option<u64>,
    pub detect_ns: Option<u64>,
    pub recv_after: Option<&'static str>,
    pub send_wait_ns: Option<u64>,
    pub warm_elapsed_ns: Option<u64>,
    pub t_post_start_ns: Option<u64>,
    pub t_seq_write_ns: Option<u64>,
    pub t_seq_done_ns: Option<u64>,
    pub t_exec_write_ns: Option<u64>,
    pub t_exec_done_ns: Option<u64>,
    pub exec_ok: Option<bool>,
    pub sequencer_ok: Option<bool>,
    pub exec_err: Option<String>,
    pub sequencer_err: Option<String>,
    pub leader_seq: Option<u64>,
    pub chain_head: Option<u64>,
    pub exec_head: Option<u64>,
    pub feed_lag: Option<i64>,
    /// `now − frame.timestamp` (s) when the row was decided. The relay clock.
    pub wall_lag_secs: Option<i64>,
    /// `chain_head − newest frame we hold` when the row was decided. Blocks we
    /// could not inspect for contest. Negative = feed ahead of the head poller.
    pub unseen_blocks: Option<i64>,
    /// The token had a venue trade in a later frame of the same drained batch.
    /// Measurement only; never a gate.
    pub contested: bool,
    /// Which block source delivered the frame this row was decided from:
    /// `"feed"` (relay) or `"rpc"` (exec block race). How often the race wins.
    pub source: Option<&'static str>,
    /// Exit rows: the `Implied` floor we would have demanded (leader `min/in` × our
    /// slice × (1 − slippage)). The sell itself goes at `pos.exit_min_out`; this is
    /// what being second on the pool costs, as a number.
    pub min_out_implied: Option<U256>,
    /// Implied band actually used on this row (curve vs V3/V4), in bps.
    pub min_out_bps: Option<u32>,
    /// Any V4 hop on the route has a non-zero `hooks` address.
    pub hooked: bool,
    /// Position of this trade inside its tx when the venue emitted several.
    pub trade_index: Option<u8>,
    /// UR unknown commands in this tx. Set on the first UR row only; 0 otherwise.
    pub unknown_cmd: u32,
    /// Set when `decision == Skip(KnownUnadapted)` came from `Venue::unadapted`.
    pub unadapted_reason: Option<UnadaptedReason>,
    /// Why PatchedCopy did not stamp WouldFire on a rostered `Decoded::None` row
    /// (`patched::PatchedSkip::label`). `None` when Patched fired, the venue
    /// decoded, or the leader is not rostered.
    pub patched_skip: Option<&'static str>,
    /// Unix ns the feed frame arrived at this process. WouldFire only.
    pub arrival_unix_ns: Option<u64>,
    /// Sequencer NLB peer IP from DualPath. Never a URL.
    pub seq_peer: Option<String>,
    /// Second NLB node that got the same raw tx (hedged send). Never a URL.
    pub seq_hedge_peer: Option<String>,
    /// Hedge reply: accepted / rejected (same nonce, expected) / not seen.
    pub seq_hedge_ok: Option<bool>,
    pub t_first_byte_ns: Option<u64>,
    pub t_frame_done_ns: Option<u64>,
    pub t_item_ready_ns: Option<u64>,
    pub early_fire: bool,
    pub early_override_reason: Option<&'static str>,
    pub reader: Option<&'static str>,
    pub socket_id: Option<u8>,
    /// `dual` / `br` / `both`. DualPath rows only.
    pub send_via: Option<&'static str>,
    pub br_ok: Option<bool>,
    pub br_err: Option<String>,
    pub t_br_write_ns: Option<u64>,
    pub t_br_done_ns: Option<u64>,
}

impl TapeRow {
    pub fn from_trade(trade: &LeaderTrade, tier: &'static str, decision: &Decision) -> Self {
        let (command_types, phase2_ok) = route_tags(&trade.route);
        Self {
            tx_hash: trade.tx_hash,
            leader: trade.leader,
            venue: Some(trade.venue),
            token: Some(trade.token),
            command_types,
            phase2_ok,
            tier,
            decision: decision.to_string(),
            min_out_basis: trade.min_out_basis,
            to: None,
            selector: None,
            signed: None,
            signed_sell: None,
            sell_hash: None,
            exit: None,
            claim_index: None,
            our_hash: None,
            entry_delta: None,
            queue_ns: None,
            detect_ns: None,
            recv_after: None,
            send_wait_ns: None,
            warm_elapsed_ns: None,
            t_post_start_ns: None,
            t_seq_write_ns: None,
            t_seq_done_ns: None,
            t_exec_write_ns: None,
            t_exec_done_ns: None,
            exec_ok: None,
            sequencer_ok: None,
            exec_err: None,
            sequencer_err: None,
            leader_seq: None,
            chain_head: None,
            exec_head: None,
            feed_lag: None,
            wall_lag_secs: None,
            unseen_blocks: None,
            contested: false,
            source: None,
            min_out_implied: None,
            min_out_bps: None,
            hooked: route_hooked(&trade.route),
            trade_index: None,
            unknown_cmd: trade.unknown_cmd,
            unadapted_reason: None,
            patched_skip: None,
            arrival_unix_ns: None,
            seq_peer: None,
            seq_hedge_peer: None,
            seq_hedge_ok: None,
            t_first_byte_ns: None,
            t_frame_done_ns: None,
            t_item_ready_ns: None,
            early_fire: false,
            early_override_reason: None,
            reader: None,
            socket_id: None,
            send_via: None,
            br_ok: None,
            br_err: None,
            t_br_write_ns: None,
            t_br_done_ns: None,
        }
    }

    pub fn dual_path(
        our_hash: Option<B256>,
        recv_after: &'static str,
        send_wait_ns: u64,
        warm_elapsed_ns: u64,
        t_post_start_ns: u64,
        t_seq_done_ns: u64,
        t_exec_done_ns: u64,
        exec_ok: bool,
        sequencer_ok: bool,
    ) -> Self {
        Self {
            tx_hash: our_hash.unwrap_or_default(),
            leader: Address::ZERO,
            venue: None,
            token: None,
            command_types: vec![],
            phase2_ok: false,
            tier: "send",
            decision: "DualPath".to_string(),
            min_out_basis: MinOutBasis::None,
            to: None,
            selector: None,
            signed: None,
            signed_sell: None,
            sell_hash: None,
            exit: None,
            claim_index: None,
            our_hash,
            entry_delta: None,
            queue_ns: None,
            detect_ns: None,
            recv_after: Some(recv_after),
            send_wait_ns: Some(send_wait_ns),
            warm_elapsed_ns: Some(warm_elapsed_ns),
            t_post_start_ns: Some(t_post_start_ns),
            t_seq_write_ns: None,
            t_seq_done_ns: Some(t_seq_done_ns),
            t_exec_write_ns: None,
            t_exec_done_ns: Some(t_exec_done_ns),
            exec_ok: Some(exec_ok),
            sequencer_ok: Some(sequencer_ok),
            exec_err: None,
            sequencer_err: None,
            leader_seq: None,
            chain_head: None,
            exec_head: None,
            feed_lag: None,
            wall_lag_secs: None,
            unseen_blocks: None,
            contested: false,
            source: None,
            min_out_implied: None,
            min_out_bps: None,
            hooked: false,
            trade_index: None,
            unknown_cmd: 0,
            unadapted_reason: None,
            patched_skip: None,
            arrival_unix_ns: None,
            seq_peer: None,
            seq_hedge_peer: None,
            seq_hedge_ok: None,
            t_first_byte_ns: None,
            t_frame_done_ns: None,
            t_item_ready_ns: None,
            early_fire: false,
            early_override_reason: None,
            reader: None,
            socket_id: None,
            send_via: None,
            br_ok: None,
            br_err: None,
            t_br_write_ns: None,
            t_br_done_ns: None,
        }
    }

    pub fn our_exit(
        sell_hash: B256,
        entry_hash: Option<B256>,
        venue: Option<VenueId>,
        token: Option<Address>,
        leader: Address,
        accepted: bool,
    ) -> Self {
        let mut row = Self::miss(
            &FeedTx {
                tx_hash: sell_hash,
                from: leader,
                to: Address::ZERO,
                value: Default::default(),
                input: Default::default(),
            },
            &Decision::WouldFire,
        );
        row.decision = if accepted {
            "OurExit".to_string()
        } else {
            "ExitReject".to_string()
        };
        row.venue = venue;
        row.token = token;
        row.leader = leader;
        row.our_hash = entry_hash;
        row.tier = "exit";
        row
    }

    pub fn miss(tx: &FeedTx, decision: &Decision) -> Self {
        Self {
            tx_hash: tx.tx_hash,
            leader: tx.from,
            venue: None,
            token: None,
            command_types: vec![],
            phase2_ok: false,
            tier: "none",
            decision: decision.to_string(),
            min_out_basis: MinOutBasis::None,
            to: Some(tx.to),
            selector: Some(tx.selector()),
            signed: None,
            signed_sell: None,
            sell_hash: None,
            exit: None,
            claim_index: None,
            our_hash: None,
            entry_delta: None,
            queue_ns: None,
            detect_ns: None,
            recv_after: None,
            send_wait_ns: None,
            warm_elapsed_ns: None,
            t_post_start_ns: None,
            t_seq_write_ns: None,
            t_seq_done_ns: None,
            t_exec_write_ns: None,
            t_exec_done_ns: None,
            exec_ok: None,
            sequencer_ok: None,
            exec_err: None,
            sequencer_err: None,
            leader_seq: None,
            chain_head: None,
            exec_head: None,
            feed_lag: None,
            wall_lag_secs: None,
            unseen_blocks: None,
            contested: false,
            source: None,
            min_out_implied: None,
            min_out_bps: None,
            hooked: false,
            trade_index: None,
            unknown_cmd: 0,
            unadapted_reason: None,
            patched_skip: None,
            arrival_unix_ns: None,
            seq_peer: None,
            seq_hedge_peer: None,
            seq_hedge_ok: None,
            t_first_byte_ns: None,
            t_frame_done_ns: None,
            t_item_ready_ns: None,
            early_fire: false,
            early_override_reason: None,
            reader: None,
            socket_id: None,
            send_via: None,
            br_ok: None,
            br_err: None,
            t_br_write_ns: None,
            t_br_done_ns: None,
        }
    }

    /// One drained batch had more frames than `max_frames`. `dropped` frames
    /// got router-bound recovery only; `router_bound` payloads were recovered.
    /// `leader_seq` = newest kept, `chain_head`/`exec_head` = first/last dropped.
    pub fn coalesced(
        kept_seq: Option<u64>,
        first_dropped: Option<u64>,
        last_dropped: Option<u64>,
        dropped: u64,
        router_bound: usize,
    ) -> Self {
        let mut row = Self::miss(
            &FeedTx {
                tx_hash: B256::ZERO,
                from: Address::ZERO,
                to: Address::ZERO,
                value: Default::default(),
                input: Default::default(),
            },
            &Decision::WouldFire,
        );
        row.decision = "Coalesced".to_string();
        row.tier = "intake";
        row.leader_seq = kept_seq;
        row.chain_head = first_dropped;
        row.exec_head = last_dropped;
        row.feed_lag = Some(dropped as i64);
        row.claim_index = Some(router_bound);
        row
    }

    pub fn skip_stale(leader_seq: Option<u64>, queue_ns: u64) -> Self {
        let mut row = Self::miss(
            &FeedTx {
                tx_hash: B256::ZERO,
                from: Address::ZERO,
                to: Address::ZERO,
                value: Default::default(),
                input: Default::default(),
            },
            &Decision::WouldFire,
        );
        row.decision = "Skip(Stale)".to_string();
        row.tier = "intake";
        row.leader_seq = leader_seq;
        row.queue_ns = Some(queue_ns);
        row
    }
}

/// Live tape: skip the full-chain miss rows that blew the 200MB file.
/// Replay still writes every row.
pub fn tape_hot_path(row: &TapeRow) -> bool {
    if row.exit.is_some() {
        return true;
    }
    !matches!(row.decision.as_str(), "Skip(Unknown)" | "Skip(NotRoster)")
}

pub fn scan_unaligned_addresses(blob: &[u8]) -> Vec<Address> {
    if blob.len() < 20 {
        return Vec::new();
    }
    let mut found = Vec::new();
    for i in 0..=blob.len() - 20 {
        let addr = Address::from_slice(&blob[i..i + 20]);
        if !addr.is_zero() {
            found.push(addr);
        }
    }
    found
}

fn route_hooked(route: &Route) -> bool {
    match route {
        Route::Uniswap(hops) => hops
            .iter()
            .any(|h| h.command_type == 2 && !h.hooks.is_zero()),
        Route::Direct { .. } | Route::Passthrough { .. } => false,
    }
}

fn route_tags(route: &Route) -> (Vec<u8>, bool) {
    match route {
        Route::Direct { .. } => (vec![27], true),
        Route::Passthrough { .. } => (vec![4], false),
        Route::Uniswap(hops) => {
            let command_types: Vec<u8> = hops.iter().map(|h| h.command_type).collect();
            let phase2_ok = !hops.is_empty() && hops.iter().all(|h| phase2_execute(h.command_type));
            (command_types, phase2_ok)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roster::SkipReason;
    use crate::types::Hop;
    use alloy::primitives::{Address, Bytes, B256, U256};

    fn hop(command_type: u8) -> Hop {
        Hop {
            command_type,
            token_in: Address::ZERO,
            token_out: Address::repeat_byte(0xbb),
            fee: 0,
            tick_spacing: 0,
            hooks: Address::ZERO,
            payer: Address::ZERO,
            pool_manager: Address::ZERO,
            execute_in_phase2: phase2_execute(command_type),
        }
    }

    fn dummy_exact() -> LeaderTrade {
        LeaderTrade {
            tx_hash: B256::repeat_byte(0x01),
            leader: Address::repeat_byte(0xaa),
            venue: VenueId::Gmgn,
            token: Address::repeat_byte(0xbb),
            amount_in: U256::from(1),
            amount_out_min: U256::from(1),
            route: Route::Uniswap(vec![hop(2)]),
            min_out_basis: MinOutBasis::Implied,
            is_sell: false,
            unknown_cmd: 0,
        }
    }

    #[test]
    fn unaligned_scan_finds_address_at_offset_one() {
        let mut blob = vec![0u8; 40];
        let addr = Address::repeat_byte(0xab);
        blob[1..21].copy_from_slice(addr.as_slice());
        let found = scan_unaligned_addresses(&blob);
        assert!(found.contains(&addr));
        let junk = Address::from(<[u8; 20]>::try_from(&blob[0..20]).unwrap());
        assert_ne!(addr, junk);
    }

    #[test]
    fn tape_row_tags_execute_set() {
        let mut t = dummy_exact();
        // A gmgn ct-27 hop makes the whole route decode-only: `map_hop` refuses it.
        t.route = Route::Uniswap(vec![hop(1), hop(2), hop(27)]);
        let row = TapeRow::from_trade(&t, "exact", &Decision::WouldFire);
        assert!(!row.phase2_ok);
        assert_eq!(row.command_types, vec![1, 2, 27]);

        t.route = Route::Uniswap(vec![hop(1), hop(2)]);
        let row = TapeRow::from_trade(&t, "exact", &Decision::WouldFire);
        assert!(row.phase2_ok);

        // Kind 3 follows the swapper caps.
        t.route = Route::Uniswap(vec![hop(3)]);
        let row = TapeRow::from_trade(&t, "exact", &Decision::WouldFire);
        assert!(!row.phase2_ok, "caps off by default");
        crate::encode::with_caps(
            crate::encode::SwapperCaps {
                pons_curve: true,
                resolve: false,
            },
            || {
                let row = TapeRow::from_trade(&t, "exact", &Decision::WouldFire);
                assert!(row.phase2_ok);
                assert_eq!(row.command_types, vec![3]);
            },
        );

        t.route = Route::Uniswap(vec![hop(0)]);
        let row = TapeRow::from_trade(&t, "exact", &Decision::WouldFire);
        assert!(row.phase2_ok);
        assert_eq!(row.command_types, vec![0]);

        t.route = Route::Uniswap(vec![hop(12), hop(2)]);
        let row = TapeRow::from_trade(&t, "exact", &Decision::WouldFire);
        assert!(row.phase2_ok);
        assert_eq!(row.command_types, vec![12, 2]);

        t.route = Route::Uniswap(vec![hop(4)]);
        let row = TapeRow::from_trade(&t, "exact", &Decision::WouldFire);
        assert!(!row.phase2_ok);
        assert_eq!(row.command_types, vec![4]);

        t.route = Route::Uniswap(vec![hop(20)]);
        let row = TapeRow::from_trade(&t, "exact", &Decision::WouldFire);
        assert!(!row.phase2_ok);
        assert_eq!(row.command_types, vec![20]);

        t.venue = VenueId::Pons;
        t.route = Route::Direct {
            to: Address::repeat_byte(0x11),
            selector: [0x59, 0xa8, 0x7b, 0xc1],
        };
        let row = TapeRow::from_trade(&t, "exact", &Decision::WouldFire);
        assert!(row.phase2_ok);

        t.venue = VenueId::Patched;
        t.route = Route::Passthrough {
            to: Address::repeat_byte(0x55),
            selector: [0x11, 0x22, 0x33, 0x44],
            candidates: vec![],
        };
        let row = TapeRow::from_trade(&t, "exact", &Decision::WouldFire);
        assert!(!row.phase2_ok);
        assert_eq!(row.command_types, vec![4]);
        assert!(!row.hooked);
    }

    #[test]
    fn miss_unknown_records_calldata_hash_not_the_bytes_in_the_row_summary() {
        let mut raw = vec![0x4d, 0x81, 0x9a, 0x2a];
        raw.extend_from_slice(&[0xab; 80]);
        let tx = FeedTx {
            tx_hash: B256::repeat_byte(0x99),
            from: Address::repeat_byte(0x01),
            to: Address::repeat_byte(0x02),
            value: U256::ZERO,
            input: Bytes::from(raw.clone()),
        };
        let calldata_hex = hex::encode(&raw);
        let row = TapeRow::miss(&tx, &Decision::Skip(SkipReason::Unknown));
        assert_eq!(row.tx_hash, tx.tx_hash);
        assert_eq!(row.to, Some(tx.to));
        assert_eq!(row.selector, Some([0x4d, 0x81, 0x9a, 0x2a]));
        let row_summary = format!("{row:?}");
        assert!(!row_summary.contains(&calldata_hex));
    }

    #[test]
    fn hot_path_drops_unknown_and_not_roster() {
        let tx = FeedTx {
            tx_hash: B256::repeat_byte(0x01),
            from: Address::repeat_byte(0x11),
            to: Address::repeat_byte(0x22),
            value: U256::ZERO,
            input: Bytes::new(),
        };
        let unknown = TapeRow::miss(&tx, &Decision::Skip(SkipReason::Unknown));
        let not_roster = TapeRow::miss(&tx, &Decision::Skip(SkipReason::NotRoster));
        let paused = TapeRow::miss(&tx, &Decision::Skip(SkipReason::Paused));
        assert!(!tape_hot_path(&unknown));
        assert!(!tape_hot_path(&not_roster));
        assert!(tape_hot_path(&paused));
        let mut not_roster_exit = not_roster.clone();
        not_roster_exit.exit = Some("ManualCatchup".to_string());
        assert!(tape_hot_path(&not_roster_exit));
        assert!(tape_hot_path(&TapeRow::from_trade(
            &dummy_exact(),
            "exact",
            &Decision::WouldFire
        )));
        let dual = TapeRow::dual_path(
            Some(B256::repeat_byte(0x11)),
            "warm",
            1,
            2,
            3,
            4,
            5,
            false,
            true,
        );
        assert_eq!(dual.decision, "DualPath");
        assert_eq!(dual.recv_after, Some("warm"));
        assert_eq!(dual.sequencer_ok, Some(true));
        assert!(tape_hot_path(&dual));
        let exit = TapeRow::our_exit(
            B256::repeat_byte(0x22),
            Some(B256::repeat_byte(0x11)),
            Some(VenueId::E492),
            Some(Address::repeat_byte(0x33)),
            Address::repeat_byte(0xaa),
            true,
        );
        assert_eq!(exit.decision, "OurExit");
        assert_eq!(exit.our_hash, Some(B256::repeat_byte(0x11)));
        assert!(tape_hot_path(&exit));
        assert!(tape_hot_path(&TapeRow::skip_stale(Some(11), 150_000_000)));
        let co = TapeRow::coalesced(Some(169), Some(100), Some(165), 66, 3);
        assert!(tape_hot_path(&co));
        assert_eq!(co.decision, "Coalesced");
        assert_eq!(co.tier, "intake");
        assert_eq!(co.leader_seq, Some(169));
        assert_eq!(co.chain_head, Some(100));
        assert_eq!(co.exec_head, Some(165));
        assert_eq!(co.feed_lag, Some(66));
        assert_eq!(co.claim_index, Some(3));
    }

    #[test]
    fn from_trade_flags_hooked_v4_hop() {
        // `dummy_exact()` and `hop(command_type)` are this module's existing helpers.
        let mut t = dummy_exact();
        let mut v4 = hop(2);
        v4.hooks = Address::repeat_byte(0x4e);
        t.route = Route::Uniswap(vec![hop(1), v4]);
        let row = TapeRow::from_trade(&t, "exact", &Decision::WouldFire);
        assert!(row.hooked);
        assert_eq!(row.trade_index, None);

        t.route = Route::Uniswap(vec![hop(1), hop(2)]);
        let row = TapeRow::from_trade(&t, "exact", &Decision::WouldFire);
        assert!(!row.hooked, "zero hooks is not hooked");
    }
}
