use crate::detect::detect_txs;
use crate::gmgn::GmgnVenue;
use crate::index::WarmIndex;
use crate::pons::PonsVenue;
use crate::recover::{recover_parallel, RecoveredTx};
use crate::roster::{LeaderCfg, Roster};
use crate::state::DeskState;
use crate::tape::TapeRow;
use crate::types::VenueId;
use crate::vault::VaultVenue;
use crate::venue::Venue;
use alloy::primitives::{keccak256, Address, Bytes, B256, U256};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::str::FromStr;

#[derive(Debug, Default, Clone)]
pub struct LeaderSkip {
    pub would_fire: usize,
    pub no_wallet: usize,
    pub in_flight: usize,
}

#[derive(Debug, Default, Clone)]
pub struct Census {
    pub txs: usize,
    pub roster_hits: usize,
    pub would_fire: usize,
    pub gmgn: usize,
    pub pons: usize,
    pub e492: usize,
    pub ur: usize,
    pub axiom: usize,
    pub instant: usize,
    pub sigma: usize,
    pub ff49: usize,
    pub x39: usize,
    pub misc: usize,
    pub v2_router: usize,
    pub patched: usize,
    pub vault: usize,
    pub unknown: usize,
    pub known_unadapted: usize,
    pub unadapted_by_reason: BTreeMap<&'static str, usize>,
    pub command_type: HashMap<u8, usize>,
    pub phase2_ok: usize,
    pub decode_only: usize,
    pub exact: usize,
    pub partial: usize,
    pub hooked: usize,
    pub ur_unknown_cmd: usize,
    pub multi_trade_txs: usize,
    pub trades_per_tx_max: usize,
    pub none: usize,
    pub skip: HashMap<String, usize>,
    pub by_leader: HashMap<Address, LeaderSkip>,
}

const NAMED_COMMANDS: &[u8] = &[1, 2, 3, 27, 0, 4];

pub fn summarize(rows: &[TapeRow]) -> Census {
    let mut s = Census::default();
    s.txs = rows.len();
    let mut ur_per_tx: HashMap<B256, (usize, bool)> = HashMap::new();
    for row in rows {
        for &ct in &row.command_types {
            *s.command_type.entry(ct).or_insert(0) += 1;
        }
        if row.phase2_ok {
            s.phase2_ok += 1;
        } else {
            s.decode_only += 1;
        }
        match row.tier {
            "exact" => s.exact += 1,
            "partial" => s.partial += 1,
            _ => s.none += 1,
        }
        if row.hooked {
            s.hooked += 1;
        }
        if let Some(r) = row.unadapted_reason {
            *s.unadapted_by_reason.entry(r.label()).or_insert(0) += 1;
        }
        match row.venue {
            Some(VenueId::Gmgn) => s.gmgn += 1,
            Some(VenueId::Pons) => s.pons += 1,
            Some(VenueId::E492) => s.e492 += 1,
            Some(VenueId::Ur) => {
                s.ur += 1;
                let e = ur_per_tx.entry(row.tx_hash).or_insert((0, false));
                e.0 += 1;
                if row.unknown_cmd > 0 {
                    e.1 = true;
                }
            }
            Some(VenueId::Axiom) => s.axiom += 1,
            Some(VenueId::Instant) => s.instant += 1,
            Some(VenueId::X39) => s.x39 += 1,
            Some(VenueId::Sigma) => s.sigma += 1,
            Some(VenueId::Ff49) => s.ff49 += 1,
            Some(VenueId::Misc) => s.misc += 1,
            Some(VenueId::V2Router) => s.v2_router += 1,
            Some(VenueId::Patched) => s.patched += 1,
            Some(VenueId::Vault) => s.vault += 1,
            None if row.decision == "Skip(KnownUnadapted)" => s.known_unadapted += 1,
            None => s.unknown += 1,
        }
        if row.venue.is_some() {
            s.roster_hits += 1;
        }
        if row.decision == "WouldFire" {
            s.would_fire += 1;
        } else if let Some(label) = skip_label(&row.decision) {
            *s.skip.entry(label.to_string()).or_insert(0) += 1;
        }
        if row.decision == "WouldFire" {
            s.by_leader.entry(row.leader).or_default().would_fire += 1;
        } else if row.decision == "Skip(NoWallet)" {
            s.by_leader.entry(row.leader).or_default().no_wallet += 1;
        } else if row.decision == "Skip(InFlight)" {
            s.by_leader.entry(row.leader).or_default().in_flight += 1;
        }
    }
    for &(n, flagged) in ur_per_tx.values() {
        if n > 1 {
            s.multi_trade_txs += 1;
        }
        if flagged {
            s.ur_unknown_cmd += 1;
        }
        if n > s.trades_per_tx_max {
            s.trades_per_tx_max = n;
        }
    }
    s
}

fn skip_label(decision: &str) -> Option<&'static str> {
    match decision {
        "Skip(NotRoster)" => Some("not_roster"),
        "Skip(LeaderSell)" => Some("leader_sell"),
        "Skip(Dust)" => Some("dust"),
        "Skip(AlreadyHeld)" => Some("already_held"),
        "Skip(Catchup)" => Some("catchup"),
        "Skip(Paused)" => Some("paused"),
        "Skip(PartialDisabled)" => Some("partial_disabled"),
        "Skip(Unknown)" => Some("unknown"),
        "Skip(KnownUnadapted)" => Some("known_unadapted"),
        "Skip(NotEncodable)" => Some("not_encodable"),
        "Skip(NoSizeForAsset)" => Some("no_size"),
        "Skip(NoWallet)" => Some("no_wallet"),
        "Skip(InFlight)" => Some("in_flight"),
        "Skip(GasBudget)" => Some("gas_budget"),
        "Skip(UnknownCmd)" => Some("unknown_cmd"),
        "Skip(AwaitingLeaderSell)" => Some("awaiting_leader_sell"),
        _ => None,
    }
}

pub fn format_census(s: &Census) -> String {
    let ct = |k: u8| s.command_type.get(&k).copied().unwrap_or(0);
    let other: usize = s
        .command_type
        .iter()
        .filter(|(k, _)| !NAMED_COMMANDS.contains(k))
        .map(|(_, v)| *v)
        .sum();
    let skip = |k: &str| s.skip.get(k).copied().unwrap_or(0);
    let base = format!(
        "replay txs={} roster_hits={} would_fire={}\n\
venue gmgn={} pons={} e492={} ur={} axiom={} instant={} x39={} sigma={} misc={} v2_router={} unknown={} known_unadapted={}\n\
ur trades_per_tx_max={} hooked={} unknown_cmd={}\n\
commandType 1={} 2={} 3={} 27={} 0={} 4={} other={}\n\
phase2_ok={} decode_only={}\n\
tier exact={} partial={} none={} hooked={}\n\
skip not_roster={} leader_sell={} dust={} already_held={} catchup={} paused={} partial_disabled={} unknown={} known_unadapted={} not_encodable={} no_size={} no_wallet={}\n",
        s.txs,
        s.roster_hits,
        s.would_fire,
        s.gmgn,
        s.pons,
        s.e492,
        s.ur,
        s.axiom,
        s.instant,
        s.x39,
        s.sigma,
        s.misc,
        s.v2_router,
        s.unknown,
        s.known_unadapted,
        s.trades_per_tx_max,
        s.hooked,
        s.ur_unknown_cmd,
        ct(1),
        ct(2),
        ct(3),
        ct(27),
        ct(0),
        ct(4),
        other,
        s.phase2_ok,
        s.decode_only,
        s.exact,
        s.partial,
        s.none,
        s.hooked,
        skip("not_roster"),
        skip("leader_sell"),
        skip("dust"),
        skip("already_held"),
        skip("catchup"),
        skip("paused"),
        skip("partial_disabled"),
        skip("unknown"),
        skip("known_unadapted"),
        skip("not_encodable"),
        skip("no_size"),
        skip("no_wallet"),
    );
    let reasons = if s.unadapted_by_reason.is_empty() {
        "unadapted none".to_string()
    } else {
        let mut line = String::from("unadapted");
        for (k, v) in &s.unadapted_by_reason {
            line.push_str(&format!(" {k}={v}"));
        }
        line
    };
    let mut leaders: Vec<_> = s.by_leader.iter().collect();
    leaders.sort_by_key(|(addr, _)| *addr);
    let extra: String = leaders
        .into_iter()
        .map(|(addr, n)| {
            format!(
                "leader {addr:#x} would_fire={} no_wallet={} in_flight={}\n",
                n.would_fire, n.no_wallet, n.in_flight
            )
        })
        .collect();
    format!("{base}{reasons}\n{extra}")
}

