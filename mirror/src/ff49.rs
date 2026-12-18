use crate::encode::{encode_uniswap_buy, encode_uniswap_sell};
use crate::index::{Ff49Arm, WarmIndex};
use crate::types::{
    Call, Decoded, EncodeCtx, EncodeSkip, FeedTx, Hop, LeaderTrade, MinOutBasis, Position, Route,
    VenueId, POOL_MANAGER,
};
use crate::venue::Venue;
use alloy::primitives::{address, keccak256, Address, U256};

pub const SIGNER: Address = address!("ff497e5bffcbff27b659ea33874a871fd7a0ff9b");
pub const OWNER: Address = address!("8406af8f9f3b8cda7c20796596149e97f589619b");
pub const EXEC: Address = address!("75119b089106a0a6e7d2dae9e23f8cc35df49710");
pub const HOOK: Address = address!("e5e702641ea86f4ae6cc3cdaed2b886f976be044");
pub const FIRE: [u8; 4] = [0xbd, 0xa5, 0xd1, 0xdf];
const STOP: [u8; 4] = [0x6d, 0xe3, 0xab, 0x03];
const STOP_ARG: u32 = 9900;
const ARM_FUNDED: [u8; 4] = [0x79, 0xa4, 0x00, 0x49];
const ARM_DRY: [u8; 4] = [0x57, 0x87, 0xf5, 0x96];
pub const MIN_CLIP: U256 = U256::from_limbs([10_000_000_000_000_000, 0, 0, 0]);

pub struct Ff49Venue;

fn low_u32(word: U256) -> u32 {
    let le = word.to_le_bytes::<32>();
    u32::from_le_bytes([le[0], le[1], le[2], le[3]])
}

fn word_addr(input: &[u8], index: usize) -> Option<Address> {
    let start = 4 + index * 32;
    let word = input.get(start..start + 32)?;
    if word[..12].iter().any(|b| *b != 0) {
        return None;
    }
    Some(Address::from_slice(&word[12..]))
}

fn has_word(input: &[u8], word: &[u8; 32]) -> bool {
    input[4..].windows(32).any(|w| w == word)
}

/// `Some(token)` when this is an owner arm whose body names the hook and tick 200.
/// The armed id is not in this calldata.
pub fn arm_token(input: &[u8]) -> Option<Address> {
    if input.len() < 4 + 32 {
        return None;
    }
    let sel: [u8; 4] = input[..4].try_into().ok()?;
    if sel != ARM_FUNDED && sel != ARM_DRY {
        return None;
    }
    let token = word_addr(input, 0)?;
    if token.is_zero() || token == EXEC || token == POOL_MANAGER || token == HOOK {
        return None;
    }
    let mut hook_word = [0u8; 32];
    hook_word[12..].copy_from_slice(HOOK.as_slice());
    let mut tick = [0u8; 32];
    tick[31] = 0xc8;
    if !has_word(input, &hook_word) || !has_word(input, &tick) {
        return None;
    }
    Some(token)
}

pub fn note_boot(idx: &mut WarmIndex, token: Address, clip: U256, slot15: U256, balance: U256) {
    if token.is_zero() || clip < MIN_CLIP {
        idx.clear_ff49();
        return;
    }
    idx.set_ff49(Ff49Arm {
        token,
        id: low_u32(slot15),
        clip,
        holding: !balance.is_zero(),
    });
}

/// Caller has already checked `arm_token` and that `calldata_token == slot2`.
pub fn note_arm(
    idx: &mut WarmIndex,
    calldata_token: Address,
    slot2: Address,
    slot7: U256,
    slot15: U256,
) {
    if calldata_token != slot2 {
        return;
    }
    if slot7 < MIN_CLIP {
        idx.clear_ff49();
        return;
    }
    let holding = idx
        .ff49()
        .filter(|arm| arm.token == slot2)
        .map(|arm| arm.holding)
        .unwrap_or(false);
    idx.set_ff49(Ff49Arm {
        token: slot2,
        id: low_u32(slot15),
        clip: slot7,
        holding,
    });
}

#[derive(Clone, Copy, Debug)]
pub struct BootWords {
    pub slot2: Address,
    pub slot7: U256,
    pub slot15: U256,
    pub balance: U256,
}

pub fn parse_boot_body(body: &str) -> Option<BootWords> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let arr = v.as_array()?;
    if arr.len() != 4 {
        return None;
    }
    let word = |i: usize| -> Option<U256> {
        let hex = arr[i].get("result")?.as_str()?;
        U256::from_str_radix(hex.trim_start_matches("0x"), 16).ok()
    };
    let slot2_word = word(0)?;
    let mut addr = [0u8; 20];
    addr.copy_from_slice(&slot2_word.to_be_bytes::<32>()[12..]);
    Some(BootWords {
        slot2: Address::from(addr),
        slot7: word(1)?,
        slot15: word(2)?,
        balance: word(3)?,
    })
}

