use serde_json::Value;
use solana_sdk::pubkey::Pubkey;

use crate::constants::{DBC, PUMPSWAP, WSOL};
use crate::detect::ix::{anchor_disc, classify_pumpswap, PoolOp};
use crate::detect::{is_first_buy, FirstBuyEvidence, PackId, PackRoster};
use crate::follow::LamportMove;

const TOKEN: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";
const TOKEN_2022: &str = "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb";
const MIN_MOVE_LAMPORTS: u64 = 1_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decoded {
    Moves(Vec<LamportMove>),
    DbcCreate {
        signer: Pubkey,
        mint: Pubkey,
        curve: Option<Pubkey>,
    },
    Pool(PoolOp),
    PackFirstBuy {
        pack: PackId,
        evidence: FirstBuyEvidence,
        pool: Option<Pubkey>,
    },
    PackGrind {
        mint: Pubkey,
    },
    PackCleanup {
        mint: Pubkey,
        deployer: Pubkey,
    },
    Ignore,
}

struct Ix {
    program: Pubkey,
    accounts: Vec<Pubkey>,
    data: Vec<u8>,
}

pub fn decode_tx(json: &Value) -> Vec<Decoded> {
    decode_tx_with(json, &PackRoster::seeded(), &[])
}

pub fn decode_tx_with(json: &Value, roster: &PackRoster, dbc_deployers: &[Pubkey]) -> Vec<Decoded> {
    let keys = parse_keys(json);
    let meta = meta(json);
    let pre = u64_vec(meta.get("preBalances"));
    let post = u64_vec(meta.get("postBalances"));
    let now = block_time(json);
    let mut out = Vec::new();

    let moves = lamport_moves(&keys, &pre, &post, now);
    if !moves.is_empty() {
        out.push(Decoded::Moves(moves));
    }

    let token_mints = token_mints(meta);
    let ixs = parse_ixs(json, &keys);
    let fee_payer = keys.first().copied();
    let Ok(pumpswap) = PUMPSWAP.parse::<Pubkey>() else {
        return out;
    };
    let Ok(dbc) = DBC.parse::<Pubkey>() else {
        return out;
    };

    for ix in &ixs {
        if ix.program == pumpswap {
            match classify_pumpswap(&ix.data, &ix.accounts) {
                PoolOp::Other => {}
                op => out.push(Decoded::Pool(op)),
            }
            continue;
        }
        if ix.program == dbc {
            if let Some(payer) = fee_payer {
                if let Some(d) = dbc_create(ix, payer, &token_mints) {
                    out.push(d);
                }
            }
        }
    }
    if let Some(pack) = classify_pack(json, roster, dbc_deployers, &keys, &pre, &post, &ixs) {
        out.push(pack);
    }
    out
}

fn classify_pack(
    json: &Value,
    roster: &PackRoster,
    dbc_deployers: &[Pubkey],
    keys: &[Pubkey],
    pre: &[u64],
    post: &[u64],
    ixs: &[Ix],
) -> Option<Decoded> {
    let meta = meta(json);
    let pre_tb = token_owner_amounts(meta, "preTokenBalances");
    let post_tb = token_owner_amounts(meta, "postTokenBalances");
    let pumpswap: Pubkey = PUMPSWAP.parse().ok()?;
    let buy_ixs: Vec<&Ix> = ixs
        .iter()
        .filter(|ix| ix.program == pumpswap && is_pumpswap_buy_data(&ix.data))
        .collect();
    let pack_buy = classify_pack_buy(roster, keys, pre, post, ixs, &pre_tb, &post_tb, &buy_ixs);
    if matches!(pack_buy, Some(Decoded::PackFirstBuy { .. })) {
        return pack_buy;
    }
    if let Some(cleanup) = classify_cleanup(keys, pre, post, &pre_tb, &post_tb, dbc_deployers) {
        return Some(cleanup);
    }
    pack_buy
}

fn classify_pack_buy(
    roster: &PackRoster,
    keys: &[Pubkey],
    pre: &[u64],
    post: &[u64],
    ixs: &[Ix],
    pre_tb: &[(Pubkey, Pubkey, u64)],
    post_tb: &[(Pubkey, Pubkey, u64)],
    buy_ixs: &[&Ix],
) -> Option<Decoded> {
    if buy_ixs.is_empty() {
        return None;
    }
    let mint = pack_buy_mint(&buy_ixs, &post_tb)?;
    let pack_wallets = roster_wallets(roster);
    let owners: Vec<Pubkey> = pre_tb
        .iter()
        .chain(post_tb.iter())
        .filter(|(m, _, _)| *m == mint)
        .map(|(_, owner, _)| *owner)
        .collect();
    let mut signers: Vec<Pubkey> = keys
        .iter()
        .copied()
        .chain(owners)
        .filter(|pk| pack_wallets.iter().any(|w| w == pk))
        .collect();
    signers.sort_by_key(|pk| pk.to_bytes());
    signers.dedup();
    if signers.is_empty() {
        return None;
    }
    let ata_pre = ata_rows_for_mint(&pre_tb, mint, &signers, true);
    let ata_post = ata_rows_for_mint(&post_tb, mint, &signers, false);
    let sol_delta_negative = signers.iter().any(|w| {
        keys.iter()
            .position(|k| k == w)
            .and_then(|i| Some((pre.get(i).copied()?, post.get(i).copied()?)))
            .map(|(a, b)| b < a)
            .unwrap_or(false)
    });
    let evidence = FirstBuyEvidence {
        signers: signers.clone(),
        mint,
        ata_pre,
        ata_post,
        sol_delta_negative,
        is_pumpswap_buy: true,
        seen_pack_mint: false,
        seen_wallet_mint: false,
    };
    if let Some(pack) = is_first_buy(roster, &evidence) {
        let pool = pack_buy_pool(&buy_ixs, ixs);
        return Some(Decoded::PackFirstBuy {
            pack,
            evidence,
            pool,
        });
    }
    let grind = evidence
        .ata_pre
        .iter()
        .any(|(w, amt)| *amt > 0 && signers.contains(w));
    if grind {
        return Some(Decoded::PackGrind { mint });
    }
    None
}