pub struct DefaultVenues {
    vault: VaultVenue,
    gmgn: GmgnVenue,
    e492: crate::e492::E492Venue,
    pons: PonsVenue,
    ur: crate::ur::UrVenue,
    axiom: crate::axiom::AxiomVenue,
    instant: crate::instant::InstantVenue,
    x39: crate::x39::X39Venue,
    sigma: crate::sigma::SigmaVenue,
    ff49: crate::ff49::Ff49Venue,
    v2_router: crate::v2_router::V2RouterVenue,
    misc: crate::misc_swap::MiscSwap,
}

impl DefaultVenues {
    pub fn new() -> Self {
        Self {
            vault: VaultVenue,
            gmgn: GmgnVenue,
            e492: crate::e492::E492Venue,
            pons: PonsVenue,
            ur: crate::ur::UrVenue,
            axiom: crate::axiom::AxiomVenue,
            instant: crate::instant::InstantVenue,
            x39: crate::x39::X39Venue,
            sigma: crate::sigma::SigmaVenue,
            ff49: crate::ff49::Ff49Venue,
            v2_router: crate::v2_router::V2RouterVenue,
            misc: crate::misc_swap::MiscSwap,
        }
    }
    /// Classify order. Vault first so packed / 0x2bb016c2 never fall to misc.
    pub fn as_slice(&self) -> [&dyn Venue; 12] {
        [
            &self.vault,
            &self.gmgn,
            &self.e492,
            &self.pons,
            &self.ur,
            &self.axiom,
            &self.instant,
            &self.x39,
            &self.sigma,
            &self.ff49,
            &self.v2_router,
            &self.misc,
        ]
    }
}

impl Default for DefaultVenues {
    fn default() -> Self {
        Self::new()
    }
}

pub fn default_venues() -> DefaultVenues {
    DefaultVenues::new()
}

pub fn detect_once(
    txs: &[RecoveredTx],
    catchup: bool,
    roster: &mut Roster,
    state: &mut DeskState,
    idx: &mut WarmIndex,
) -> Vec<TapeRow> {
    let v = default_venues();
    detect_txs(
        txs,
        catchup,
        roster,
        state,
        idx,
        &v.as_slice(),
        None,
        None,
        None,
    )
}

pub fn load_replay(path: &Path) -> anyhow::Result<Vec<RecoveredTx>> {
    if path.is_dir() {
        let mut txs = Vec::new();
        let mut files: Vec<_> = fs::read_dir(path)?.filter_map(|e| e.ok()).collect();
        files.sort_by_key(|e| e.file_name());
        for entry in files {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let text = fs::read_to_string(&p)?;
            txs.extend(recover_from_text(&text));
        }
        return Ok(txs);
    }
    let text = fs::read_to_string(path)?;
    load_replay_text(&text)
}

pub fn load_replay_text(text: &str) -> anyhow::Result<Vec<RecoveredTx>> {
    let mut txs = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(line)
            .map_err(|e| anyhow::anyhow!("replay line {}: {e}", i + 1))?;
        if let Some(text) = value.get("text").and_then(|t| t.as_str()) {
            txs.extend(recover_from_text(text));
            continue;
        }
        txs.push(
            parse_feed_shaped(&value).ok_or_else(|| {
                anyhow::anyhow!("replay line {}: need from/to/value/input", i + 1)
            })?,
        );
    }
    Ok(txs)
}

fn recover_from_text(text: &str) -> Vec<RecoveredTx> {
    let frames = crate::feed::parse_feed_frame(text);
    let mut payloads = Vec::new();
    for frame in frames {
        payloads.extend(frame.payloads);
    }
    recover_parallel(&payloads)
}

#[derive(Debug, Deserialize)]
struct RosterEntry {
    address: String,
    #[serde(default)]
    min_leader_wei: String,
    #[serde(default)]
    size_by_asset: HashMap<String, String>,
    #[serde(default)]
    match_leader: bool,
    #[serde(default)]
    match_cap_by_asset: HashMap<String, String>,
    #[serde(default)]
    hold: Option<u64>,
    #[serde(default)]
    exit_mode: Option<String>,
    #[serde(default)]
    reentries: bool,
    #[serde(default)]
    max_adds: Option<u32>,
    #[serde(default)]
    curve_slippage_bps: Option<u32>,
    #[serde(default = "default_true")]
    patched_copy: bool,
    #[serde(default)]
    tp_bps: Option<u32>,
    #[serde(default)]
    tps: Vec<crate::types::TpRung>,
    #[serde(default)]
    sl_bps: Option<u32>,
    #[serde(default)]
    sell_after_blocks: Option<u8>,
    #[serde(default)]
    after_leader_sell: bool,
    #[serde(default = "default_true")]
    first_buy_wins: bool,
}

fn default_true() -> bool {
    true
}

