use alloy::primitives::{address, Address, Bytes, B256, U256};
use serde::{Deserialize, Serialize};
use std::time::Instant;

pub const WETH: Address = address!("0Bd7D308f8E1639FAb988df18A8011f41EAcAD73");
pub const USDG: Address = address!("5fc5360D0400a0Fd4f2af552ADD042D716F1d168");
pub const POOL_MANAGER: Address = address!("8366a39CC670B4001A1121B8F6A443A643e40951");
pub const PONS_MEME_HOOK: Address = address!("e5e702641ea86f4ae6cc3cdaed2b886f976be044");
pub const VAULT_917F: Address = address!("917f1a999a6657c6d60365b2cfa8059dfb034aca");
pub const VAULT_2CB2: Address = address!("2cb2a174e10c2e14b797f4d276053ac0693ca1b1");

/// Robinhood stock tokens. Copied from `research/dune/dune_2cb2_vault_book.sql`.
/// Never a `trade.token`. Do not truncate.
pub const STOCK_QUOTES: [Address; 39] = [
    address!("d0601ce157db5bdc3162bbac2a2c8af5320d9eec"), // NVDA
    address!("4a0e65a3eccec6dbe60ae065f2e7bb85fae35eea"), // SPCX
    address!("af3d76f1834a1d425780943c99ea8a608f8a93f9"), // AAPL
    address!("2e0847e8910a9732eb3fb1bb4b70a580adad4fe3"), // GOOGL
    address!("117cc2133c37b721f49de2a7a74833232b3b4c0c"), // SPY
    address!("c9a981fee1f9dec688bb123ccdecc63d0debfc4e"), // GLD
    address!("1b0e319c6a659f002271b69db8a7df2f911c153e"), // GME
    address!("92fd66527192e3e61d4ddd13322aa222de86f9b5"), // SGOV
    address!("4ea005168d7f09a7a0ba9d1def21a479950e44c2"), // COST
    address!("1d11f0496982706c5e14a514d4e79f2e6bde4516"), // DJT
    address!("411efb0e7f985935daec3d4c3ebaea0d0ad7d89f"), // SLV
    address!("d5f3879160bc7c32ebb4dc785f8a4f505888de68"), // QQQ
    address!("e93237c50d904957cf27e7b1133b510c669c2e74"), // MSFT
    address!("05a3d1cd21d0c88145e82600e62e7e496e0f222b"), // AMC
    address!("c0d6457c16cc70d6790dd43521c899c87ce02f35"), // META
    address!("a30fa36db767ad9ed3f7a60fc79526fb4d56d344"), // USO
    address!("12f190a9f9d7d37a250758b26824b97ce941bf54"), // AMZN
    address!("322f0929c4625ed5bad873c95208d54e1c003b2d"), // TSLA
    address!("4e62068525ab11fe768e29dfd00ef909b9803016"), // LULU
    address!("980dcf6766fa79f5cf0c4aadb3ab477ff15a9619"), // IBM
    address!("ccee82fe024c36fa15e1005ede3e9e4787e23d09"), // HIMS
    address!("e0444ef8bf4ed74f74fd73686e2ddf4c1c5591e8"), // NFLX
    address!("116f00968269b7bfbad4109ce591d6e74c0601d4"), // NET
    address!("ec262a75e413fafd0df80480274532c79d42da09"), // MSTR
    address!("05b37fb53a299a1b874a619e1c4c404d52c36f4c"), // RDDT
    address!("f53f66751b1eff985311b693531e3290f600c410"), // SHOP
    address!("ad25ac6c84d497db898fa1e8387bf6af3532a1c4"), // BABA
    address!("df0992e440dd0be65bd8439b609d6d4366bf1cb5"), // CRCL
    address!("5e81213613b6b86eab4c6c50d718d34359459786"), // TTWO
    address!("b1bf26c1d20ff267a4f93550d1e0d06ac40a114b"), // RIVN
    address!("f0c4bf4c582cb3836e98394b1d4e7b7281101be8"), // RBLX
    address!("822cc93ffd030293e9842c30bbd678f530701867"), // BE
    address!("86923f96303d656e4aa86d9d42d1e57ad2023fdc"), // AMD
    address!("ff080c8ce2e5feadaca0da81314ae59d232d4afd"), // MU
    address!("c72b96e0e48ecd4dc75e1e45396e26300bc39681"), // INTC
    address!("6330d8c3178a418788df01a47479c0ce7ccf450b"), // COIN
    address!("b90a19ff0af67f7779aff50a882a9cff42446400"), // SNDK
    address!("894e1ec2d74ffe5aef8dc8a9e84686accb964f2a"), // PLTR
    address!("941ae714ec6d8130c7b75d67160ca08f1e7d11dd"), // DELL
];