fn classify_cleanup(
    keys: &[Pubkey],
    pre: &[u64],
    post: &[u64],
    pre_tb: &[(Pubkey, Pubkey, u64)],
    post_tb: &[(Pubkey, Pubkey, u64)],
    dbc_deployers: &[Pubkey],
) -> Option<Decoded> {
    for deployer in dbc_deployers {
        let sol_in = keys
            .iter()
            .position(|k| k == deployer)
            .and_then(|i| Some((pre.get(i).copied()?, post.get(i).copied()?)))
            .map(|(a, b)| b > a)
            .unwrap_or(false);
        for (mint, owner, post_amt) in post_tb {
            if owner != deployer {
                continue;
            }
            let pre_amt = pre_tb
                .iter()
                .find(|(m, o, _)| m == mint && o == owner)
                .map(|(_, _, n)| *n)
                .unwrap_or(0);
            if *post_amt > pre_amt || sol_in {
                return Some(Decoded::PackCleanup {
                    mint: *mint,
                    deployer: *deployer,
                });
            }
        }
        if sol_in {
            if let Some((mint, _, _)) = post_tb
                .iter()
                .chain(pre_tb.iter())
                .find(|(m, _, _)| m.to_string() != WSOL)
            {
                return Some(Decoded::PackCleanup {
                    mint: *mint,
                    deployer: *deployer,
                });
            }
        }
    }
    None
}

fn roster_wallets(roster: &PackRoster) -> Vec<Pubkey> {
    let mut out = Vec::new();
    for pack in roster.packs.iter().filter(|p| p.enabled) {
        for pair in &pack.opener_pairs {
            out.push(pair.a);
            out.push(pair.b);
        }
        out.extend(pack.grind_wallets.iter().copied());
    }
    out
}

fn is_pumpswap_buy_data(data: &[u8]) -> bool {
    if data.len() < 8 {
        return false;
    }
    let disc = &data[..8];
    disc == anchor_disc("buy")
        || disc == anchor_disc("buy_exact_quote_in")
        || disc == anchor_disc("buy_exact_in")
        || disc == anchor_disc("sell")
        || disc == anchor_disc("sell_exact_in")
        || disc == anchor_disc("sell_exact_quote_in")
}

fn pack_buy_mint(buy_ixs: &[&Ix], post_tb: &[(Pubkey, Pubkey, u64)]) -> Option<Pubkey> {
    let wsol: Pubkey = WSOL.parse().ok()?;
    for ix in buy_ixs {
        if let Some(m) = ix.accounts.get(3).copied().filter(|m| *m != wsol) {
            return Some(m);
        }
        if let Some(m) = ix.accounts.get(4).copied().filter(|m| *m != wsol) {
            return Some(m);
        }
        if let Some(m) = ix.accounts.iter().copied().find(|a| *a != wsol) {
            if post_tb.iter().any(|(mint, _, _)| *mint == m) {
                return Some(m);
            }
        }
    }
    post_tb
        .iter()
        .find(|(m, _, amt)| *m != wsol && *amt > 0)
        .map(|(m, _, _)| *m)
}

fn pack_buy_pool(buy_ixs: &[&Ix], ixs: &[Ix]) -> Option<Pubkey> {
    for ix in ixs {
        if let PoolOp::CreatePool { pool, .. } = classify_pumpswap(&ix.data, &ix.accounts) {
            return Some(pool);
        }
    }
    buy_ixs.first().and_then(|ix| ix.accounts.first().copied())
}

/// Token rows as (mint, owner, amount).
fn token_owner_amounts(meta: &Value, key: &str) -> Vec<(Pubkey, Pubkey, u64)> {
    let mut out = Vec::new();
    let Some(arr) = meta.get(key).and_then(|v| v.as_array()) else {
        return out;
    };
    for tb in arr {
        let Some(mint) = tb
            .get("mint")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<Pubkey>().ok())
        else {
            continue;
        };
        if mint.to_string() == WSOL {
            continue;
        }
        let program = tb.get("programId").and_then(|v| v.as_str()).unwrap_or("");
        if !program.is_empty() && program != TOKEN && program != TOKEN_2022 {
            continue;
        }
        let Some(owner) = tb
            .get("owner")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<Pubkey>().ok())
        else {
            continue;
        };
        let amount = tb
            .pointer("/uiTokenAmount/amount")
            .and_then(|v| {
                v.as_str()
                    .and_then(|s| s.parse().ok())
                    .or_else(|| v.as_u64())
            })
            .unwrap_or(0);
        out.push((mint, owner, amount));
    }
    out
}

fn ata_rows_for_mint(
    rows: &[(Pubkey, Pubkey, u64)],
    mint: Pubkey,
    wallets: &[Pubkey],
    missing_is_zero: bool,
) -> Vec<(Pubkey, u64)> {
    let mut out = Vec::new();
    for wallet in wallets {
        match rows
            .iter()
            .find(|(m, owner, _)| *m == mint && owner == wallet)
            .map(|(_, _, amt)| *amt)
        {
            Some(amt) => out.push((*wallet, amt)),
            None if missing_is_zero => out.push((*wallet, 0)),
            None => {}
        }
    }
    out
}