pub fn load_roster(path: Option<&Path>) -> anyhow::Result<Roster> {
    let mut roster = Roster::default();
    let Some(path) = path else {
        return Ok(roster);
    };
    let text = fs::read_to_string(path)?;
    let entries: Vec<RosterEntry> = serde_json::from_str(&text)?;
    for entry in entries {
        let address = Address::from_str(entry.address.trim())
            .map_err(|_| anyhow::anyhow!("invalid roster address"))?;
        let min_leader_wei = if entry.min_leader_wei.is_empty() {
            U256::ZERO
        } else {
            parse_u256_str(&entry.min_leader_wei).unwrap_or(U256::ZERO)
        };
        let mut cfg = LeaderCfg::with_min_leader_wei(min_leader_wei);
        if let Some(hold) = entry.hold {
            cfg.hold_secs = hold;
        }
        if let Some(mode) = entry.exit_mode.as_deref() {
            cfg.exit_mode = match mode {
                "timer" => crate::types::ExitMode::Timer,
                "mirror_sell" => crate::types::ExitMode::MirrorSell,
                "mirror_proportion" => crate::types::ExitMode::MirrorProportion,
                "packed" => crate::types::ExitMode::Packed,
                "mirror_or_timer" => crate::types::ExitMode::MirrorOrTimer,
                other => {
                    return Err(anyhow::anyhow!("unknown exit_mode {other}"));
                }
            };
        }
        cfg.reentries = entry.reentries;
        cfg.max_adds = entry.max_adds;
        cfg.match_leader = entry.match_leader;
        if let Some(bps) = entry.curve_slippage_bps {
            if bps > 9500 {
                return Err(anyhow::anyhow!(
                    "curve_slippage_bps {bps} > 9500 for {address:#x}"
                ));
            }
            cfg.curve_slippage_bps = bps;
        }
        cfg.patched_copy = entry.patched_copy;
        if let Some(bps) = entry.tp_bps {
            if cfg.exit_mode != crate::types::ExitMode::MirrorOrTimer {
                return Err(anyhow::anyhow!(
                    "tp_bps set on {address:#x} but exit_mode is not mirror_or_timer"
                ));
            }
            if !(500..=20_000).contains(&bps) {
                return Err(anyhow::anyhow!(
                    "tp_bps {bps} out of 500..=20000 for {address:#x}"
                ));
            }
            cfg.tp_bps = Some(bps);
        }
        if !entry.tps.is_empty() {
            if cfg.exit_mode != crate::types::ExitMode::MirrorProportion {
                return Err(anyhow::anyhow!(
                    "tps set on {address:#x} but exit_mode is not mirror_proportion"
                ));
            }
            if entry.tps.len() > 4 {
                return Err(anyhow::anyhow!("tps longer than 4 for {address:#x}"));
            }
            let mut prev = 0u32;
            let mut sold = 0u32;
            for rung in &entry.tps {
                if !(500..=100_000).contains(&rung.bps) {
                    return Err(anyhow::anyhow!(
                        "tp bps {} out of 500..=100000 for {address:#x}",
                        rung.bps
                    ));
                }
                if rung.bps <= prev {
                    return Err(anyhow::anyhow!("tp bps must increase for {address:#x}"));
                }
                if !(100..=10_000).contains(&rung.sell_bps) {
                    return Err(anyhow::anyhow!(
                        "sell bps {} out of 100..=10000 for {address:#x}",
                        rung.sell_bps
                    ));
                }
                prev = rung.bps;
                sold = sold.saturating_add(rung.sell_bps);
            }
            if sold > 10_000 {
                return Err(anyhow::anyhow!(
                    "tp sell shares exceed 100% for {address:#x}"
                ));
            }
            cfg.tps = entry.tps;
        }
        if let Some(bps) = entry.sl_bps {
            if cfg.exit_mode != crate::types::ExitMode::MirrorOrTimer {
                return Err(anyhow::anyhow!(
                    "sl_bps set on {address:#x} but exit_mode is not mirror_or_timer"
                ));
            }
            if !(1_000..=9_000).contains(&bps) {
                return Err(anyhow::anyhow!(
                    "sl_bps {bps} out of 1000..=9000 for {address:#x}"
                ));
            }
            cfg.sl_bps = Some(bps);
        }
        if let Some(k) = entry.sell_after_blocks {
            if cfg.exit_mode != crate::types::ExitMode::Packed {
                return Err(anyhow::anyhow!(
                    "sell_after_blocks set on {address:#x} but exit_mode is not packed"
                ));
            }
            if k > 5 {
                return Err(anyhow::anyhow!(
                    "sell_after_blocks {k} > 5 for {address:#x}"
                ));
            }
            cfg.sell_after_blocks = Some(k);
        }
        cfg.after_leader_sell = entry.after_leader_sell;
        cfg.first_buy_wins = entry.first_buy_wins;
        for (asset_s, size_s) in entry.size_by_asset {
            let asset = Address::from_str(asset_s.trim())
                .map_err(|_| anyhow::anyhow!("invalid size_by_asset address"))?;
            let size = parse_u256_str(&size_s)
                .ok_or_else(|| anyhow::anyhow!("invalid size_by_asset amount"))?;
            cfg.size_by_asset.insert(asset, size);
        }
        for (asset_s, size_s) in entry.match_cap_by_asset {
            let asset = Address::from_str(asset_s.trim())
                .map_err(|_| anyhow::anyhow!("invalid match_cap_by_asset address"))?;
            let size = parse_u256_str(&size_s)
                .ok_or_else(|| anyhow::anyhow!("invalid match_cap_by_asset amount"))?;
            cfg.match_cap_by_asset.insert(asset, size);
        }
        roster.upsert(address, cfg);
    }
    Ok(roster)
}

pub fn write_tape_jsonl(rows: &[TapeRow], mut w: impl Write) -> io::Result<()> {
    for row in rows {
        serde_json::to_writer(&mut w, &tape_json(row))?;
        w.write_all(b"\n")?;
    }
    Ok(())
}

fn tape_json(row: &TapeRow) -> Value {
    let mut v = serde_json::json!({
        "tx_hash": format!("{:#x}", row.tx_hash),
        "leader": format!("{:#x}", row.leader),
        "venue": match row.venue {
            Some(VenueId::Gmgn) => "gmgn",
            Some(VenueId::Pons) => "pons",
            Some(VenueId::E492) => "e492",
            Some(VenueId::Ur) => "ur",
            Some(VenueId::Axiom) => "axiom",
            Some(VenueId::Instant) => "instant",
            Some(VenueId::X39) => "x39",
            Some(VenueId::Sigma) => "sigma",
            Some(VenueId::Ff49) => "ff49",
            Some(VenueId::Misc) => "misc",
            Some(VenueId::V2Router) => "v2_router",
            Some(VenueId::Patched) => "patched",
            Some(VenueId::Vault) => "vault",
            None => "unknown",
        },
        "token": row.token.map(|t| format!("{:#x}", t)),
        "command_types": row.command_types,
        "phase2_ok": row.phase2_ok,
        "tier": row.tier,
        "decision": row.decision,
        "min_out_basis": format!("{:?}", row.min_out_basis),
        "to": row.to.map(|t| format!("{:#x}", t)),
        "selector": row.selector.map(|s| format!("0x{}", hex::encode(s))),
        "claim_index": row.claim_index,
        "our_hash": row.our_hash.map(|h| format!("{:#x}", h)),
        "entry_delta": row.entry_delta,
        "queue_ns": row.queue_ns,
        "detect_ns": row.detect_ns,
        "recv_after": row.recv_after,
        "send_wait_ns": row.send_wait_ns,
        "warm_elapsed_ns": row.warm_elapsed_ns,
        "t_post_start_ns": row.t_post_start_ns,
        "t_seq_write_ns": row.t_seq_write_ns,
        "t_seq_done_ns": row.t_seq_done_ns,
        "t_exec_write_ns": row.t_exec_write_ns,
        "t_exec_done_ns": row.t_exec_done_ns,
        "exec_ok": row.exec_ok,
        "sequencer_ok": row.sequencer_ok,
        "exec_err": row.exec_err,
        "sequencer_err": row.sequencer_err,
        "leader_seq": row.leader_seq,
        "chain_head": row.chain_head,
        "exec_head": row.exec_head,
        "feed_lag": row.feed_lag,
        "wall_lag_secs": row.wall_lag_secs,
        "unseen_blocks": row.unseen_blocks,
        "contested": row.contested,
        "hooked": row.hooked,
        "trade_index": row.trade_index,
        "source": row.source,
        "min_out_implied": row.min_out_implied.map(|v| format!("{v:#x}")),
        "min_out_bps": row.min_out_bps,
        "unadapted_reason": row.unadapted_reason.map(|r| r.label()),
    });
    v["patched_skip"] = serde_json::json!(row.patched_skip);
    v["arrival_unix_ns"] = serde_json::json!(row.arrival_unix_ns);
    v["seq_peer"] = serde_json::json!(row.seq_peer);
    v["seq_hedge_peer"] = serde_json::json!(row.seq_hedge_peer);
    v["seq_hedge_ok"] = serde_json::json!(row.seq_hedge_ok);
    v["t_first_byte_ns"] = serde_json::json!(row.t_first_byte_ns);
    v["t_frame_done_ns"] = serde_json::json!(row.t_frame_done_ns);
    v["t_item_ready_ns"] = serde_json::json!(row.t_item_ready_ns);
    v["early_fire"] = serde_json::json!(row.early_fire);
    v["early_override_reason"] = serde_json::json!(row.early_override_reason);
    v["reader"] = serde_json::json!(row.reader);
    v["socket_id"] = serde_json::json!(row.socket_id);
    v["send_via"] = serde_json::json!(row.send_via);
    v["br_ok"] = serde_json::json!(row.br_ok);
    v["br_err"] = serde_json::json!(row.br_err);
    v["t_br_write_ns"] = serde_json::json!(row.t_br_write_ns);
    v["t_br_done_ns"] = serde_json::json!(row.t_br_done_ns);
    v
}