pub fn is_funding_asset(addr: Address) -> bool {
    addr.is_zero() || addr == WETH || addr == USDG
}

pub fn is_quote(addr: Address) -> bool {
    is_funding_asset(addr) || STOCK_QUOTES.contains(&addr)
}

/// Reject min_out-class and other low-entropy 20-byte words. A belt, not a resolve.
pub fn plausible_meme(addr: Address) -> bool {
    if is_quote(addr) {
        return false;
    }
    let b = addr.as_slice();
    if b[..6].iter().all(|x| *x == 0) {
        return false;
    }
    b.iter().filter(|x| **x != 0).count() >= 8
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodeSkip {
    NotUniswap,
    NotDirect,
    EmptyRoute,
    BadCommandType,
    BrokenPath,
    NotFundingAsset,
    PartialRoute,
    BadPoolManager,
    ImplausibleMeme,
    /// A kind-3 (Pons bonding-curve) hop while the deployed swapper lacks kind 3
    /// (`encode::swapper_caps().pons_curve == false`). Never fired.
    CurveUnsupported,
    /// Row size is at least the armed ff49 clip. The buy would match or exceed their float.
    AtClip,
}

/// Why a claimed tx is `Skip(KnownUnadapted)` instead of a fire. Stamped on the
/// tape row so the census can tell "correctly not fired" from "missed".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnadaptedReason {
    /// Route has a Pons-curve hop; the deployed swapper has no curve hop kind (B2 adds it).
    CurveHopB1,
    /// An inline V2/V3 pool matches no known factory's CREATE2. Taped with the pool.
    NoFactoryMatch,
    /// Calldata did not parse (header byte, opcode, operand range, leftover) or is
    /// internally inconsistent (e.g. header amount != msg.value).
    UnknownOp,
    /// The route's end token disagrees with the calldata's declared token, or the
    /// funding side of the route is not a funding asset.
    TokenMismatch,
    /// A create/launch with no pool to trade on.
    LaunchWithoutPool,
    /// Decoder found the token but calldata carries no pool identity to verify.
    NoPoolInCalldata,
    /// Route goes through a venue the swapper cannot execute (Flap `0x26605f…`,
    /// Sigma module 0x19, Virtuals `0xd4cc…`, curve `0x46ad…`).
    ForeignVenue,
    /// The arm claims the selector but its ABI is not yet pinned by trace
    /// (misc arms during B1; Sigma `0x08`/`0x09` limit variants).
    Unpinned,
    /// Vault tokenA is a funding asset or Robinhood stock. Never Exact.
    QuoteToken,
}