fn lamport_moves(keys: &[Pubkey], pre: &[u64], post: &[u64], now: i64) -> Vec<LamportMove> {
    let n = keys.len().min(pre.len()).min(post.len());
    let mut moves = Vec::new();
    for dest_i in 0..n {
        if post[dest_i] <= pre[dest_i] {
            continue;
        }
        let amount = post[dest_i] - pre[dest_i];
        // Fee-only (~5k lamports): dest not in keys or amount < 1e6, unless drain-sized.
        // Drain floors are 10–50 SOL, so < 1_000_000 never qualifies.
        if amount < MIN_MOVE_LAMPORTS {
            continue;
        }
        let mut src_i = None;
        let mut best_dec = 0u64;
        for j in 0..n {
            if j == dest_i || pre[j] <= post[j] {
                continue;
            }
            let dec = pre[j] - post[j];
            if dec > best_dec {
                best_dec = dec;
                src_i = Some(j);
            }
        }
        let Some(j) = src_i else {
            continue;
        };
        moves.push(LamportMove {
            source: keys[j],
            dest: keys[dest_i],
            amount,
            source_pre: pre[j],
            source_post: post[j],
            now_unix: now,
        });
    }
    moves
}

fn dbc_create(ix: &Ix, signer: Pubkey, token_mints: &[Pubkey]) -> Option<Decoded> {
    if !is_dbc_create_data(&ix.data) {
        return None;
    }
    let wsol: Pubkey = WSOL.parse().ok()?;
    let mint = token_mints
        .iter()
        .copied()
        .find(|m| *m != wsol && (ix.accounts.is_empty() || ix.accounts.contains(m)))
        .or_else(|| token_mints.iter().copied().find(|m| *m != wsol))
        .or_else(|| {
            ix.accounts
                .iter()
                .copied()
                .find(|a| *a != wsol && *a != signer && !is_known_program(a))
        })?;
    let curve = ix
        .accounts
        .iter()
        .copied()
        .find(|a| *a != mint && *a != signer && *a != wsol && !is_known_program(a));
    Some(Decoded::DbcCreate {
        signer,
        mint,
        curve,
    })
}

fn is_dbc_create_data(data: &[u8]) -> bool {
    if data.len() < 8 {
        return false;
    }
    let d = &data[..8];
    d == crate::detect::ix::anchor_disc("initialize_virtual_pool_with_spl_token")
        || d == crate::detect::ix::anchor_disc("initialize_virtual_pool_with_token2022")
        || d == crate::detect::ix::anchor_disc("create_config")
}

fn is_known_program(pk: &Pubkey) -> bool {
    if pk == &solana_sdk::system_program::ID {
        return true;
    }
    let s = pk.to_string();
    s == DBC
        || s == PUMPSWAP
        || s == TOKEN
        || s == TOKEN_2022
        || s == "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL"
        || s == "ComputeBudget111111111111111111111111111111"
        || s == "metaqbxxUerdq28cj1RbAWkYQm3ybzjb6a8bt518x1s"
}

fn token_mints(meta: &Value) -> Vec<Pubkey> {
    let mut out = Vec::new();
    for key in ["preTokenBalances", "postTokenBalances"] {
        let Some(arr) = meta.get(key).and_then(|v| v.as_array()) else {
            continue;
        };
        for tb in arr {
            let Some(mint) = tb
                .get("mint")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<Pubkey>().ok())
            else {
                continue;
            };
            if mint.to_string() == WSOL {
                continue;
            }
            let program = tb.get("programId").and_then(|v| v.as_str()).unwrap_or("");
            if !program.is_empty() && program != TOKEN && program != TOKEN_2022 {
                continue;
            }
            if !out.contains(&mint) {
                out.push(mint);
            }
        }
    }
    out
}

fn parse_ixs(json: &Value, keys: &[Pubkey]) -> Vec<Ix> {
    let mut out = Vec::new();
    collect_ixs(message(json).get("instructions"), keys, &mut out);
    if let Some(inner) = meta(json)
        .get("innerInstructions")
        .and_then(|v| v.as_array())
    {
        for group in inner {
            collect_ixs(group.get("instructions"), keys, &mut out);
        }
    }
    out
}

fn collect_ixs(v: Option<&Value>, keys: &[Pubkey], out: &mut Vec<Ix>) {
    let Some(arr) = v.and_then(|x| x.as_array()) else {
        return;
    };
    for ix in arr {
        if let Some(parsed) = parse_one_ix(ix, keys) {
            out.push(parsed);
        }
    }
}

fn parse_one_ix(ix: &Value, keys: &[Pubkey]) -> Option<Ix> {
    let program = if let Some(idx) = ix.get("programIdIndex").and_then(json_usize) {
        *keys.get(idx)?
    } else {
        parse_key(ix.get("programId")?)?
    };
    let accounts = match ix.get("accounts") {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| {
                if let Some(i) = json_usize(v) {
                    keys.get(i).copied()
                } else {
                    parse_key(v)
                }
            })
            .collect(),
        _ => Vec::new(),
    };
    Some(Ix {
        program,
        accounts,
        data: parse_data(ix.get("data")),
    })
}

fn parse_data(v: Option<&Value>) -> Vec<u8> {
    let Some(v) = v else {
        return Vec::new();
    };
    if let Some(arr) = v.as_array() {
        return arr
            .iter()
            .filter_map(|x| x.as_u64().map(|n| n as u8))
            .collect();
    }
    if let Some(s) = v.as_str() {
        if s.is_empty() {
            return Vec::new();
        }
        if let Ok(bytes) = solana_sdk::bs58::decode(s).into_vec() {
            return bytes;
        }
    }
    Vec::new()
}