pub fn note_side(idx: &mut WarmIndex, is_sell: bool) {
    if let Some(mut arm) = idx.ff49() {
        arm.holding = !is_sell;
        idx.set_ff49(arm);
    }
}

pub fn pool_id(token: Address) -> alloy::primitives::B256 {
    let mut buf = [0u8; 160];
    buf[44..64].copy_from_slice(token.as_slice());
    buf[127] = 200;
    buf[140..160].copy_from_slice(HOOK.as_slice());
    keccak256(buf)
}

fn hop(token_in: Address, token_out: Address) -> Hop {
    Hop {
        command_type: 2,
        token_in,
        token_out,
        fee: 0,
        tick_spacing: 200,
        hooks: HOOK,
        payer: Address::ZERO,
        pool_manager: POOL_MANAGER,
        execute_in_phase2: false,
    }
}

fn stop_arg(tx: &FeedTx) -> Option<u32> {
    if tx.from != OWNER || tx.to != EXEC || tx.selector() != STOP || tx.input.len() != 36 {
        return None;
    }
    let arg = low_u32(U256::from_be_slice(&tx.input[4..36]));
    (arg == STOP_ARG).then_some(arg)
}

fn trade(tx: &FeedTx, token: Address, clip: U256, is_sell: bool) -> LeaderTrade {
    let (token_in, token_out) = if is_sell {
        (token, Address::ZERO)
    } else {
        (Address::ZERO, token)
    };
    LeaderTrade {
        tx_hash: tx.tx_hash,
        leader: tx.from,
        venue: VenueId::Ff49,
        token,
        amount_in: if is_sell { U256::ZERO } else { clip },
        amount_out_min: U256::ZERO,
        route: Route::Uniswap(vec![hop(token_in, token_out)]),
        min_out_basis: MinOutBasis::AbsoluteFloor,
        is_sell,
        unknown_cmd: 0,
    }
}

impl Venue for Ff49Venue {
    fn id(&self) -> VenueId {
        VenueId::Ff49
    }

    fn claims(&self, to: Address, selector: [u8; 4], idx: &WarmIndex) -> bool {
        to == EXEC && (selector == FIRE || selector == STOP) && idx.ff49().is_some()
    }

    fn decode(&self, tx: &FeedTx, idx: &WarmIndex) -> Decoded {
        let Some(arm) = idx.ff49() else {
            return Decoded::None;
        };
        if stop_arg(tx).is_some() {
            if !arm.holding {
                return Decoded::None;
            }
            let mut sell = trade(tx, arm.token, arm.clip, true);
            sell.leader = SIGNER;
            return Decoded::Exact(sell);
        }
        if tx.from != SIGNER || tx.to != EXEC || tx.selector() != FIRE || tx.input.len() != 36 {
            return Decoded::None;
        }
        let arg = low_u32(U256::from_be_slice(&tx.input[4..36]));
        if arg != arm.id {
            return Decoded::None;
        }
        Decoded::Exact(trade(tx, arm.token, arm.clip, arm.holding))
    }

    fn observe(&self, tx: &FeedTx, idx: &mut WarmIndex) {
        if stop_arg(tx).is_none() {
            return;
        }
        if let Some(mut arm) = idx.ff49() {
            arm.id = arm.id.wrapping_add(1);
            idx.set_ff49(arm);
        }
    }

    fn encode_buy(
        &self,
        t: &LeaderTrade,
        size: U256,
        min_out: U256,
        ctx: &EncodeCtx,
    ) -> Result<Call, EncodeSkip> {
        if size >= t.amount_in {
            return Err(EncodeSkip::AtClip);
        }
        encode_uniswap_buy(t, size, min_out, ctx)
    }