fn parse_feed_shaped(value: &Value) -> Option<RecoveredTx> {
    let from = parse_address(value.get("from")?)?;
    let to = parse_address(value.get("to")?)?;
    let value_wei = parse_u256(value.get("value")?)?;
    let input = parse_bytes(value.get("input")?)?;
    let tx_hash = value
        .get("tx_hash")
        .or_else(|| value.get("tx"))
        .and_then(parse_b256)
        .unwrap_or_else(|| {
            let mut buf = Vec::with_capacity(20 + 20 + 32 + input.len());
            buf.extend_from_slice(from.as_slice());
            buf.extend_from_slice(to.as_slice());
            buf.extend_from_slice(&value_wei.to_be_bytes::<32>());
            buf.extend_from_slice(&input);
            keccak256(&buf)
        });
    Some(RecoveredTx {
        tx_hash,
        from,
        to: Some(to),
        value: value_wei,
        input,
    })
}

fn parse_address(v: &Value) -> Option<Address> {
    Address::from_str(v.as_str()?.trim()).ok()
}

fn parse_b256(v: &Value) -> Option<B256> {
    B256::from_str(v.as_str()?.trim()).ok()
}

fn parse_u256(v: &Value) -> Option<U256> {
    match v {
        Value::String(s) => parse_u256_str(s),
        Value::Number(n) => n.as_u64().map(U256::from),
        _ => None,
    }
}

fn parse_u256_str(s: &str) -> Option<U256> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        U256::from_str_radix(hex, 16).ok()
    } else {
        U256::from_str(s).ok()
    }
}