fn parse_keys(json: &Value) -> Vec<Pubkey> {
    let mut keys = Vec::new();
    if let Some(arr) = message(json).get("accountKeys").and_then(|v| v.as_array()) {
        for k in arr {
            if let Some(pk) = parse_key(k) {
                keys.push(pk);
            }
        }
    }
    if let Some(loaded) = meta(json).get("loadedAddresses") {
        for side in ["writable", "readonly"] {
            if let Some(arr) = loaded.get(side).and_then(|v| v.as_array()) {
                for k in arr {
                    if let Some(pk) = parse_key(k) {
                        keys.push(pk);
                    }
                }
            }
        }
    }
    keys
}

fn parse_key(v: &Value) -> Option<Pubkey> {
    let s = v
        .as_str()
        .or_else(|| v.get("pubkey").and_then(|p| p.as_str()))?;
    s.parse().ok()
}

fn message(json: &Value) -> &Value {
    json.pointer("/transaction/message")
        .or_else(|| json.pointer("/transaction/transaction/message"))
        .or_else(|| json.pointer("/result/transaction/message"))
        .or_else(|| json.get("message"))
        .unwrap_or(json)
}

fn meta(json: &Value) -> &Value {
    json.get("meta")
        .or_else(|| json.pointer("/transaction/meta"))
        .or_else(|| json.pointer("/result/meta"))
        .unwrap_or(&Value::Null)
}

fn block_time(json: &Value) -> i64 {
    json.get("blockTime")
        .or_else(|| json.pointer("/meta/blockTime"))
        .or_else(|| json.pointer("/result/blockTime"))
        .and_then(|v| v.as_i64().or_else(|| v.as_u64().map(|u| u as i64)))
        .unwrap_or(0)
}

fn u64_vec(v: Option<&Value>) -> Vec<u64> {
    v.and_then(|x| x.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_u64()).collect())
        .unwrap_or_default()
}