impl UnadaptedReason {
    pub fn label(self) -> &'static str {
        match self {
            Self::CurveHopB1 => "curve_hop_b1",
            Self::NoFactoryMatch => "no_factory_match",
            Self::UnknownOp => "unknown_op",
            Self::TokenMismatch => "token_mismatch",
            Self::LaunchWithoutPool => "launch_without_pool",
            Self::NoPoolInCalldata => "no_pool_in_calldata",
            Self::ForeignVenue => "foreign_venue",
            Self::Unpinned => "unpinned",
            Self::QuoteToken => "quote_token",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct EncodeCtx {
    pub swapper: Address,
    pub recipient: Address,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VenueId {
    Vault,
    Gmgn,
    Pons,
    E492,
    Ur,
    Axiom,
    Instant,
    X39,
    Sigma,
    Ff49,
    Misc,
    V2Router,
    Patched,
}

/// One take-profit rung. `bps` is profit versus cost (5000 = +50%).
/// `sell_bps` is the share of the original bag (2500 = 25%).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TpRung {
    pub bps: u32,
    pub sell_bps: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitMode {
    #[default]
    Timer,
    MirrorSell,
    MirrorProportion,
    Packed,
    MirrorOrTimer,
}

impl ExitMode {
    pub fn ignores_leader_sells(self) -> bool {
        matches!(self, ExitMode::Timer)
    }

    pub fn uses_timer_heap(self) -> bool {
        matches!(self, ExitMode::Timer | ExitMode::MirrorOrTimer)
    }

    pub fn gives_up_fill_on_clock(self) -> bool {
        matches!(self, ExitMode::Timer)
    }
}

#[derive(Debug, Clone)]
pub struct FeedTx {
    pub tx_hash: B256,
    pub from: Address,
    pub to: Address,
    pub value: U256,
    pub input: Bytes,
}

impl FeedTx {
    pub fn selector(&self) -> [u8; 4] {
        let mut s = [0u8; 4];
        if self.input.len() >= 4 {
            s.copy_from_slice(&self.input[..4]);
        }
        s
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MinOutBasis {
    Implied,
    AbsoluteFloor,
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hop {
    pub command_type: u8,
    pub token_in: Address,
    pub token_out: Address,
    pub fee: u32,
    pub tick_spacing: i32,
    pub hooks: Address,
    pub payer: Address,
    pub pool_manager: Address,
    pub execute_in_phase2: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Route {
    Uniswap(Vec<Hop>),
    Direct {
        to: Address,
        selector: [u8; 4],
    },
    Passthrough {
        to: Address,
        selector: [u8; 4],
        candidates: Vec<Address>,
    },
}

pub fn pinned_meme(hops: &[Hop], is_sell: bool) -> Address {
    if is_sell {
        hops.first().map(|h| h.token_in).unwrap_or(Address::ZERO)
    } else {
        hops.last().map(|h| h.token_out).unwrap_or(Address::ZERO)
    }
}

#[derive(Debug, Clone)]
pub struct LeaderTrade {
    pub tx_hash: B256,
    pub leader: Address,
    pub venue: VenueId,
    pub token: Address,
    pub amount_in: U256,
    pub amount_out_min: U256,
    pub route: Route,
    pub min_out_basis: MinOutBasis,
    pub is_sell: bool,
    /// UR decoder: unknown commands in this tx. Set on the first trade only.
    /// `LeaderTrade` is not persisted; `Position` is what book.json stores.
    pub unknown_cmd: u32,
}

impl LeaderTrade {
    /// A hop that settles on a bonding curve. Every buy ahead of us moves it
    /// against us, so the Implied band must assume we are not first.
    pub fn is_curve_route(&self) -> bool {
        matches!(
            self.route,
            Route::Uniswap(ref h) if h.iter().any(|x| x.command_type == 3)
        ) || self.venue == VenueId::Pons
    }

    /// Mint is known. False for `token == 0` and for a provisional
    /// unindexed Pons stamp (`token == Direct.to`).
    pub fn mint_known(&self) -> bool {
        !self.token.is_zero() && !matches!(self.route, Route::Direct { to, .. } if to == self.token)
    }
}

#[derive(Debug, Clone)]
pub enum Decoded {
    Exact(LeaderTrade),
    Partial(LeaderTrade),
    None,
}

#[derive(Debug, Clone)]
pub struct Call {
    pub to: Address,
    pub value: U256,
    pub calldata: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fraction {
    pub num: U256,
    pub den: U256,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Position {
    pub token: Address,
    pub amount: U256,
    pub funding_asset: Address,
    pub route: Route, // entry route; Phase 2 sell reverses it
    pub venue: VenueId,
    pub leader: Address,
    pub exit_mode: ExitMode,
    pub sold: U256,
    pub carry: U256,
    pub fill_known: bool,
    pub claimed: bool,
    pub pending: Option<Fraction>,
    pub wallet_index: usize,
    pub our_hash: Option<B256>,
    #[serde(default)]
    pub pending_fills: Vec<B256>,
    #[serde(default)]
    pub adds_landed: u32,
    #[serde(default)]
    pub pending_exit: Option<B256>,
    #[serde(default)]
    pub pending_exit_close: bool,
    #[serde(default)]
    pub rejected_max_fee_wei: u128,
    pub leader_block: Option<u64>,
    pub entry_delta: Option<i64>,
    pub hold_secs: u64,
    pub exit_min_out: U256,
    /// Every hash we posted for this row whose chain outcome is not yet known.
    /// The book moves only when one of these settles: a receipt, or the EOA's
    /// mined nonce passing the tx nonce (the sequencer dropped it). No clock.
    #[serde(default)]
    pub outstanding: Vec<Outstanding>,
    /// Consecutive exit reverts / drops. Reset on a landed exit. Bounds the
    /// market re-fire so a persistent revert cannot burn gas forever.
    #[serde(default)]
    pub exit_reverts: u32,
    /// Highest block of any receipt applied to this row. A balance read is
    /// evidence about the row only at or after this height.
    #[serde(default)]
    pub settled_block: Option<u64>,
    #[serde(skip)]
    pub broadcast_at: Option<Instant>,
    #[serde(skip)]
    pub seen_at: Option<Instant>,
    /// Funding wei spent on the landed buy. Serde default 0 for old book.json.
    #[serde(default)]
    pub cost: U256,
    #[serde(default)]
    pub tp_bps: Option<u32>,
    #[serde(default)]
    pub sl_bps: Option<u32>,
    #[serde(default)]
    pub sell_after_blocks: Option<u8>,
    /// Signed packed sell held until `leader_block + sell_after_blocks`.
    #[serde(default)]
    pub delayed_sell: Option<Vec<u8>>,
    #[serde(default)]
    pub mark_disarmed: bool,
    /// Proportion ladder, copied from the leader at the buy. Empty = off.
    #[serde(default)]
    pub tps: Vec<TpRung>,
    /// Next rung index. Advances only when that rung's sell lands.
    #[serde(default)]
    pub tp_done: u32,
    /// The in-flight exit is a take-profit rung, not a leader sell.
    #[serde(default)]
    pub pending_tp: bool,
}

/// What a posted hash was for. Decides which book move its receipt makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutKind {
    Entry,
    Add,
    Exit { amount: U256, close: bool },
}

/// A posted transaction the chain has not yet decided. `nonce` is the signed
/// nonce, so `latest_nonce > nonce` with no receipt is proof it will never land.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outstanding {
    pub hash: B256,
    pub nonce: u64,
    pub kind: OutKind,
    pub since_secs: u64,
}

impl Position {
    pub fn fills_pending(&self) -> bool {
        !self.pending_fills.is_empty()
    }

    pub fn note_add_landed(&mut self) {
        self.adds_landed = self.adds_landed.saturating_add(1);
    }

    pub fn should_drop_on_exit(&self, exhausted: bool) -> bool {
        exhausted && self.pending_fills.is_empty()
    }

    /// Record a hash the chain still owes us an answer for. Idempotent per hash.
    pub fn note_outstanding(&mut self, hash: B256, nonce: u64, kind: OutKind, since_secs: u64) {
        if self.outstanding.iter().any(|o| o.hash == hash) {
            return;
        }
        self.outstanding.push(Outstanding {
            hash,
            nonce,
            kind,
            since_secs,
        });
    }

    /// The chain answered for `hash`. Returns what it was for.
    pub fn settle_outstanding(&mut self, hash: B256) -> Option<Outstanding> {
        let i = self.outstanding.iter().position(|o| o.hash == hash)?;
        Some(self.outstanding.remove(i))
    }

    pub fn outstanding_for(&self, hash: B256) -> Option<&Outstanding> {
        self.outstanding.iter().find(|o| o.hash == hash)
    }

    /// A receipt at `block` was applied to this row. Never moves backwards.
    pub fn note_settled(&mut self, block: Option<u64>) {
        if let Some(b) = block {
            self.settled_block = Some(self.settled_block.map_or(b, |s| s.max(b)));
        }
    }

    pub fn same_bag(&self, token: Address) -> bool {
        if token.is_zero() {
            return false;
        }
        self.token == token || matches!(self.route, Route::Direct { to, .. } if to == token)
    }

    pub fn needs_mint_discover(&self) -> bool {
        self.token.is_zero() || matches!(self.route, Route::Direct { to, .. } if to == self.token)
    }
}

/// "The swapper executes this hop kind" — the tape's `phase2_ok` / a hop's
/// `execute_in_phase2`. One source of truth: `encode::fireable_command_type`, which
/// is cross-checked against `map_hop` for every value, so a kind the encoder refuses
/// (gmgn 27: `payer` = curve, no meme/quote orientation) is never tagged executable.
/// Kind 3 is executable only under `encode::caps().pons_curve`.
pub fn phase2_execute(command_type: u8) -> bool {
    crate::encode::fireable_command_type(command_type)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::{address, Address};

    #[test]
    fn phase2_execute_is_0_1_2_12_and_3_only_under_caps_never_4_20_27() {
        use crate::encode::{with_caps, SwapperCaps};
        with_caps(SwapperCaps::default(), || {
            assert!(phase2_execute(0));
            assert!(phase2_execute(1));
            assert!(phase2_execute(2));
            assert!(phase2_execute(12));
            assert!(!phase2_execute(3), "kind 3 needs the swapper to have it");
            assert!(!phase2_execute(4));
            assert!(!phase2_execute(20));
            assert!(!phase2_execute(27), "gmgn ct 27 is not mapped by map_hop");
        });
        with_caps(
            SwapperCaps {
                pons_curve: true,
                resolve: false,
            },
            || {
                assert!(phase2_execute(3));
                assert!(!phase2_execute(27), "caps widen kind 3 only");
            },
        );
    }

    fn hop(command_type: u8) -> Hop {
        Hop {
            command_type,
            token_in: Address::ZERO,
            token_out: Address::repeat_byte(0xbb),
            fee: 3000,
            tick_spacing: 60,
            hooks: Address::ZERO,
            payer: Address::ZERO,
            pool_manager: Address::ZERO,
            execute_in_phase2: true,
        }
    }

    fn trade(venue: VenueId, route: Route) -> LeaderTrade {
        LeaderTrade {
            tx_hash: B256::repeat_byte(0x01),
            leader: Address::repeat_byte(0xaa),
            venue,
            token: Address::repeat_byte(0xbb),
            amount_in: U256::from(1),
            amount_out_min: U256::from(1),
            route,
            min_out_basis: MinOutBasis::Implied,
            is_sell: false,
            unknown_cmd: 0,
        }
    }

    #[test]
    fn is_curve_route_kind3_mixed_pons_not_v3_or_e492() {
        assert!(trade(VenueId::X39, Route::Uniswap(vec![hop(3)])).is_curve_route());
        assert!(!trade(VenueId::X39, Route::Uniswap(vec![hop(1)])).is_curve_route());
        assert!(!trade(VenueId::X39, Route::Uniswap(vec![hop(2)])).is_curve_route());
        assert!(trade(VenueId::X39, Route::Uniswap(vec![hop(1), hop(3)])).is_curve_route());
        assert!(trade(
            VenueId::Pons,
            Route::Direct {
                to: Address::repeat_byte(0x04),
                selector: [0; 4],
            }
        )
        .is_curve_route());
        assert!(!trade(
            VenueId::E492,
            Route::Direct {
                to: Address::repeat_byte(0x04),
                selector: [0; 4],
            }
        )
        .is_curve_route());
        assert!(!trade(VenueId::E492, Route::Uniswap(vec![hop(1)])).is_curve_route());
    }

    #[test]
    fn mint_known_false_when_token_is_direct_to() {
        let curve = Address::repeat_byte(0x42);
        let mut t = trade(
            VenueId::Pons,
            Route::Direct {
                to: curve,
                selector: [0x59, 0xa8, 0x7b, 0xc1],
            },
        );
        t.token = curve;
        assert!(!t.mint_known());
        t.token = Address::repeat_byte(0x43);
        assert!(t.mint_known());
        t.token = Address::ZERO;
        assert!(!t.mint_known());
    }

    #[test]
    fn needs_mint_discover_provisional_curve() {
        let curve = Address::repeat_byte(0x42);
        let mint = Address::repeat_byte(0x43);
        let mut p = Position {
            token: curve,
            amount: U256::from(1),
            funding_asset: Address::ZERO,
            route: Route::Direct {
                to: curve,
                selector: [0x59, 0xa8, 0x7b, 0xc1],
            },
            venue: VenueId::Pons,
            leader: Address::repeat_byte(0xaa),
            exit_mode: ExitMode::Timer,
            sold: U256::ZERO,
            carry: U256::ZERO,
            fill_known: false,
            claimed: false,
            pending: None,
            wallet_index: 0,
            our_hash: None,
            pending_fills: Vec::new(),
            adds_landed: 0,
            pending_exit: None,
            pending_exit_close: false,
            rejected_max_fee_wei: 0,
            leader_block: None,
            entry_delta: None,
            hold_secs: 24,
            exit_min_out: U256::from(1),
            outstanding: Vec::new(),
            exit_reverts: 0,
            settled_block: None,
            broadcast_at: None,
            seen_at: None,
            cost: U256::ZERO,
            tp_bps: None,
            sl_bps: None,
            sell_after_blocks: None,
            delayed_sell: None,
            mark_disarmed: false,
            tps: Vec::new(),
            tp_done: 0,
            pending_tp: false,
        };
        assert!(p.needs_mint_discover());
        assert!(p.same_bag(curve));
        p.token = mint;
        assert!(!p.needs_mint_discover());
        assert!(p.same_bag(curve));
        assert!(p.same_bag(mint));
        p.token = Address::ZERO;
        assert!(p.needs_mint_discover());
        assert!(!p.same_bag(Address::ZERO));
    }

    #[test]
    fn e492_direct_is_not_curve_route() {
        assert!(!trade(
            VenueId::E492,
            Route::Direct {
                to: Address::repeat_byte(0x04),
                selector: [0; 4],
            }
        )
        .is_curve_route());
    }

    #[test]
    fn is_curve_route_uses_matches_not_exhaustive_route() {
        let src = include_str!("types.rs");
        let body = src.split("fn is_curve_route").nth(1).expect("fn");
        let body = body.split("#[cfg(test)]").next().unwrap_or(body);
        assert!(body.contains("matches!"), "{body}");
        assert!(body.contains("VenueId::Pons"), "{body}");
        assert!(!body.contains("match self.route"), "{body}");
    }

    #[test]
    fn exit_mode_helpers_split_clock_and_sell() {
        use super::ExitMode::*;
        assert!(Timer.ignores_leader_sells());
        assert!(!MirrorSell.ignores_leader_sells());
        assert!(!MirrorProportion.ignores_leader_sells());
        assert!(!Packed.ignores_leader_sells());
        assert!(!MirrorOrTimer.ignores_leader_sells());
        assert!(Timer.uses_timer_heap());
        assert!(MirrorOrTimer.uses_timer_heap());
        assert!(!MirrorSell.uses_timer_heap());
        assert!(!MirrorProportion.uses_timer_heap());
        assert!(!Packed.uses_timer_heap());
        assert!(Timer.gives_up_fill_on_clock());
        assert!(!MirrorOrTimer.gives_up_fill_on_clock());
        assert!(!MirrorSell.gives_up_fill_on_clock());
        assert!(!Packed.gives_up_fill_on_clock());
    }

    #[test]
    fn hop_is_token_in_token_out_not_a_pool_key() {
        let hop = Hop {
            command_type: 2,
            token_in: address!("cccccccccccccccccccccccccccccccccccccccc"),
            token_out: address!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            fee: 0x800000,
            tick_spacing: 8,
            hooks: Address::ZERO,
            payer: Address::ZERO,
            pool_manager: address!("8366a39cc670b4001a1121b8f6a443a643e40951"),
            execute_in_phase2: true,
        };
        assert!(hop.token_in > hop.token_out); // unsorted on purpose
    }

    #[test]
    fn position_snapshots_exit_mode_and_starts_unclaimed() {
        let p = Position {
            token: Address::repeat_byte(0x11),
            amount: U256::from(100),
            funding_asset: USDG,
            route: Route::Direct {
                to: Address::repeat_byte(0x04),
                selector: [0; 4],
            },
            venue: VenueId::E492,
            leader: Address::repeat_byte(0xaa),
            exit_mode: ExitMode::MirrorProportion,
            sold: U256::ZERO,
            carry: U256::ZERO,
            fill_known: false,
            claimed: false,
            pending: None,
            wallet_index: 0,
            our_hash: None,
            pending_fills: Vec::new(),
            adds_landed: 0,
            pending_exit: None,
            pending_exit_close: false,
            rejected_max_fee_wei: 0,
            leader_block: None,
            entry_delta: None,
            hold_secs: 24,
            exit_min_out: U256::from(1),
            outstanding: Vec::new(),
            exit_reverts: 0,
            settled_block: None,
            broadcast_at: None,
            seen_at: None,
            cost: U256::ZERO,
            tp_bps: None,
            sl_bps: None,
            sell_after_blocks: None,
            delayed_sell: None,
            mark_disarmed: false,
            tps: Vec::new(),
            tp_done: 0,
            pending_tp: false,
        };
        assert_eq!(p.exit_mode, ExitMode::MirrorProportion);
        assert!(!p.claimed);
        assert!(!p.fill_known);
    }

    #[test]
    fn should_drop_on_exit_requires_empty_pending_fills() {
        let mut p = Position {
            token: Address::repeat_byte(0x11),
            amount: U256::from(100),
            funding_asset: USDG,
            route: Route::Direct {
                to: Address::repeat_byte(0x04),
                selector: [0; 4],
            },
            venue: VenueId::E492,
            leader: Address::repeat_byte(0xaa),
            exit_mode: ExitMode::MirrorProportion,
            sold: U256::ZERO,
            carry: U256::ZERO,
            fill_known: true,
            claimed: false,
            pending: None,
            wallet_index: 0,
            our_hash: None,
            pending_fills: Vec::new(),
            adds_landed: 0,
            pending_exit: None,
            pending_exit_close: false,
            rejected_max_fee_wei: 0,
            leader_block: None,
            entry_delta: None,
            hold_secs: 24,
            exit_min_out: U256::from(1),
            outstanding: Vec::new(),
            exit_reverts: 0,
            settled_block: None,
            broadcast_at: None,
            seen_at: None,
            cost: U256::ZERO,
            tp_bps: None,
            sl_bps: None,
            sell_after_blocks: None,
            delayed_sell: None,
            mark_disarmed: false,
            tps: Vec::new(),
            tp_done: 0,
            pending_tp: false,
        };
        assert!(p.should_drop_on_exit(true));
        p.pending_fills.push(B256::repeat_byte(0xcd));
        assert!(!p.should_drop_on_exit(true));
        assert!(!p.should_drop_on_exit(false));
    }

    #[test]
    fn unadapted_reason_labels_are_snake_case_and_unique() {
        let all = [
            UnadaptedReason::CurveHopB1,
            UnadaptedReason::NoFactoryMatch,
            UnadaptedReason::UnknownOp,
            UnadaptedReason::TokenMismatch,
            UnadaptedReason::LaunchWithoutPool,
            UnadaptedReason::NoPoolInCalldata,
            UnadaptedReason::ForeignVenue,
            UnadaptedReason::Unpinned,
            UnadaptedReason::QuoteToken,
        ];
        let mut seen = std::collections::BTreeSet::new();
        for r in all {
            let l = r.label();
            assert!(
                l.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
                "{l}"
            );
            assert!(seen.insert(l), "duplicate label {l}");
            assert_eq!(serde_json::to_string(&r).unwrap(), format!("\"{l}\""));
        }
    }

    #[test]
    fn nvda_is_not_a_plausible_meme() {
        let nvda = address!("d0601ce157db5bdc3162bbac2a2c8af5320d9eec");
        assert!(is_quote(nvda));
        assert!(!plausible_meme(nvda));
        assert!(plausible_meme(address!(
            "8a3DB67eF14e58d2A7c1c2f609f14c8C184705bB"
        )));
    }

    #[test]
    fn venue_id_vault_serde_is_vault() {
        assert_eq!(serde_json::to_string(&VenueId::Vault).unwrap(), "\"vault\"");
    }
}