    fn encode_sell(
        &self,
        p: &Position,
        amount: U256,
        min_out: U256,
        ctx: &EncodeCtx,
    ) -> Result<Call, EncodeSkip> {
        encode_uniswap_sell(p, amount, min_out, ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::WarmIndex;
    use crate::types::{EncodeCtx, EncodeSkip, MinOutBasis, POOL_MANAGER};
    use alloy::primitives::{address, Bytes, B256, U256};

    const CSTR: alloy::primitives::Address =
        address!("38354ef4be7a52f2c415b894d65fd04835f1c4fd");
    const PNS: alloy::primitives::Address =
        address!("83e89be3e0b85d113f3e9f0cec0f9d4a24977603");
    const CLIP: U256 = U256::from_limbs([150_000_000_000_000_000, 0, 0, 0]);

    fn word(addr: alloy::primitives::Address) -> [u8; 32] {
        let mut w = [0u8; 32];
        w[12..].copy_from_slice(addr.as_slice());
        w
    }

    fn arm_input(token: alloy::primitives::Address) -> Vec<u8> {
        let mut input = vec![0x79, 0xa4, 0x00, 0x49];
        input.extend_from_slice(&word(token));
        input.extend_from_slice(&word(HOOK));
        let mut tick = [0u8; 32];
        tick[31] = 0xc8;
        input.extend_from_slice(&tick);
        input
    }

    fn stop(arg: u64) -> FeedTx {
        let mut input = vec![0x6d, 0xe3, 0xab, 0x03];
        let mut w = [0u8; 32];
        w[24..].copy_from_slice(&arg.to_be_bytes());
        input.extend_from_slice(&w);
        FeedTx {
            tx_hash: B256::ZERO,
            from: OWNER,
            to: EXEC,
            value: U256::ZERO,
            input: Bytes::from(input),
        }
    }

    fn fire(arg: u64) -> FeedTx {
        let mut input = vec![0xbd, 0xa5, 0xd1, 0xdf];
        let mut w = [0u8; 32];
        w[24..].copy_from_slice(&arg.to_be_bytes());
        input.extend_from_slice(&w);
        FeedTx {
            tx_hash: B256::ZERO,
            from: SIGNER,
            to: EXEC,
            value: U256::ZERO,
            input: Bytes::from(input),
        }
    }

    fn boot_cstr(holding: bool) -> WarmIndex {
        let mut idx = WarmIndex::default();
        note_boot(
            &mut idx,
            CSTR,
            CLIP,
            U256::from(0x361u64),
            if holding { U256::from(1u64) } else { U256::ZERO },
        );
        idx
    }

    #[test]
    fn arm_calldata_is_not_a_trade_and_buy_decodes_cstr() {
        assert_eq!(arm_token(&arm_input(CSTR)), Some(CSTR));
        let mut idx = WarmIndex::default();
        note_arm(&mut idx, CSTR, CSTR, CLIP, U256::from(0x361u64));
        let venue = Ff49Venue;
        let arm_tx = FeedTx {
            tx_hash: B256::ZERO,
            from: OWNER,
            to: EXEC,
            value: CLIP,
            input: Bytes::from(arm_input(CSTR)),
        };
        assert!(matches!(venue.decode(&arm_tx, &idx), Decoded::None));
        match venue.decode(&fire(0x361), &idx) {
            Decoded::Exact(t) => {
                assert_eq!(t.token, CSTR);
                assert!(!t.is_sell);
                assert_eq!(t.amount_in, CLIP);
                assert_eq!(t.amount_out_min, U256::ZERO);
                assert_eq!(t.min_out_basis, MinOutBasis::AbsoluteFloor);
                let hop = match &t.route {
                    crate::types::Route::Uniswap(h) => &h[0],
                    _ => panic!("uniswap route"),
                };
                assert_eq!(hop.command_type, 2);
                assert!(hop.token_in.is_zero());
                assert_eq!(hop.token_out, CSTR);
                assert_eq!(hop.fee, 0);
                assert_eq!(hop.tick_spacing, 200);
                assert_eq!(hop.hooks, HOOK);
                assert_eq!(hop.pool_manager, POOL_MANAGER);
            }
            other => panic!("expected exact, {other:?}"),
        }
    }

    #[test]
    fn pns_sell_follows_buy_on_the_same_arg() {
        let mut idx = WarmIndex::default();
        note_boot(&mut idx, PNS, CLIP, U256::from(861u64), U256::ZERO);
        let venue = Ff49Venue;
        let buy = venue.decode(&fire(861), &idx);
        assert!(matches!(buy, Decoded::Exact(ref t) if !t.is_sell && t.token == PNS));
        note_side(&mut idx, false);
        let sell = venue.decode(&fire(861), &idx);
        assert!(matches!(sell, Decoded::Exact(ref t) if t.is_sell && t.token == PNS));
        assert_eq!(
            pool_id(PNS),
            alloy::primitives::b256!(
                "54feb20d90db1a32ae69f829afc8ee78badab6e72289b88c8c305350da5bacc3"
            )
        );
    }

    #[test]
    fn wrong_arg_decodes_none() {
        let idx = boot_cstr(false);
        assert!(matches!(Ff49Venue.decode(&fire(1), &idx), Decoded::None));
    }

    #[test]
    fn arm_without_hook_does_not_update() {
        let idx = boot_cstr(false);
        let mut input = vec![0x79, 0xa4, 0x00, 0x49];
        input.extend_from_slice(&word(CSTR));
        assert!(arm_token(&input).is_none());
        assert_eq!(idx.ff49().unwrap().id, 0x361);
    }

    #[test]
    fn dust_clip_clears_the_arm() {
        let mut idx = boot_cstr(false);
        note_arm(&mut idx, CSTR, CSTR, U256::from(1u64), U256::from(0x361u64));
        assert!(idx.ff49().is_none());
        assert!(matches!(Ff49Venue.decode(&fire(0x361), &idx), Decoded::None));
    }

    #[test]
    fn size_at_clip_is_encode_skip() {
        let idx = boot_cstr(false);
        let Decoded::Exact(trade) = Ff49Venue.decode(&fire(0x361), &idx) else {
            panic!("exact");
        };
        let ctx = EncodeCtx {
            swapper: alloy::primitives::Address::repeat_byte(0x11),
            recipient: alloy::primitives::Address::repeat_byte(0x22),
        };
        assert_eq!(
            Ff49Venue.encode_buy(&trade, CLIP, U256::from(1u64), &ctx).unwrap_err(),
            EncodeSkip::AtClip
        );
        assert!(Ff49Venue
            .encode_buy(&trade, CLIP - U256::from(1u64), U256::from(1u64), &ctx)
            .is_ok());
    }

    #[test]
    fn parse_boot_body_reads_four_results() {
        let body = r#"[{"result":"0x00000000000000000000000038354ef4be7a52f2c415b894d65fd04835f1c4fd"},{"result":"0x0000000000000000000000000000000000000000000000000214e8348c4f0000"},{"result":"0x361"},{"result":"0x0"}]"#;
        let words = parse_boot_body(body).unwrap();
        assert_eq!(words.slot2, CSTR);
        assert_eq!(words.slot7, CLIP);
        assert_eq!(low_u32(words.slot15), 0x361);
        assert_eq!(words.balance, U256::ZERO);
    }

    #[test]
    fn flat_owner_stop_bumps_id_and_does_not_sell() {
        let mut idx = boot_cstr(false);
        let tx = stop(9900);
        assert!(Ff49Venue.claims(EXEC, tx.selector(), &idx));
        Ff49Venue.observe(&tx, &mut idx);
        assert!(matches!(Ff49Venue.decode(&tx, &idx), Decoded::None));
        let arm = idx.ff49().unwrap();
        assert_eq!(arm.id, 0x362);
        assert_eq!(arm.token, CSTR);
        assert!(!arm.holding);
        assert!(matches!(Ff49Venue.decode(&fire(0x361), &idx), Decoded::None));
        assert!(matches!(
            Ff49Venue.decode(&fire(0x362), &idx),
            Decoded::Exact(ref t) if !t.is_sell && t.token == CSTR && t.leader == SIGNER
        ));
    }

    #[test]
    fn owner_stop_while_holding_is_a_signer_sell() {
        let mut idx = boot_cstr(true);
        let tx = stop(9900);
        Ff49Venue.observe(&tx, &mut idx);
        assert!(idx.ff49().unwrap().holding);
        assert_eq!(idx.ff49().unwrap().id, 0x362);
        match Ff49Venue.decode(&tx, &idx) {
            Decoded::Exact(t) => {
                assert!(t.is_sell);
                assert_eq!(t.leader, SIGNER);
                assert_eq!(t.token, CSTR);
                assert_eq!(t.amount_in, U256::ZERO);
                let hop = match &t.route {
                    crate::types::Route::Uniswap(h) => &h[0],
                    _ => panic!("uniswap route"),
                };
                assert_eq!(hop.command_type, 2);
                assert_eq!(hop.token_in, CSTR);
                assert!(hop.token_out.is_zero());
                assert_eq!(hop.hooks, HOOK);
                assert_eq!(hop.pool_manager, POOL_MANAGER);
            }
            other => panic!("expected exact sell, {other:?}"),
        }
        note_side(&mut idx, true);
        assert!(!idx.ff49().unwrap().holding);
        assert_eq!(idx.ff49().unwrap().token, CSTR);
    }

    #[test]
    fn owner_stop_with_other_arg_is_ignored() {
        let mut idx = boot_cstr(true);
        let tx = stop(1);
        Ff49Venue.observe(&tx, &mut idx);
        assert!(matches!(Ff49Venue.decode(&tx, &idx), Decoded::None));
        let arm = idx.ff49().unwrap();
        assert_eq!(arm.id, 0x361);
        assert!(arm.holding);
        assert_eq!(arm.token, CSTR);
    }
}