fn parse_bytes(v: &Value) -> Option<Bytes> {
    let s = v.as_str()?.trim();
    let hex = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    alloy::primitives::hex::decode(hex).ok().map(Bytes::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roster::{Decision, SkipReason};
    use crate::tape::TapeRow;
    use crate::types::{phase2_execute, FeedTx, Hop, LeaderTrade, MinOutBasis, Route, VenueId};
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

    fn gmgn_exact(hash_byte: u8, hops: Vec<Hop>) -> LeaderTrade {
        LeaderTrade {
            tx_hash: B256::repeat_byte(hash_byte),
            leader: Address::repeat_byte(0xaa),
            venue: VenueId::Gmgn,
            token: Address::repeat_byte(0xbb),
            amount_in: U256::from(1),
            amount_out_min: U256::from(1),
            route: Route::Uniswap(hops),
            min_out_basis: MinOutBasis::Implied,
            is_sell: false,
            unknown_cmd: 0,
        }
    }

    fn pons_direct() -> LeaderTrade {
        LeaderTrade {
            tx_hash: B256::repeat_byte(0x03),
            leader: Address::repeat_byte(0xaa),
            venue: VenueId::Pons,
            token: Address::repeat_byte(0xcc),
            amount_in: U256::from(1),
            amount_out_min: U256::from(1),
            route: Route::Direct {
                to: Address::repeat_byte(0x11),
                selector: [0x59, 0xa8, 0x7b, 0xc1],
            },
            min_out_basis: MinOutBasis::None,
            is_sell: false,
            unknown_cmd: 0,
        }
    }

    #[test]
    fn census_counts_command_types_and_phase2_ok() {
        let rows = vec![
            TapeRow::from_trade(
                &gmgn_exact(0x01, vec![hop(1)]),
                "exact",
                &Decision::WouldFire,
            ),
            TapeRow::from_trade(
                &gmgn_exact(0x02, vec![hop(2)]),
                "exact",
                &Decision::WouldFire,
            ),
            TapeRow::from_trade(&pons_direct(), "exact", &Decision::WouldFire),
            TapeRow::miss(
                &FeedTx {
                    tx_hash: B256::repeat_byte(0x04),
                    from: Address::repeat_byte(0x01),
                    to: Address::repeat_byte(0x02),
                    value: U256::ZERO,
                    input: Bytes::from(vec![0xde, 0xad, 0xbe, 0xef]),
                },
                &Decision::Skip(SkipReason::Unknown),
            ),
        ];
        let s = summarize(&rows);
        assert_eq!(s.command_type.get(&1), Some(&1));
        assert!(s.phase2_ok >= 1);
        assert!(s.decode_only >= 0);
        assert_eq!(s.command_type.get(&2), Some(&1));
        assert_eq!(s.command_type.get(&27), Some(&1));
        assert_eq!(s.phase2_ok, 3);
        assert_eq!(s.decode_only, 1);
        let printed = format_census(&s);
        assert!(printed.contains("commandType 1=1 2=1 3=0 27=1"));
        assert!(!printed.contains("http"));
        assert!(!printed.contains("wss://"));
    }

    #[test]
    fn census_prints_e492_count() {
        let trade = LeaderTrade {
            tx_hash: B256::repeat_byte(0x05),
            leader: Address::repeat_byte(0xaa),
            venue: VenueId::E492,
            token: Address::repeat_byte(0xbb),
            amount_in: U256::from(1),
            amount_out_min: U256::from(1),
            route: Route::Uniswap(vec![hop(1)]),
            min_out_basis: MinOutBasis::Implied,
            is_sell: false,
            unknown_cmd: 0,
        };
        let rows = vec![TapeRow::from_trade(&trade, "exact", &Decision::WouldFire)];
        let printed = format_census(&summarize(&rows));
        assert!(printed.contains("e492=1"));
        assert!(!printed.contains("http"));
        assert!(!printed.contains("wss://"));
    }

    #[test]
    fn census_counts_instant() {
        let mut row = TapeRow::miss(
            &FeedTx {
                tx_hash: B256::repeat_byte(0x11),
                from: Address::repeat_byte(0x22),
                to: Address::repeat_byte(0x33),
                value: U256::ZERO,
                input: Bytes::new(),
            },
            &crate::roster::Decision::Skip(crate::roster::SkipReason::Unknown),
        );
        row.venue = Some(VenueId::Instant);
        row.tier = "exact";
        let s = summarize(&[row]);
        assert_eq!(s.instant, 1);
    }

    #[test]
    fn miss_tape_json_includes_to_and_selector_not_calldata() {
        let instant = Address::from_str("0000ffffbe8efe702c8703ae3477ff5de3d319c0").unwrap();
        let mut raw = vec![0x12, 0x34, 0x56, 0x78];
        raw.extend_from_slice(&[0xab; 80]);
        let txs = vec![RecoveredTx {
            tx_hash: B256::repeat_byte(0x99),
            from: Address::repeat_byte(0x01),
            to: Some(instant),
            value: U256::ZERO,
            input: Bytes::from(raw.clone()),
        }];
        let mut roster = Roster::default();
        let mut state = DeskState::new();
        state.paused = false;
        let mut idx = WarmIndex::default();
        let rows = detect_once(&txs, false, &mut roster, &mut state, &mut idx);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].tier, "none");
        let mut buf = Vec::new();
        write_tape_jsonl(&rows, &mut buf).unwrap();
        let dumped = String::from_utf8(buf).unwrap();
        let json: Value = serde_json::from_str(dumped.trim()).unwrap();
        assert_eq!(json["to"], format!("{instant:#x}"));
        assert_eq!(json["selector"], "0x12345678");
        let calldata_hex = hex::encode(&raw);
        assert!(!dumped.contains(&calldata_hex));
    }

    #[test]
    fn census_prints_fire_skip_labels_not_wrap_boundary() {
        let rows = vec![
            TapeRow::from_trade(
                &gmgn_exact(0x01, vec![hop(1)]),
                "exact",
                &Decision::Skip(SkipReason::NotEncodable),
            ),
            TapeRow::from_trade(
                &gmgn_exact(0x02, vec![hop(1)]),
                "exact",
                &Decision::Skip(SkipReason::NoSizeForAsset),
            ),
            TapeRow::from_trade(
                &gmgn_exact(0x03, vec![hop(1)]),
                "exact",
                &Decision::Skip(SkipReason::NoWallet),
            ),
        ];
        let printed = format_census(&summarize(&rows));
        assert!(printed.contains("not_encodable=1"));
        assert!(printed.contains("no_size=1"));
        assert!(printed.contains("no_wallet=1"));
        assert!(!printed.contains("wrap_boundary"));
    }

    #[test]
    fn census_prints_per_leader_occupancy() {
        let a = Address::repeat_byte(0xaa);
        let b = Address::repeat_byte(0xbb);
        let c = Address::repeat_byte(0xcc);
        let mut fire = TapeRow::from_trade(
            &gmgn_exact(0x01, vec![hop(1)]),
            "exact",
            &Decision::WouldFire,
        );
        fire.leader = a;
        let mut miss = TapeRow::from_trade(
            &gmgn_exact(0x02, vec![hop(1)]),
            "exact",
            &Decision::Skip(SkipReason::NoWallet),
        );
        miss.leader = a;
        let mut inflight = TapeRow::from_trade(
            &gmgn_exact(0x03, vec![hop(1)]),
            "exact",
            &Decision::Skip(SkipReason::InFlight),
        );
        inflight.leader = b;
        let mut dust = TapeRow::from_trade(
            &gmgn_exact(0x04, vec![hop(1)]),
            "exact",
            &Decision::Skip(SkipReason::Dust),
        );
        dust.leader = c;
        let printed = format_census(&summarize(&[fire, miss, inflight, dust]));
        assert!(printed.contains(&format!(
            "leader {a:#x} would_fire=1 no_wallet=1 in_flight=0"
        )));
        assert!(printed.contains(&format!(
            "leader {b:#x} would_fire=0 no_wallet=0 in_flight=1"
        )));
        assert!(!printed.contains(&format!("leader {c:#x}")));
    }

    #[test]
    fn tape_json_includes_land_metrics() {
        let our_hash = B256::repeat_byte(0xab);
        let row = TapeRow {
            tx_hash: B256::repeat_byte(0x01),
            leader: Address::repeat_byte(0xaa),
            venue: Some(VenueId::Gmgn),
            token: Some(Address::repeat_byte(0xbb)),
            command_types: vec![2],
            phase2_ok: true,
            tier: "exact",
            decision: "OurFill".to_string(),
            min_out_basis: MinOutBasis::Implied,
            to: None,
            selector: None,
            signed: None,
            signed_sell: None,
            sell_hash: None,
            exit: None,
            claim_index: Some(2),
            our_hash: Some(our_hash),
            entry_delta: Some(1),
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
        };
        let mut buf = Vec::new();
        write_tape_jsonl(&[row], &mut buf).unwrap();
        let json: Value = serde_json::from_str(String::from_utf8(buf).unwrap().trim()).unwrap();
        assert_eq!(json["decision"], "OurFill");
        assert_eq!(json["entry_delta"], 1);
        assert_eq!(json["claim_index"], 2);
        assert_eq!(json["our_hash"], format!("{our_hash:#x}"));
    }

    #[test]
    fn tape_json_includes_send_clocks() {
        let our_hash = B256::repeat_byte(0xcd);
        let row = TapeRow {
            tx_hash: B256::repeat_byte(0x01),
            leader: Address::repeat_byte(0xaa),
            venue: Some(VenueId::E492),
            token: Some(Address::repeat_byte(0xbb)),
            command_types: vec![1, 2],
            phase2_ok: true,
            tier: "send",
            decision: "DualPath".to_string(),
            min_out_basis: MinOutBasis::None,
            to: None,
            selector: None,
            signed: None,
            signed_sell: None,
            sell_hash: None,
            exit: None,
            claim_index: Some(0),
            our_hash: Some(our_hash),
            entry_delta: None,
            queue_ns: Some(11),
            detect_ns: Some(22),
            recv_after: Some("warm"),
            send_wait_ns: Some(33),
            warm_elapsed_ns: Some(44),
            t_post_start_ns: Some(55),
            t_seq_done_ns: Some(66),
            t_exec_done_ns: Some(77),
            t_seq_write_ns: Some(60),
            t_exec_write_ns: Some(70),
            exec_ok: Some(false),
            sequencer_ok: Some(true),
            exec_err: Some("nonce too low".into()),
            sequencer_err: None,
            leader_seq: Some(100),
            chain_head: Some(101),
            exec_head: Some(101),
            feed_lag: Some(1),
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
            arrival_unix_ns: Some(99),
            seq_peer: Some("3.142.9.34".into()),
            seq_hedge_peer: None,
            seq_hedge_ok: None,
            t_first_byte_ns: None,
            t_frame_done_ns: None,
            t_item_ready_ns: None,
            early_fire: false,
            early_override_reason: None,
            reader: None,
            socket_id: None,
            send_via: Some("dual"),
            br_ok: None,
            br_err: None,
            t_br_write_ns: None,
            t_br_done_ns: None,
        };
        let mut buf = Vec::new();
        write_tape_jsonl(&[row], &mut buf).unwrap();
        let json: Value = serde_json::from_str(String::from_utf8(buf).unwrap().trim()).unwrap();
        assert_eq!(json["queue_ns"], 11);
        assert_eq!(json["detect_ns"], 22);
        assert_eq!(json["recv_after"], "warm");
        assert_eq!(json["send_wait_ns"], 33);
        assert_eq!(json["warm_elapsed_ns"], 44);
        assert_eq!(json["t_post_start_ns"], 55);
        assert_eq!(json["t_seq_done_ns"], 66);
        assert_eq!(json["t_exec_done_ns"], 77);
        assert_eq!(json["t_seq_write_ns"], 60);
        assert_eq!(json["t_exec_write_ns"], 70);
        assert_eq!(json["leader_seq"], 100);
        assert_eq!(json["chain_head"], 101);
        assert_eq!(json["exec_head"], 101);
        assert_eq!(json["feed_lag"], 1);
        assert_eq!(json["exec_ok"], false);
        assert_eq!(json["sequencer_ok"], true);
        assert_eq!(json["exec_err"], "nonce too low");
        assert_eq!(json["sequencer_err"], serde_json::Value::Null);
        assert_eq!(json["our_hash"], format!("{our_hash:#x}"));
        assert_eq!(json["decision"], "DualPath");
        assert_eq!(json["arrival_unix_ns"], 99);
        assert_eq!(json["seq_peer"], "3.142.9.34");
        assert_eq!(json["send_via"], "dual");
        assert_eq!(json["br_ok"], serde_json::Value::Null);
        assert_eq!(json["br_err"], serde_json::Value::Null);
        assert_eq!(json["t_br_write_ns"], serde_json::Value::Null);
        assert_eq!(json["t_br_done_ns"], serde_json::Value::Null);
    }

    #[test]
    fn tape_json_includes_pipeline_stamps() {
        let mut row = TapeRow::skip_stale(Some(1), 0);
        row.t_first_byte_ns = Some(10);
        row.t_frame_done_ns = Some(20);
        row.reader = Some("blocking");
        row.socket_id = Some(0);
        row.early_fire = false;
        let v = tape_json(&row);
        assert_eq!(v["t_first_byte_ns"], 10);
        assert_eq!(v["t_frame_done_ns"], 20);
        assert_eq!(v["t_item_ready_ns"], serde_json::Value::Null);
        assert_eq!(v["early_fire"], false);
        assert_eq!(v["early_override_reason"], serde_json::Value::Null);
        assert_eq!(v["reader"], "blocking");
        assert_eq!(v["socket_id"], 0);
    }

    #[test]
    fn census_counts_unadapted_by_reason_and_tape_json_carries_it() {
        use crate::types::UnadaptedReason;
        let feed = FeedTx {
            tx_hash: B256::repeat_byte(0x11),
            from: Address::repeat_byte(0xaa),
            to: Address::repeat_byte(0x55),
            value: U256::ZERO,
            input: Bytes::from_static(&[0x08, 0xc1, 0x28, 0x4c, 0, 0, 0, 0]),
        };
        let mut row = TapeRow::miss(
            &feed,
            &crate::roster::Decision::Skip(crate::roster::SkipReason::KnownUnadapted),
        );
        row.unadapted_reason = Some(UnadaptedReason::CurveHopB1);
        let s = summarize(std::slice::from_ref(&row));
        assert_eq!(s.known_unadapted, 1);
        assert_eq!(s.unadapted_by_reason.get("curve_hop_b1").copied(), Some(1));
        let printed = format_census(&s);
        assert!(printed.contains("unadapted curve_hop_b1=1"), "{printed}");
        let j = tape_json(&row);
        assert_eq!(j["unadapted_reason"], "curve_hop_b1");
        assert_eq!(j["selector"], "0x08c1284c");
        assert!(j["patched_skip"].is_null());
        row.patched_skip = Some("not_a_buy");
        assert_eq!(tape_json(&row)["patched_skip"], "not_a_buy");
    }

    #[test]
    fn load_roster_reads_size_by_asset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roster.json");
        fs::write(
            &path,
            r#"[{
                "address":"0x00000000000000000000000000000000000000aa",
                "min_leader_wei":"5",
                "size_by_asset":{
                    "0x0000000000000000000000000000000000000000":"100",
                    "0x0Bd7D308f8E1639FAb988df18A8011f41EAcAD73":"200",
                    "0x5fc5360D0400a0Fd4f2af552ADD042D716F1d168":"300"
                }
            }]"#,
        )
        .unwrap();
        let roster = load_roster(Some(&path)).unwrap();
        let leader: Address = "0x00000000000000000000000000000000000000aa"
            .parse()
            .unwrap();
        let cfg = roster.get(leader).unwrap();
        assert_eq!(cfg.min_leader_wei, U256::from(5));
        assert_eq!(
            cfg.size_by_asset.get(&Address::ZERO).copied(),
            Some(U256::from(100))
        );
        assert_eq!(
            cfg.size_by_asset.get(&crate::types::WETH).copied(),
            Some(U256::from(200))
        );
        assert_eq!(
            cfg.size_by_asset.get(&crate::types::USDG).copied(),
            Some(U256::from(300))
        );
        assert_eq!(cfg.exit_mode, crate::types::ExitMode::Timer);
        assert_eq!(cfg.hold_secs, 24);
        assert!(!cfg.match_leader);
        assert!(cfg.match_cap_by_asset.is_empty());
    }

    #[test]
    fn load_roster_reads_match_leader_and_caps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roster.json");
        fs::write(
            &path,
            r#"[{
                "address":"0x00000000000000000000000000000000000000aa",
                "match_leader":true,
                "match_cap_by_asset":{
                    "0x5fc5360D0400a0Fd4f2af552ADD042D716F1d168":"200000000"
                }
            }]"#,
        )
        .unwrap();
        let roster = load_roster(Some(&path)).unwrap();
        let leader: Address = "0x00000000000000000000000000000000000000aa"
            .parse()
            .unwrap();
        let cfg = roster.get(leader).unwrap();
        assert!(cfg.match_leader);
        assert_eq!(
            cfg.match_cap_by_asset.get(&crate::types::USDG).copied(),
            Some(U256::from(200_000_000u64))
        );
    }

    #[test]
    fn load_roster_reads_hold() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roster.json");
        fs::write(
            &path,
            r#"[{"address":"0x00000000000000000000000000000000000000aa","hold":12}]"#,
        )
        .unwrap();
        let roster = load_roster(Some(&path)).unwrap();
        let leader: Address = "0x00000000000000000000000000000000000000aa"
            .parse()
            .unwrap();
        assert_eq!(roster.get(leader).unwrap().hold_secs, 12);
    }

    #[test]
    fn load_roster_reads_exit_mode_and_reentries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roster.json");
        fs::write(
            &path,
            r#"[{"address":"0x00000000000000000000000000000000000000aa","exit_mode":"mirror_proportion","reentries":true}]"#,
        )
        .unwrap();
        let roster = load_roster(Some(&path)).unwrap();
        let leader: Address = "0x00000000000000000000000000000000000000aa"
            .parse()
            .unwrap();
        let cfg = roster.get(leader).unwrap();
        assert_eq!(cfg.exit_mode, crate::types::ExitMode::MirrorProportion);
        assert!(cfg.reentries);
        assert!(cfg.mirrors_every_move());
    }

    #[test]
    fn load_roster_omits_max_adds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roster.json");
        fs::write(
            &path,
            r#"[{"address":"0x00000000000000000000000000000000000000aa","exit_mode":"mirror_proportion","reentries":true}]"#,
        )
        .unwrap();
        let roster = load_roster(Some(&path)).unwrap();
        let leader: Address = "0x00000000000000000000000000000000000000aa"
            .parse()
            .unwrap();
        assert_eq!(roster.get(leader).unwrap().max_adds, None);
    }

    #[test]
    fn load_roster_reads_max_adds_zero_and_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roster.json");
        fs::write(
            &path,
            r#"[{"address":"0x00000000000000000000000000000000000000aa","max_adds":0},{"address":"0x00000000000000000000000000000000000000bb","max_adds":1}]"#,
        )
        .unwrap();
        let roster = load_roster(Some(&path)).unwrap();
        let a: Address = "0x00000000000000000000000000000000000000aa"
            .parse()
            .unwrap();
        let b: Address = "0x00000000000000000000000000000000000000bb"
            .parse()
            .unwrap();
        assert_eq!(roster.get(a).unwrap().max_adds, Some(0));
        assert_eq!(roster.get(b).unwrap().max_adds, Some(1));
    }

    #[test]
    fn load_roster_reads_packed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roster.json");
        fs::write(
            &path,
            r#"[{"address":"0x00000000000000000000000000000000000000aa","exit_mode":"packed"}]"#,
        )
        .unwrap();
        let roster = load_roster(Some(&path)).unwrap();
        let leader: Address = "0x00000000000000000000000000000000000000aa"
            .parse()
            .unwrap();
        let cfg = roster.get(leader).unwrap();
        assert_eq!(cfg.exit_mode, crate::types::ExitMode::Packed);
    }

    #[test]
    fn load_roster_reads_mirror_or_timer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roster.json");
        fs::write(
            &path,
            r#"[{"address":"0x00000000000000000000000000000000000000aa","exit_mode":"mirror_or_timer","reentries":false,"hold":900}]"#,
        )
        .unwrap();
        let roster = load_roster(Some(&path)).unwrap();
        let leader: Address = "0x00000000000000000000000000000000000000aa"
            .parse()
            .unwrap();
        let cfg = roster.get(leader).unwrap();
        assert_eq!(cfg.exit_mode, crate::types::ExitMode::MirrorOrTimer);
        assert!(!cfg.reentries);
        assert!(!cfg.mirrors_every_move());
        assert_eq!(cfg.hold_secs, 900);
        assert_eq!(cfg.tp_bps, None);
        assert_eq!(cfg.sl_bps, None);
    }

    #[test]
    fn load_roster_reads_after_leader_sell_and_first_buy_wins() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roster.json");
        fs::write(
            &path,
            r#"[{"address":"0x917f1a999a6657c6d60365b2cfa8059dfb034aca","exit_mode":"mirror_or_timer","hold":900,"reentries":true,"first_buy_wins":false,"after_leader_sell":true,"match_leader":false,"size_by_asset":{"0x5fc5360d0400a0fd4f2af552add042d716f1d168":"1000000"}}]"#,
        )
        .unwrap();
        let roster = load_roster(Some(&path)).unwrap();
        let leader: Address = "0x917f1a999a6657c6d60365b2cfa8059dfb034aca"
            .parse()
            .unwrap();
        let cfg = roster.get(leader).unwrap();
        assert!(cfg.after_leader_sell);
        assert!(!cfg.first_buy_wins);
        assert_eq!(cfg.hold_secs, 900);
        assert_eq!(cfg.exit_mode, crate::types::ExitMode::MirrorOrTimer);
        assert!(cfg.reentries);
        assert!(cfg.mirrors_every_move());
        let usdg: Address = "0x5fc5360d0400a0fd4f2af552add042d716f1d168"
            .parse()
            .unwrap();
        assert_eq!(
            cfg.size_by_asset.get(&usdg).copied(),
            Some(U256::from(1_000_000u64))
        );

        let path2 = dir.path().join("roster2.json");
        fs::write(
            &path2,
            r#"[{"address":"0x2cb2a174e10c2e14b797f4d276053ac0693ca1b1","exit_mode":"mirror_or_timer","hold":60,"reentries":false}]"#,
        )
        .unwrap();
        let roster2 = load_roster(Some(&path2)).unwrap();
        let v2: Address = "0x2cb2a174e10c2e14b797f4d276053ac0693ca1b1"
            .parse()
            .unwrap();
        let cfg2 = roster2.get(v2).unwrap();
        assert!(cfg2.first_buy_wins);
        assert!(!cfg2.after_leader_sell);
        assert!(!cfg2.reentries);
        assert!(!cfg2.mirrors_every_move());
        assert_eq!(cfg2.hold_secs, 60);
    }

    #[test]
    fn load_roster_reads_lane_a_arms() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roster.json");
        fs::write(
            &path,
            r#"[{"address":"0x00000000000000000000000000000000000000aa","exit_mode":"mirror_or_timer","reentries":false,"hold":480,"tp_bps":3000,"sl_bps":5000}]"#,
        )
        .unwrap();
        let roster = load_roster(Some(&path)).unwrap();
        let leader: Address = "0x00000000000000000000000000000000000000aa"
            .parse()
            .unwrap();
        let cfg = roster.get(leader).unwrap();
        assert_eq!(cfg.exit_mode, crate::types::ExitMode::MirrorOrTimer);
        assert_eq!(cfg.hold_secs, 480);
        assert_eq!(cfg.tp_bps, Some(3000));
        assert_eq!(cfg.sl_bps, Some(5000));
        assert_eq!(cfg.sell_after_blocks, None);
    }

    #[test]
    fn load_roster_reads_proportion_tps_and_rejects_a_flat_ladder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roster.json");
        fs::write(
            &path,
            r#"[{"address":"0x00000000000000000000000000000000000000aa","exit_mode":"mirror_proportion","tps":[{"bps":5000,"sell_bps":2500},{"bps":10000,"sell_bps":2500}]}]"#,
        )
        .unwrap();
        let roster = load_roster(Some(&path)).unwrap();
        let leader: Address = "0x00000000000000000000000000000000000000aa"
            .parse()
            .unwrap();
        let cfg = roster.get(leader).unwrap();
        assert_eq!(cfg.tps.len(), 2);
        assert_eq!(cfg.tps[0].bps, 5000);
        assert_eq!(cfg.tps[1].sell_bps, 2500);
        let bad = dir.path().join("bad.json");
        fs::write(
            &bad,
            r#"[{"address":"0x00000000000000000000000000000000000000aa","exit_mode":"mirror_proportion","tps":[{"bps":5000,"sell_bps":2500},{"bps":5000,"sell_bps":2500}]}]"#,
        )
        .unwrap();
        let err = load_roster(Some(&bad)).unwrap_err().to_string();
        assert!(err.contains("must increase"), "{err}");
    }

    #[test]
    fn load_roster_reads_sell_after_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roster.json");
        fs::write(
            &path,
            r#"[{"address":"0x00000000000000000000000000000000000000aa","exit_mode":"packed","sell_after_blocks":2}]"#,
        )
        .unwrap();
        let roster = load_roster(Some(&path)).unwrap();
        let leader: Address = "0x00000000000000000000000000000000000000aa"
            .parse()
            .unwrap();
        let cfg = roster.get(leader).unwrap();
        assert_eq!(cfg.exit_mode, crate::types::ExitMode::Packed);
        assert_eq!(cfg.sell_after_blocks, Some(2));
        assert_eq!(cfg.tp_bps, None);
    }

    #[test]
    fn load_roster_rejects_tp_bps_on_packed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roster.json");
        fs::write(
            &path,
            r#"[{"address":"0x00000000000000000000000000000000000000aa","exit_mode":"packed","tp_bps":3000}]"#,
        )
        .unwrap();
        let err = load_roster(Some(&path)).unwrap_err().to_string();
        assert!(err.contains("tp_bps"), "{err}");
    }

    #[test]
    fn load_roster_rejects_sell_after_on_mirror_or_timer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roster.json");
        fs::write(
            &path,
            r#"[{"address":"0x00000000000000000000000000000000000000aa","exit_mode":"mirror_or_timer","sell_after_blocks":2}]"#,
        )
        .unwrap();
        let err = load_roster(Some(&path)).unwrap_err().to_string();
        assert!(err.contains("sell_after_blocks"), "{err}");
    }

    #[test]
    fn load_roster_absent_knobs_stay_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roster.json");
        fs::write(
            &path,
            r#"[{"address":"0x00000000000000000000000000000000000000aa","exit_mode":"packed"}]"#,
        )
        .unwrap();
        let roster = load_roster(Some(&path)).unwrap();
        let leader: Address = "0x00000000000000000000000000000000000000aa"
            .parse()
            .unwrap();
        let cfg = roster.get(leader).unwrap();
        assert_eq!(cfg.sell_after_blocks, None);
        assert_eq!(cfg.tp_bps, None);
        assert_eq!(cfg.sl_bps, None);
    }

    #[test]
    fn load_roster_ae9a_census_is_watch_only() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/roster_ae9a_census.json");
        let text = fs::read_to_string(&path).unwrap();
        let lower = text.to_ascii_lowercase();
        for needle in [
            "ae9a68bc", "c61573ae", "694f2e19", "bfa85c33", "3c565a04", "9094bb7e",
        ] {
            assert!(
                !lower.contains(needle),
                "census roster must not contain {needle}"
            );
        }
        let entries: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap();
        assert_eq!(entries.len(), 28);
        let roster = load_roster(Some(&path)).unwrap();
        for entry in &entries {
            let addr: Address = entry["address"].as_str().unwrap().parse().unwrap();
            let cfg = roster.get(addr).expect("loaded");
            assert!(
                cfg.size_by_asset.values().all(|v| v.is_zero()),
                "{addr:#x} must be size {{}}"
            );
            assert!(
                cfg.size_by_asset.is_empty(),
                "{addr:#x} size_by_asset empty"
            );
        }
        let a1: Address = "0x1c66ae54d5e4ee86980c90edbc55ddb29161b4ea"
            .parse()
            .unwrap();
        let cfg = roster.get(a1).unwrap();
        assert_eq!(cfg.exit_mode, crate::types::ExitMode::MirrorOrTimer);
        assert_eq!(cfg.tp_bps, Some(3000));
        assert_eq!(cfg.sl_bps, Some(5000));
        assert_eq!(cfg.hold_secs, 480);
        let b1: Address = "0x043edf03918cfb33b018c943cc7e40c6de98ec6a"
            .parse()
            .unwrap();
        assert_eq!(roster.get(b1).unwrap().sell_after_blocks, Some(2));
        let watch: Address = "0xb1000000096bd2f8ca9b6883182eccaf31e7c3fd"
            .parse()
            .unwrap();
        assert_eq!(roster.get(watch).unwrap().sell_after_blocks, None);
        let ab: Address = "0xab40710a6ca53874680cf5b68c384c5918a80515"
            .parse()
            .unwrap();
        let ab_cfg = roster.get(ab).unwrap();
        assert_eq!(ab_cfg.exit_mode, crate::types::ExitMode::MirrorOrTimer);
        assert_eq!(ab_cfg.tp_bps, None);
    }

    #[test]
    fn load_roster_rejects_unknown_exit_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roster.json");
        fs::write(
            &path,
            r#"[{"address":"0x00000000000000000000000000000000000000aa","exit_mode":"nonesuch"}]"#,
        )
        .unwrap();
        let err = load_roster(Some(&path)).unwrap_err().to_string();
        assert!(err.contains("unknown exit_mode"), "{err}");
    }

    #[test]
    fn load_roster_without_size_by_asset_stays_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roster.json");
        fs::write(
            &path,
            r#"[{"address":"0x00000000000000000000000000000000000000aa","min_leader_wei":"1"}]"#,
        )
        .unwrap();
        let roster = load_roster(Some(&path)).unwrap();
        let leader: Address = "0x00000000000000000000000000000000000000aa"
            .parse()
            .unwrap();
        let cfg = roster.get(leader).unwrap();
        assert!(cfg.size_by_asset.is_empty());
        assert_eq!(cfg.curve_slippage_bps, 3000);
    }

    #[test]
    fn load_roster_curve_slippage_defaults_3000() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roster.json");
        fs::write(
            &path,
            r#"[{"address":"0x00000000000000000000000000000000000000aa"}]"#,
        )
        .unwrap();
        let roster = load_roster(Some(&path)).unwrap();
        let leader: Address = "0x00000000000000000000000000000000000000aa"
            .parse()
            .unwrap();
        assert_eq!(roster.get(leader).unwrap().curve_slippage_bps, 3000);
    }

    #[test]
    fn load_roster_reads_curve_slippage_bps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roster.json");
        fs::write(
            &path,
            r#"[{
                "address":"0x00000000000000000000000000000000000000aa",
                "min_leader_wei":"5",
                "curve_slippage_bps":2000,
                "hold":12
            }]"#,
        )
        .unwrap();
        let roster = load_roster(Some(&path)).unwrap();
        let leader: Address = "0x00000000000000000000000000000000000000aa"
            .parse()
            .unwrap();
        let cfg = roster.get(leader).unwrap();
        assert_eq!(cfg.curve_slippage_bps, 2000);
        assert_eq!(cfg.min_leader_wei, U256::from(5));
        assert_eq!(cfg.hold_secs, 12);
    }

    #[test]
    fn load_roster_rejects_curve_slippage_over_9500() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roster.json");
        fs::write(
            &path,
            r#"[{"address":"0x00000000000000000000000000000000000000aa","curve_slippage_bps":9600}]"#,
        )
        .unwrap();
        let err = load_roster(Some(&path)).unwrap_err().to_string();
        assert!(err.contains("9600"), "{err}");
        assert!(
            err.contains("0x00000000000000000000000000000000000000aa"),
            "{err}"
        );
    }

    #[test]
    fn tape_json_emits_min_out_bps() {
        let mut row =
            TapeRow::from_trade(&gmgn_exact(1, vec![hop(2)]), "exact", &Decision::WouldFire);
        let none = tape_json(&row);
        assert!(none["min_out_bps"].is_null(), "{none}");
        row.min_out_bps = Some(3000);
        let some = tape_json(&row);
        assert_eq!(some["min_out_bps"], 3000);
    }

    #[test]
    fn census_counts_ur_and_hooked() {
        let mut a =
            TapeRow::from_trade(&gmgn_exact(1, vec![hop(2)]), "exact", &Decision::WouldFire);
        a.venue = Some(VenueId::Ur);
        a.hooked = true;
        a.unknown_cmd = 2;
        let mut b =
            TapeRow::from_trade(&gmgn_exact(1, vec![hop(1)]), "exact", &Decision::WouldFire);
        b.venue = Some(VenueId::Ur);
        b.tx_hash = a.tx_hash;
        let mut c =
            TapeRow::from_trade(&gmgn_exact(3, vec![hop(1)]), "exact", &Decision::WouldFire);
        c.venue = Some(VenueId::Ur);
        let s = summarize(&[a, b, c]);
        assert_eq!(s.ur, 3);
        assert_eq!(s.hooked, 1);
        assert_eq!(s.exact, 3);
        assert_eq!(
            s.ur_unknown_cmd, 1,
            "count of UR txs whose first row has unknown_cmd > 0, not the raw command sum"
        );
        assert_eq!(s.multi_trade_txs, 1);
        assert_eq!(s.trades_per_tx_max, 2);
        let text = format_census(&s);
        assert!(text.contains("ur=3"), "{text}");
        assert!(text.contains("hooked=1"), "{text}");
        assert!(
            text.contains("ur trades_per_tx_max=2 hooked=1 unknown_cmd=1"),
            "{text}"
        );
    }

    #[test]
    fn tape_json_has_ur_venue_and_new_fields() {
        let mut a =
            TapeRow::from_trade(&gmgn_exact(3, vec![hop(1)]), "exact", &Decision::WouldFire);
        a.venue = Some(VenueId::Ur);
        a.hooked = true;
        a.trade_index = Some(2);
        let v = tape_json(&a);
        assert_eq!(v["venue"], "ur");
        assert_eq!(v["hooked"], true);
        assert_eq!(v["trade_index"], 2);
    }

    #[test]
    fn default_venues_order_is_pinned() {
        let v = default_venues();
        let ids: Vec<VenueId> = v.as_slice().iter().map(|x| x.id()).collect();
        assert_eq!(
            ids,
            vec![
                VenueId::Vault,
                VenueId::Gmgn,
                VenueId::E492,
                VenueId::Pons,
                VenueId::Ur,
                VenueId::Axiom,
                VenueId::Instant,
                VenueId::X39,
                VenueId::Sigma,
                VenueId::Ff49,
                VenueId::V2Router,
                VenueId::Misc
            ]
        );
    }
}