fn json_usize(v: &Value) -> Option<usize> {
    v.as_u64().map(|n| n as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constants::{DBC, PUMPSWAP, WSOL};
    use crate::detect::{is_first_buy, PackId, PackRoster};
    use sha2::{Digest, Sha256};
    use solana_sdk::pubkey::Pubkey;

    const SOL: u64 = 1_000_000_000;

    fn pk(n: u8) -> Pubkey {
        let mut a = [0u8; 32];
        a[31] = n;
        Pubkey::new_from_array(a)
    }

    fn disc(name: &str) -> Vec<u8> {
        let mut h = Sha256::new();
        h.update(format!("global:{name}").as_bytes());
        h.finalize()[..8].to_vec()
    }

    fn hop_json() -> Value {
        serde_json::json!({
            "transaction": {
                "message": {
                    "accountKeys": [pk(1).to_string(), pk(2).to_string()],
                    "instructions": []
                }
            },
            "meta": {
                "preBalances": [628 * SOL, 0],
                "postBalances": [0, 628 * SOL]
            },
            "blockTime": 1
        })
    }

    #[test]
    fn synthetic_tx_launcher_loses_628_sol_to_pk2() {
        let out = decode_tx(&hop_json());
        let moves: Vec<LamportMove> = out
            .into_iter()
            .filter_map(|d| match d {
                Decoded::Moves(m) => Some(m),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(
            moves,
            vec![LamportMove {
                source: pk(1),
                dest: pk(2),
                amount: 628 * SOL,
                source_pre: 628 * SOL,
                source_post: 0,
                now_unix: 1,
            }]
        );
    }

    #[test]
    fn fixture_moves_json_is_one_lamport_move() {
        let json: Value = serde_json::from_str(include_str!("../../testdata/moves.json")).unwrap();
        let out = decode_tx(&json);
        let moves: Vec<LamportMove> = out
            .into_iter()
            .filter_map(|d| match d {
                Decoded::Moves(m) => Some(m),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(moves.len(), 1);
        assert_eq!(moves[0].source, pk(1));
        assert_eq!(moves[0].dest, pk(2));
        assert_eq!(moves[0].amount, 628 * SOL);
    }

    #[test]
    fn dbc_program_with_mint_is_dbc_create() {
        let mint = pk(3);
        let json = serde_json::json!({
            "transaction": {
                "message": {
                    "accountKeys": [
                        pk(1).to_string(),
                        mint.to_string(),
                        pk(4).to_string(),
                        DBC,
                        TOKEN
                    ],
                    "instructions": [{
                        "programIdIndex": 3,
                        "accounts": [0, 1, 2, 4],
                        "data": disc("initialize_virtual_pool_with_spl_token")
                    }]
                }
            },
            "meta": {
                "preBalances": [1, 0, 0, 1, 1],
                "postBalances": [1, 0, 0, 1, 1],
                "postTokenBalances": [{
                    "accountIndex": 1,
                    "mint": mint.to_string(),
                    "programId": TOKEN
                }]
            },
            "blockTime": 2
        });
        let out = decode_tx(&json);
        assert!(
            out.iter().any(|d| matches!(
                d,
                Decoded::DbcCreate { signer, mint: m, .. }
                    if *signer == pk(1) && *m == mint
            )),
            "{out:?}"
        );
    }

    #[test]
    fn pumpswap_create_pool_disc_with_non_wsol_mint() {
        let mint = pk(3);
        let pool = pk(7);
        let json = serde_json::json!({
            "transaction": {
                "message": {
                    "accountKeys": [
                        pk(1).to_string(),
                        pool.to_string(),
                        pk(8).to_string(),
                        mint.to_string(),
                        WSOL,
                        PUMPSWAP,
                        TOKEN_2022
                    ],
                    "instructions": [{
                        "programIdIndex": 5,
                        "accounts": [1, 2, 0, 3, 4],
                        "data": disc("create_pool")
                    }]
                }
            },
            "meta": {
                "preBalances": [1, 0, 0, 0, 0, 1, 1],
                "postBalances": [1, 0, 0, 0, 0, 1, 1],
                "postTokenBalances": [
                    {
                        "accountIndex": 3,
                        "mint": mint.to_string(),
                        "programId": TOKEN_2022
                    },
                    {
                        "accountIndex": 4,
                        "mint": WSOL,
                        "programId": TOKEN
                    }
                ]
            },
            "blockTime": 3
        });
        let out = decode_tx(&json);
        assert!(
            out.iter().any(|d| matches!(
                d,
                Decoded::Pool(PoolOp::CreatePool { mint: m, pool: p })
                    if *m == mint && *p == pool
            )),
            "{out:?}"
        );
    }

    #[test]
    fn pumpswap_withdraw_disc_is_withdraw() {
        let pool = pk(7);
        let json = serde_json::json!({
            "transaction": {
                "message": {
                    "accountKeys": [
                        pk(1).to_string(),
                        pool.to_string(),
                        PUMPSWAP
                    ],
                    "instructions": [{
                        "programIdIndex": 2,
                        "accounts": [1],
                        "data": disc("withdraw")
                    }]
                }
            },
            "meta": {
                "preBalances": [1, 0, 1],
                "postBalances": [1, 0, 1]
            },
            "blockTime": 4
        });
        let out = decode_tx(&json);
        assert!(
            out.iter().any(|d| matches!(
                d,
                Decoded::Pool(PoolOp::Withdraw { pool: p }) if *p == pool
            )),
            "{out:?}"
        );
    }

    fn pack_a_pair() -> (Pubkey, Pubkey) {
        let pair = PackRoster::seeded().packs[0].opener_pairs[0];
        (pair.a, pair.b)
    }

    fn pack_b_pair() -> (Pubkey, Pubkey) {
        let pair = PackRoster::seeded().packs[1].opener_pairs[0];
        (pair.a, pair.b)
    }

    /// WSOL is pool base ([3]), meme is quote ([4]) — PumpSwap `sell` that is economically a buy.
    fn pack_inverted_sell_json(
        mint: Pubkey,
        pool: Pubkey,
        a: Pubkey,
        b: Pubkey,
        a_pre: Option<u64>,
        b_pre: Option<u64>,
        a_post: u64,
        b_post: u64,
        disc_name: &str,
        extra_post_tb: Vec<Value>,
    ) -> Value {
        let keys = vec![
            a.to_string(),
            pool.to_string(),
            WSOL.to_string(),
            mint.to_string(),
            PUMPSWAP.to_string(),
            TOKEN.to_string(),
            b.to_string(),
        ];
        let mut pre_tb = Vec::new();
        if let Some(amt) = a_pre {
            pre_tb.push(serde_json::json!({
                "accountIndex": 3,
                "mint": mint.to_string(),
                "owner": a.to_string(),
                "programId": TOKEN,
                "uiTokenAmount": { "amount": amt.to_string(), "decimals": 6 }
            }));
        }
        if let Some(amt) = b_pre {
            pre_tb.push(serde_json::json!({
                "accountIndex": 3,
                "mint": mint.to_string(),
                "owner": b.to_string(),
                "programId": TOKEN,
                "uiTokenAmount": { "amount": amt.to_string(), "decimals": 6 }
            }));
        }
        let mut post_tb = extra_post_tb;
        post_tb.push(serde_json::json!({
            "accountIndex": 3,
            "mint": mint.to_string(),
            "owner": a.to_string(),
            "programId": TOKEN,
            "uiTokenAmount": { "amount": a_post.to_string(), "decimals": 6 }
        }));
        post_tb.push(serde_json::json!({
            "accountIndex": 3,
            "mint": mint.to_string(),
            "owner": b.to_string(),
            "programId": TOKEN,
            "uiTokenAmount": { "amount": b_post.to_string(), "decimals": 6 }
        }));
        serde_json::json!({
            "transaction": {
                "message": {
                    "accountKeys": keys,
                    "instructions": [{
                        "programIdIndex": 4,
                        "accounts": [1, 0, 0, 2, 3],
                        "data": disc(disc_name)
                    }]
                }
            },
            "meta": {
                "preBalances": [40 * SOL, 0, 0, 0, 1, 1, 20 * SOL],
                "postBalances": [30 * SOL, 0, 0, 0, 1, 1, 15 * SOL],
                "preTokenBalances": pre_tb,
                "postTokenBalances": post_tb
            },
            "blockTime": 5
        })
    }

    fn pack_buy_json(
        mint: Pubkey,
        pool: Pubkey,
        atub: Pubkey,
        mo6: Pubkey,
        atub_pre: Option<u64>,
        mo6_pre: Option<u64>,
        atub_post: u64,
        mo6_post: u64,
        include_mo6_in_keys: bool,
    ) -> Value {
        let mut keys = vec![
            atub.to_string(),
            pool.to_string(),
            mint.to_string(),
            WSOL.to_string(),
            PUMPSWAP.to_string(),
            TOKEN.to_string(),
        ];
        if include_mo6_in_keys {
            keys.push(mo6.to_string());
        }
        let mut pre_tb = Vec::new();
        if let Some(amt) = atub_pre {
            pre_tb.push(serde_json::json!({
                "accountIndex": 2,
                "mint": mint.to_string(),
                "owner": atub.to_string(),
                "programId": TOKEN,
                "uiTokenAmount": { "amount": amt.to_string(), "decimals": 6 }
            }));
        }
        if let Some(amt) = mo6_pre {
            pre_tb.push(serde_json::json!({
                "accountIndex": 2,
                "mint": mint.to_string(),
                "owner": mo6.to_string(),
                "programId": TOKEN,
                "uiTokenAmount": { "amount": amt.to_string(), "decimals": 6 }
            }));
        }
        serde_json::json!({
            "transaction": {
                "message": {
                    "accountKeys": keys,
                    "instructions": [{
                        "programIdIndex": 4,
                        "accounts": [1, 0, 0, 2, 3],
                        "data": disc("buy")
                    }]
                }
            },
            "meta": {
                "preBalances": [40 * SOL, 0, 0, 0, 1, 1, 0],
                "postBalances": [35 * SOL, 0, 0, 0, 1, 1, 0],
                "preTokenBalances": pre_tb,
                "postTokenBalances": [
                    {
                        "accountIndex": 2,
                        "mint": mint.to_string(),
                        "owner": atub.to_string(),
                        "programId": TOKEN,
                        "uiTokenAmount": { "amount": atub_post.to_string(), "decimals": 6 }
                    },
                    {
                        "accountIndex": 2,
                        "mint": mint.to_string(),
                        "owner": mo6.to_string(),
                        "programId": TOKEN,
                        "uiTokenAmount": { "amount": mo6_post.to_string(), "decimals": 6 }
                    }
                ]
            },
            "blockTime": 5
        })
    }

    fn pack_solo_buy_json(
        mint: Pubkey,
        pool: Pubkey,
        wallet: Pubkey,
        pre: Option<u64>,
        post: u64,
    ) -> Value {
        let mut pre_tb = Vec::new();
        if let Some(amt) = pre {
            pre_tb.push(serde_json::json!({
                "accountIndex": 2,
                "mint": mint.to_string(),
                "owner": wallet.to_string(),
                "programId": TOKEN,
                "uiTokenAmount": { "amount": amt.to_string(), "decimals": 6 }
            }));
        }
        serde_json::json!({
            "transaction": {
                "message": {
                    "accountKeys": [
                        wallet.to_string(),
                        pool.to_string(),
                        mint.to_string(),
                        WSOL.to_string(),
                        PUMPSWAP.to_string(),
                        TOKEN.to_string()
                    ],
                    "instructions": [{
                        "programIdIndex": 4,
                        "accounts": [1, 0, 0, 2, 3],
                        "data": disc("buy")
                    }]
                }
            },
            "meta": {
                "preBalances": [40 * SOL, 0, 0, 0, 1, 1],
                "postBalances": [35 * SOL, 0, 0, 0, 1, 1],
                "preTokenBalances": pre_tb,
                "postTokenBalances": [{
                    "accountIndex": 2,
                    "mint": mint.to_string(),
                    "owner": wallet.to_string(),
                    "programId": TOKEN,
                    "uiTokenAmount": { "amount": post.to_string(), "decimals": 6 }
                }]
            },
            "blockTime": 5
        })
    }

    #[test]
    fn pack_a_atub_3mo6_zero_to_positive_pumpswap_buy_is_first_buy() {
        let (atub, mo6) = pack_a_pair();
        let mint = pk(9);
        let pool = pk(7);
        let json = pack_buy_json(
            mint, pool, atub, mo6, None, None, 13_660_000, 13_290_000, true,
        );
        let out = decode_tx(&json);
        let some = out.iter().find_map(|d| match d {
            Decoded::PackFirstBuy {
                pack,
                evidence,
                pool: p,
            } => Some((*pack, evidence, *p)),
            _ => None,
        });
        let (pack, ev, got_pool) = some.expect(&format!("expected PackFirstBuy, got {out:?}"));
        assert_eq!(pack, PackId::A);
        assert_eq!(ev.mint, mint);
        assert_eq!(got_pool, Some(pool));
        assert!(
            ev.signers.contains(&atub),
            "atub from account keys: {:?}",
            ev.signers
        );
        assert!(
            ev.signers.contains(&mo6),
            "3mo6 from account keys / ATA owner, not fee-payer only: {:?}",
            ev.signers
        );
        assert_eq!(
            ata_lookup(&ev.ata_pre, &atub),
            Some(0),
            "missing canonical ATA pre must be 0"
        );
        assert_eq!(
            ata_lookup(&ev.ata_pre, &mo6),
            Some(0),
            "missing 3mo6 ATA pre must be 0, not omitted"
        );
        assert_eq!(ata_lookup(&ev.ata_post, &atub), Some(13_660_000));
        assert_eq!(ata_lookup(&ev.ata_post, &mo6), Some(13_290_000));
        assert!(ev.is_pumpswap_buy);
        assert!(ev.sol_delta_negative);
        assert_eq!(is_first_buy(&PackRoster::seeded(), ev), Some(PackId::A));
    }

    #[test]
    fn pack_a_atub_solo_zero_to_positive_is_first_buy() {
        let (atub, _mo6) = pack_a_pair();
        let mint = pk(9);
        let pool = pk(7);
        let json = pack_solo_buy_json(mint, pool, atub, None, 13_660_000);
        let out = decode_tx(&json);
        assert!(
            out.iter().any(|d| matches!(
                d,
                Decoded::PackFirstBuy { pack, evidence, .. }
                    if *pack == PackId::A && evidence.mint == mint
            )),
            "expected PackFirstBuy A for Atub solo 0→positive, got {out:?}"
        );
    }

    #[test]
    fn pack_b_12rz_solo_zero_to_positive_is_first_buy() {
        let (lead, _partner) = pack_b_pair();
        let mint = pk(9);
        let pool = pk(7);
        let json = pack_solo_buy_json(mint, pool, lead, None, 10_000_000);
        let out = decode_tx(&json);
        assert!(
            out.iter().any(|d| matches!(
                d,
                Decoded::PackFirstBuy { pack, evidence, .. }
                    if *pack == PackId::B && evidence.mint == mint
            )),
            "expected PackFirstBuy B for 12Rz solo 0→positive, got {out:?}"
        );
    }

    #[test]
    fn live_12rz_9nkx_first_clip_is_pack_b_first_buy() {
        let json: Value = serde_json::from_str(include_str!("fixtures/12rz_9nkx_first_clip.json"))
            .expect("fixture");
        let mint: Pubkey = "MzVimFiCpwpkKe8qBSftLanFJUMnGvN8wrym7x8SENW"
            .parse()
            .unwrap();
        let (lead, partner) = pack_b_pair();
        let out = decode_tx(&json);
        assert!(
            out.iter().any(|d| matches!(
                d,
                Decoded::PackFirstBuy { pack, evidence, .. }
                    if *pack == PackId::B && evidence.mint == mint
                        && evidence.signers.contains(&lead)
                        && evidence.signers.contains(&partner)
            )),
            "live 12Rz+9nKx 0→positive pair clip must be PackFirstBuy B, got {out:?}"
        );
    }

    #[test]
    fn pack_a_3mo6_solo_zero_to_positive_is_not_first_buy() {
        let (_atub, mo6) = pack_a_pair();
        let mint = pk(9);
        let pool = pk(7);
        let json = pack_solo_buy_json(mint, pool, mo6, None, 13_290_000);
        let out = decode_tx(&json);
        assert!(
            !out.iter()
                .any(|d| matches!(d, Decoded::PackFirstBuy { .. })),
            "3mo6 solo must still require Atub, got {out:?}"
        );
    }

    #[test]
    fn pack_b_inverted_pumpswap_sell_zero_to_positive_is_first_buy() {
        let (a, b) = pack_b_pair();
        let mint = pk(9);
        let pool = pk(7);
        let json = pack_inverted_sell_json(
            mint,
            pool,
            a,
            b,
            None,
            None,
            20_990_000,
            16_990_000,
            "sell",
            vec![],
        );
        let out = decode_tx(&json);
        let some = out.iter().find_map(|d| match d {
            Decoded::PackFirstBuy {
                pack,
                evidence,
                pool: p,
            } => Some((*pack, evidence, *p)),
            _ => None,
        });
        let (pack, ev, got_pool) = some.expect(&format!("expected PackFirstBuy, got {out:?}"));
        assert_eq!(pack, PackId::B);
        assert_eq!(ev.mint, mint);
        assert_eq!(got_pool, Some(pool));
        assert!(ev.signers.contains(&a), "12Rz in signers: {:?}", ev.signers);
        assert!(ev.signers.contains(&b), "9nKx in signers: {:?}", ev.signers);
        assert_eq!(ata_lookup(&ev.ata_pre, &a), Some(0));
        assert_eq!(ata_lookup(&ev.ata_pre, &b), Some(0));
        assert_eq!(ata_lookup(&ev.ata_post, &a), Some(20_990_000));
        assert_eq!(ata_lookup(&ev.ata_post, &b), Some(16_990_000));
        assert!(ev.is_pumpswap_buy);
        assert!(ev.sol_delta_negative);
        assert_eq!(is_first_buy(&PackRoster::seeded(), ev), Some(PackId::B));
    }

    #[test]
    fn pack_inverted_sell_mint_is_non_wsol_of_accounts_3_or_4() {
        let (a, b) = pack_b_pair();
        let mint = pk(9);
        let decoy = pk(11);
        let pool = pk(7);
        let decoy_row = serde_json::json!({
            "accountIndex": 1,
            "mint": decoy.to_string(),
            "owner": a.to_string(),
            "programId": TOKEN,
            "uiTokenAmount": { "amount": "1", "decimals": 6 }
        });
        let json = pack_inverted_sell_json(
            mint,
            pool,
            a,
            b,
            None,
            None,
            20_990_000,
            16_990_000,
            "sell",
            vec![decoy_row],
        );
        let out = decode_tx(&json);
        let ev = out.iter().find_map(|d| match d {
            Decoded::PackFirstBuy { evidence, .. } => Some(evidence),
            _ => None,
        });
        let ev = ev.expect(&format!("expected PackFirstBuy, got {out:?}"));
        assert_eq!(
            ev.mint, mint,
            "inverted pool: [3]=WSOL [4]=mint, ignore earlier postTokenBalances decoy"
        );
    }

    #[test]
    fn pack_inverted_sell_pre_positive_is_grind_not_first_buy() {
        let (a, b) = pack_b_pair();
        let mint = pk(9);
        let pool = pk(7);
        let json = pack_inverted_sell_json(
            mint,
            pool,
            a,
            b,
            Some(500),
            Some(400),
            1_000,
            900,
            "sell",
            vec![],
        );
        let out = decode_tx(&json);
        assert!(
            !out.iter()
                .any(|d| matches!(d, Decoded::PackFirstBuy { .. })),
            "dump / grind sell must not be first-buy: {out:?}"
        );
        assert!(
            out.iter()
                .any(|d| matches!(d, Decoded::PackGrind { mint: m } if *m == mint)),
            "expected PackGrind, got {out:?}"
        );
    }

    #[test]
    fn pack_inverted_swap_discs_are_first_buy() {
        let (a, b) = pack_b_pair();
        let mint = pk(9);
        let pool = pk(7);
        for name in ["buy_exact_in", "sell_exact_in", "sell_exact_quote_in"] {
            let json =
                pack_inverted_sell_json(mint, pool, a, b, None, None, 1_000, 900, name, vec![]);
            let out = decode_tx(&json);
            assert!(
                out.iter().any(|d| matches!(
                    d,
                    Decoded::PackFirstBuy { pack, evidence, .. }
                        if *pack == PackId::B && evidence.mint == mint
                )),
                "{name} should be pack first-buy, got {out:?}"
            );
        }
    }

    #[test]
    fn pack_first_buy_includes_ata_owner_not_in_account_keys() {
        let (atub, mo6) = pack_a_pair();
        let mint = pk(9);
        let pool = pk(7);
        let json = pack_buy_json(mint, pool, atub, mo6, None, None, 1_000, 900, false);
        let out = decode_tx(&json);
        let ev = out.iter().find_map(|d| match d {
            Decoded::PackFirstBuy { evidence, .. } => Some(evidence),
            _ => None,
        });
        let ev = ev.expect(&format!(
            "expected PackFirstBuy when 3mo6 is only ATA owner, got {out:?}"
        ));
        assert!(
            ev.signers.contains(&mo6),
            "ATA owner must be in signers: {:?}",
            ev.signers
        );
        assert_eq!(ata_lookup(&ev.ata_pre, &mo6), Some(0));
    }

    #[test]
    fn later_3mo6_swap_pre_positive_is_grind_not_first_buy() {
        let (atub, mo6) = pack_a_pair();
        let mint = pk(9);
        let pool = pk(7);
        let json = pack_buy_json(
            mint,
            pool,
            atub,
            mo6,
            Some(500),
            Some(400),
            1_000,
            900,
            true,
        );
        let out = decode_tx(&json);
        assert!(
            !out.iter()
                .any(|d| matches!(d, Decoded::PackFirstBuy { .. })),
            "grind must not be first-buy: {out:?}"
        );
        assert!(
            out.iter()
                .any(|d| matches!(d, Decoded::PackGrind { mint: m } if *m == mint)),
            "expected PackGrind, got {out:?}"
        );
    }

    #[test]
    fn token_to_recorded_dbc_deployer_is_cleanup_not_entry() {
        let (atub, _mo6) = pack_a_pair();
        let mint = pk(9);
        let deployer = pk(1);
        let json = serde_json::json!({
            "transaction": {
                "message": {
                    "accountKeys": [
                        atub.to_string(),
                        deployer.to_string(),
                        mint.to_string(),
                        TOKEN
                    ],
                    "instructions": []
                }
            },
            "meta": {
                "preBalances": [10 * SOL, 1 * SOL, 0, 1],
                "postBalances": [9 * SOL, 2 * SOL, 0, 1],
                "preTokenBalances": [{
                    "accountIndex": 0,
                    "mint": mint.to_string(),
                    "owner": atub.to_string(),
                    "programId": TOKEN,
                    "uiTokenAmount": { "amount": "1000", "decimals": 6 }
                }],
                "postTokenBalances": [
                    {
                        "accountIndex": 0,
                        "mint": mint.to_string(),
                        "owner": atub.to_string(),
                        "programId": TOKEN,
                        "uiTokenAmount": { "amount": "0", "decimals": 6 }
                    },
                    {
                        "accountIndex": 1,
                        "mint": mint.to_string(),
                        "owner": deployer.to_string(),
                        "programId": TOKEN,
                        "uiTokenAmount": { "amount": "1000", "decimals": 6 }
                    }
                ]
            },
            "blockTime": 6
        });
        let out = decode_tx_with(&json, &PackRoster::seeded(), &[deployer]);
        assert!(
            !out.iter()
                .any(|d| matches!(d, Decoded::PackFirstBuy { .. })),
            "cleanup must not enter: {out:?}"
        );
        assert!(
            out.iter().any(|d| matches!(
                d,
                Decoded::PackCleanup { mint: m, deployer: d } if *m == mint && *d == deployer
            )),
            "expected PackCleanup, got {out:?}"
        );
    }

    #[test]
    fn pair_pump_first_buy_is_not_cleanup_when_deployer_sol_increases() {
        let (atub, mo6) = pack_a_pair();
        let mint = pk(9);
        let pool = pk(7);
        let deployer = pk(1);
        let mut json = pack_buy_json(
            mint, pool, atub, mo6, None, None, 13_660_000, 13_290_000, true,
        );
        json["transaction"]["message"]["accountKeys"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!(deployer.to_string()));
        json["meta"]["preBalances"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!(1 * SOL));
        json["meta"]["postBalances"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!(2 * SOL));
        let out = decode_tx_with(&json, &PackRoster::seeded(), &[deployer]);
        assert!(
            !out.iter().any(|d| matches!(d, Decoded::PackCleanup { .. })),
            "pair Pump first-buy must not be PackCleanup just because deployer SOL increased: {out:?}"
        );
        assert!(
            out.iter().any(|d| matches!(
                d,
                Decoded::PackFirstBuy { pack, evidence, .. }
                    if *pack == PackId::A && evidence.mint == mint
            )),
            "expected PackFirstBuy, got {out:?}"
        );
    }

    fn ata_lookup(rows: &[(Pubkey, u64)], wallet: &Pubkey) -> Option<u64> {
        rows.iter().find(|(pk, _)| pk == wallet).map(|(_, n)| *n)
    }
}
