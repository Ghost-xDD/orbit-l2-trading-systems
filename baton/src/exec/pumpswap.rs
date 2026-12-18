use solana_sdk::instruction::{AccountMeta, Instruction};
use solana_sdk::pubkey::Pubkey;
use solana_sdk::system_instruction;
use solana_sdk::system_program;

use crate::constants::{PUMPSWAP, WSOL};
use crate::detect::ix::anchor_disc;

pub const TOKEN_PROGRAM: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";
pub const TOKEN_2022_PROGRAM: &str = "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb";
const ATA_PROGRAM: &str = "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL";
const FEE_PROGRAM: &str = "pfeeUxB6jkeY1Hxd7CsFCAjcbHA9rWtchMGdZ6VojVZ";
/// One of PumpSwap's eight shared trailing fee recipients. Tx 35uU… used
/// this recipient, proving the account layout on current mainnet.
const SWAP_FEE_RECIPIENT: &str = "A7hAgCzFw14fejgCp387JUJRMNyz4j89JKnhtKU8piqW";

pub const DEFAULT_TOKEN_DECIMALS: u8 = 6;

/// Full mint/vault context loaded from the pool. Both orientations are valid:
/// canonical is meme/WSOL; inverted is WSOL/meme.
#[derive(Debug, Clone)]
pub struct PumpSwapCtx {
    pub base_mint: Pubkey,
    pub quote_mint: Pubkey,
    pub pool_base_ata: Pubkey,
    pub pool_quote_ata: Pubkey,
    pub coin_creator: Pubkey,
    pub protocol_fee_recipient: Pubkey,
    pub base_token_program: Pubkey,
    pub quote_token_program: Pubkey,
}

impl PumpSwapCtx {
    pub fn for_test() -> Self {
        Self {
            base_mint: pk_byte(3),
            quote_mint: wsol_mint(),
            pool_base_ata: pk_byte(10),
            pool_quote_ata: pk_byte(11),
            coin_creator: pk_byte(12),
            protocol_fee_recipient: pk_byte(13),
            base_token_program: token_program(),
            quote_token_program: token_program(),
        }
    }
}

fn pk_byte(n: u8) -> Pubkey {
    let mut a = [0u8; 32];
    a[31] = n;
    Pubkey::new_from_array(a)
}

/// Haircut 0.50 like pons-grad 50% slippage helper:
/// `tokens * last_mark.max(entry) * (1 - haircut)` in SOL, then lamports.
/// `tokens` and mark are whole-token units (SOL per whole token).
pub fn min_out_lamports(last_mark: f64, entry: f64, tokens: f64, haircut: f64) -> u64 {
    let sol = tokens * last_mark.max(entry) * (1.0 - haircut);
    if !sol.is_finite() || sol < 0.0 {
        return 0;
    }
    crate::config::lamports(sol)
}

/// `quote_raw` is WSOL lamports; `base_raw` is the base vault amount.
/// Returns SOL per whole token.
pub fn mark_sol_per_whole_token(quote_raw: u64, base_raw: u64, base_decimals: u8) -> Option<f64> {
    if base_raw == 0 {
        return None;
    }
    let quote_sol = quote_raw as f64 / 1_000_000_000.0;
    let whole = base_raw as f64 / 10f64.powi(i32::from(base_decimals));
    if !whole.is_finite() || whole <= 0.0 {
        return None;
    }
    let mark = quote_sol / whole;
    mark.is_finite().then_some(mark)
}

/// Convert a human/whole token amount to the raw u64 `sell` expects.
pub fn whole_tokens_to_raw(tokens: f64, decimals: u8) -> u64 {
    if !tokens.is_finite() || tokens <= 0.0 {
        return 0;
    }
    let scale = 10f64.powi(i32::from(decimals));
    let raw = tokens * scale;
    if !raw.is_finite() || raw <= 0.0 {
        return 0;
    }
    // Floor, never round: Close/flatten of a leftover after TP/metro peels
    // can be 0.5–1 raw above the ATA (`18294.4209028` → 18294420903 vs
    // wallet 18294420902). Rounding overshoots and the token program
    // rejects the sell.
    raw.floor() as u64
}

pub fn token_program() -> Pubkey {
    TOKEN_PROGRAM.parse().expect("token program")
}

pub fn token_2022_program() -> Pubkey {
    TOKEN_2022_PROGRAM.parse().expect("token 2022")
}

pub fn ata_program() -> Pubkey {
    ATA_PROGRAM.parse().expect("ata program")
}

pub fn fee_program() -> Pubkey {
    FEE_PROGRAM.parse().expect("fee program")
}

pub fn swap_fee_recipient() -> Pubkey {
    SWAP_FEE_RECIPIENT.parse().expect("PumpSwap fee recipient")
}

pub fn wsol_ata(owner: &Pubkey) -> Pubkey {
    associated_token_address(owner, &wsol_mint())
}

pub fn associated_token_address(owner: &Pubkey, mint: &Pubkey) -> Pubkey {
    associated_token_address_for_program(owner, mint, &token_program())
}

pub fn associated_token_address_for_program(
    owner: &Pubkey,
    mint: &Pubkey,
    token_program: &Pubkey,
) -> Pubkey {
    Pubkey::find_program_address(
        &[owner.as_ref(), token_program.as_ref(), mint.as_ref()],
        &ata_program(),
    )
    .0
}

pub fn pumpswap_id() -> Pubkey {
    PUMPSWAP.parse().expect("PUMPSWAP")
}

pub fn wsol_mint() -> Pubkey {
    WSOL.parse().expect("WSOL")
}

pub const UNSUPPORTED_POOL: &str = "unsupported_pool";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolOrientation {
    /// base = meme, quote = WSOL — `buy_exact_quote_in` as we build it.
    Canonical,
    /// base = WSOL, quote = meme — buying the meme is not our buy ix.
    Inverted,
    Unknown,
}

pub fn pool_orientation_from_mints(base: Pubkey, quote: Pubkey) -> PoolOrientation {
    let wsol = wsol_mint();
    if quote == wsol && base != wsol {
        PoolOrientation::Canonical
    } else if base == wsol && quote != wsol {
        PoolOrientation::Inverted
    } else {
        PoolOrientation::Unknown
    }
}

pub fn is_unsupported_pool_err(err: &anyhow::Error) -> bool {
    format!("{err:#}").contains(UNSUPPORTED_POOL)
}

/// SOL-per-whole-token. Canonical: quote vault is WSOL, base vault is meme.
/// Inverted: base vault is WSOL, quote vault is meme.
pub fn mark_sol_per_whole_token_oriented(
    quote_raw: u64,
    base_raw: u64,
    token_decimals: u8,
    orientation: PoolOrientation,
) -> Option<f64> {
    match orientation {
        PoolOrientation::Canonical => mark_sol_per_whole_token(quote_raw, base_raw, token_decimals),
        PoolOrientation::Inverted => mark_sol_per_whole_token(base_raw, quote_raw, token_decimals),
        PoolOrientation::Unknown => None,
    }
}

pub fn global_config() -> Pubkey {
    Pubkey::find_program_address(&[b"global_config"], &pumpswap_id()).0
}

pub fn event_authority() -> Pubkey {
    Pubkey::find_program_address(&[b"__event_authority"], &pumpswap_id()).0
}

pub fn coin_creator_vault_authority(coin_creator: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(&[b"creator_vault", coin_creator.as_ref()], &pumpswap_id()).0
}

pub fn global_volume_accumulator() -> Pubkey {
    Pubkey::find_program_address(&[b"global_volume_accumulator"], &pumpswap_id()).0
}

pub fn user_volume_accumulator(user: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(&[b"user_volume_accumulator", user.as_ref()], &pumpswap_id()).0
}

pub fn fee_config() -> Pubkey {
    Pubkey::find_program_address(&[b"fee_config", pumpswap_id().as_ref()], &fee_program()).0
}

pub fn build_buy_ix(
    user: Pubkey,
    pool: Pubkey,
    _mint: Pubkey,
    lamports_in: u64,
    ctx: &PumpSwapCtx,
) -> Instruction {
    build_buy_exact_quote_in_ix(user, pool, lamports_in, 1, ctx)
}

/// Spend an exact amount of the pool's quote mint and receive its base mint.
/// Canonical entry and inverted exit both use this instruction.
pub fn build_buy_exact_quote_in_ix(
    user: Pubkey,
    pool: Pubkey,
    spendable_quote_in: u64,
    min_base_out: u64,
    ctx: &PumpSwapCtx,
) -> Instruction {
    Instruction {
        program_id: pumpswap_id(),
        accounts: swap_accounts(user, pool, ctx, true),
        data: encode_buy(spendable_quote_in, min_base_out),
    }
}

pub fn build_sell_ix(
    user: Pubkey,
    pool: Pubkey,
    _mint: Pubkey,
    tokens: u64,
    min_out: u64,
    ctx: &PumpSwapCtx,
) -> Instruction {
    build_sell_base_ix(user, pool, tokens, min_out, ctx)
}

/// Spend an exact amount of the pool's base mint and receive its quote mint.
/// Canonical exit and inverted entry both use this instruction.
pub fn build_sell_base_ix(
    user: Pubkey,
    pool: Pubkey,
    base_amount_in: u64,
    min_quote_out: u64,
    ctx: &PumpSwapCtx,
) -> Instruction {
    Instruction {
        program_id: pumpswap_id(),
        accounts: swap_accounts(user, pool, ctx, false),
        data: encode_sell(base_amount_in, min_quote_out),
    }
}

pub fn create_ata_idempotent_ix(
    payer: Pubkey,
    owner: Pubkey,
    mint: Pubkey,
    token_program: Pubkey,
) -> Instruction {
    let ata = associated_token_address_for_program(&owner, &mint, &token_program);
    Instruction {
        program_id: ata_program(),
        accounts: vec![
            AccountMeta::new(payer, true),
            AccountMeta::new(ata, false),
            AccountMeta::new_readonly(owner, false),
            AccountMeta::new_readonly(mint, false),
            AccountMeta::new_readonly(system_program::ID, false),
            AccountMeta::new_readonly(token_program, false),
        ],
        data: vec![1],
    }
}

pub fn wrap_wsol_ixs(owner: Pubkey, lamports: u64) -> Vec<Instruction> {
    let ata = wsol_ata(&owner);
    vec![
        create_ata_idempotent_ix(owner, owner, wsol_mint(), token_program()),
        system_instruction::transfer(&owner, &ata, lamports),
        Instruction {
            program_id: token_program(),
            accounts: vec![AccountMeta::new(ata, false)],
            data: vec![17],
        },
    ]
}

pub fn close_wsol_ix(owner: Pubkey) -> Instruction {
    Instruction {
        program_id: token_program(),
        accounts: vec![
            AccountMeta::new(wsol_ata(&owner), false),
            AccountMeta::new(owner, false),
            AccountMeta::new_readonly(owner, true),
        ],
        data: vec![9],
    }
}

fn encode_buy(spendable_quote_in: u64, min_base_out: u64) -> Vec<u8> {
    let mut data = Vec::with_capacity(25);
    data.extend_from_slice(&anchor_disc("buy_exact_quote_in"));
    data.extend_from_slice(&spendable_quote_in.to_le_bytes());
    data.extend_from_slice(&min_base_out.to_le_bytes());
    data.push(0); // track_volume OptionBool: None
    data
}

fn encode_sell(tokens: u64, min_out: u64) -> Vec<u8> {
    let mut data = Vec::with_capacity(24);
    data.extend_from_slice(&anchor_disc("sell"));
    data.extend_from_slice(&tokens.to_le_bytes());
    data.extend_from_slice(&min_out.to_le_bytes());
    data
}

/// Current PumpSwap fixed IDL accounts plus the two mandatory trailing
/// fee-recipient accounts. `buy_exact_quote_in` = 25; `sell` = 23.
fn swap_accounts(user: Pubkey, pool: Pubkey, ctx: &PumpSwapCtx, is_buy: bool) -> Vec<AccountMeta> {
    let user_base =
        associated_token_address_for_program(&user, &ctx.base_mint, &ctx.base_token_program);
    let user_quote =
        associated_token_address_for_program(&user, &ctx.quote_mint, &ctx.quote_token_program);
    let vault_authority = coin_creator_vault_authority(&ctx.coin_creator);
    let creator_ata = associated_token_address_for_program(
        &vault_authority,
        &ctx.quote_mint,
        &ctx.quote_token_program,
    );
    let fee_ata = associated_token_address_for_program(
        &ctx.protocol_fee_recipient,
        &ctx.quote_mint,
        &ctx.quote_token_program,
    );

    let mut accounts = vec![
        AccountMeta::new(pool, false),
        AccountMeta::new(user, true),
        AccountMeta::new_readonly(global_config(), false),
        AccountMeta::new_readonly(ctx.base_mint, false),
        AccountMeta::new_readonly(ctx.quote_mint, false),
        AccountMeta::new(user_base, false),
        AccountMeta::new(user_quote, false),
        AccountMeta::new(ctx.pool_base_ata, false),
        AccountMeta::new(ctx.pool_quote_ata, false),
        AccountMeta::new_readonly(ctx.protocol_fee_recipient, false),
        AccountMeta::new(fee_ata, false),
        AccountMeta::new_readonly(ctx.base_token_program, false),
        AccountMeta::new_readonly(ctx.quote_token_program, false),
        AccountMeta::new_readonly(system_program::ID, false),
        AccountMeta::new_readonly(ata_program(), false),
        AccountMeta::new_readonly(event_authority(), false),
        AccountMeta::new_readonly(pumpswap_id(), false),
        AccountMeta::new(creator_ata, false),
        AccountMeta::new_readonly(vault_authority, false),
    ];
    if is_buy {
        accounts.push(AccountMeta::new_readonly(
            global_volume_accumulator(),
            false,
        ));
        accounts.push(AccountMeta::new(user_volume_accumulator(&user), false));
    }
    accounts.push(AccountMeta::new_readonly(fee_config(), false));
    accounts.push(AccountMeta::new_readonly(fee_program(), false));
    let swap_fee_recipient = swap_fee_recipient();
    let swap_fee_ata = associated_token_address_for_program(
        &swap_fee_recipient,
        &ctx.quote_mint,
        &ctx.quote_token_program,
    );
    accounts.push(AccountMeta::new_readonly(swap_fee_recipient, false));
    accounts.push(AccountMeta::new(swap_fee_ata, false));
    accounts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::lamports;

    fn pk(n: u8) -> Pubkey {
        pk_byte(n)
    }

    #[test]
    fn min_out_uses_max_of_last_mark_and_entry() {
        // 1000 whole tokens * 0.002 SOL * (1 - 0.50) = 1 SOL
        assert_eq!(min_out_lamports(0.002, 0.001, 1000.0, 0.50), lamports(1.0));
        // last_mark below entry → 1000 * 0.001 * 0.50 = 0.5 SOL
        assert_eq!(min_out_lamports(0.0005, 0.001, 1000.0, 0.50), lamports(0.5));
    }

    #[test]
    fn mark_is_sol_per_whole_token() {
        // 85 SOL in the quote vault, 1_000_000 whole tokens at 6 decimals.
        let quote = 85_000_000_000u64;
        let base = 1_000_000_000_000u64;
        let mark = mark_sol_per_whole_token(quote, base, 6).unwrap();
        assert!((mark - 0.000085).abs() < 1e-12, "{mark}");
    }

    #[test]
    fn whole_tokens_to_raw_uses_decimals() {
        assert_eq!(whole_tokens_to_raw(1.0, 6), 1_000_000);
        assert_eq!(whole_tokens_to_raw(0.5, 6), 500_000);
        assert_eq!(whole_tokens_to_raw(100.0, 6), 100_000_000);
        assert_eq!(whole_tokens_to_raw(1.0, 9), 1_000_000_000);
        assert_eq!(whole_tokens_to_raw(0.0, 6), 0);
        assert_eq!(whole_tokens_to_raw(-1.0, 6), 0);
        assert_eq!(whole_tokens_to_raw(1.0, DEFAULT_TOKEN_DECIMALS), 1_000_000);
        // Live leftover after two metro peels: round() asked for 1 raw more
        // than the ATA and Close failed with sell_fail.
        assert_eq!(whole_tokens_to_raw(18_294.420_902_8, 6), 18_294_420_902);
        assert_eq!(
            whole_tokens_to_raw(18_294.420_902_5, 6),
            18_294_420_902,
            "must not round 0.5 raw up"
        );
    }

    #[test]
    fn buy_ix_uses_buy_exact_quote_in_and_full_idl() {
        let user = pk(1);
        let pool = pk(2);
        let mint = pk(3);
        let lamports_in = 500_000_000u64;
        let ctx = PumpSwapCtx::for_test();
        let ix = build_buy_ix(user, pool, mint, lamports_in, &ctx);
        assert_eq!(ix.program_id, pumpswap_id());
        assert_eq!(&ix.data[..8], &anchor_disc("buy_exact_quote_in"));
        assert_eq!(&ix.data[8..16], &lamports_in.to_le_bytes());
        assert_ne!(&ix.data[..8], &anchor_disc("buy"));
        assert_ne!(&ix.data[8..16], &1u64.to_le_bytes());
        assert_eq!(ix.accounts.len(), 25);
        assert!(ix.accounts.iter().any(|a| a.pubkey == wsol_mint()));
        assert!(ix.accounts.iter().any(|a| a.pubkey == wsol_ata(&user)));
        assert!(ix.accounts.iter().any(|a| a.pubkey == global_config()));
        assert!(ix.accounts.iter().any(|a| a.pubkey == event_authority()));
        assert!(ix.accounts.iter().any(|a| a.pubkey == fee_program()));
        assert!(ix
            .accounts
            .iter()
            .any(|a| a.pubkey == ctx.protocol_fee_recipient));
        assert!(ix.accounts.iter().any(|a| a.pubkey == ctx.pool_base_ata));
        assert!(ix.accounts.iter().any(|a| a.pubkey == ctx.pool_quote_ata));
        assert!(ix.accounts.iter().any(|a| a.pubkey == token_program()));
        assert!(ix.accounts.iter().any(|a| a.pubkey == system_program::ID));
    }

    #[test]
    fn sell_ix_uses_sell_disc_and_full_idl() {
        let user = pk(1);
        let pool = pk(2);
        let mint = pk(3);
        let ctx = PumpSwapCtx::for_test();
        let ix = build_sell_ix(user, pool, mint, 42, 1_000_000, &ctx);
        assert_eq!(ix.program_id, pumpswap_id());
        assert_eq!(&ix.data[..8], &anchor_disc("sell"));
        assert_eq!(ix.accounts.len(), 23);
        assert!(ix.accounts.iter().any(|a| a.pubkey == wsol_ata(&user)));
        assert!(ix.accounts.iter().any(|a| a.pubkey == global_config()));
        assert!(ix.accounts.iter().any(|a| a.pubkey == event_authority()));
    }

    #[test]
    fn token_2022_ata_uses_tokenz_in_seeds() {
        let user = pk(1);
        let mint = pk(3);
        let tokenz = token_2022_program();
        let ata = associated_token_address_for_program(&user, &mint, &tokenz);
        assert_ne!(ata, associated_token_address(&user, &mint));
        let mut ctx = PumpSwapCtx::for_test();
        ctx.base_token_program = tokenz;
        let ix = build_buy_ix(user, pk(2), mint, 1, &ctx);
        assert_eq!(ix.accounts[5].pubkey, ata);
        assert_eq!(ix.accounts[11].pubkey, tokenz);
        assert_eq!(ix.accounts[12].pubkey, token_program());
    }

    #[test]
    fn referenced_inverted_buy_is_sell_of_wsol_base() {
        let user: Pubkey = "12Rzw9CS8XFAwmL93UzKUE8toM1ALSwybAqUVjsjgzeK"
            .parse()
            .unwrap();
        let pool: Pubkey = "2tMFFmzTJ1VEgAoGYPejbrHWYuWXGqakCu3HvMpWR6vW"
            .parse()
            .unwrap();
        let meme: Pubkey = "ALAsGUCCUC6YemESZuojNa3SVeJcB7ptUMRhDX8xhPa"
            .parse()
            .unwrap();
        let ctx = PumpSwapCtx {
            base_mint: wsol_mint(),
            quote_mint: meme,
            pool_base_ata: "AXsr5fHsDXjGDSJJcR4PQLKVHaVSXTDzAYaEupP1irM4"
                .parse()
                .unwrap(),
            pool_quote_ata: "FJh697s5Zyybr3gdaaFy79niSbjFCx9KfHVcRwWsTgPU"
                .parse()
                .unwrap(),
            coin_creator: Pubkey::default(),
            protocol_fee_recipient: "JCRGumoE9Qi5BBgULTgdgTLjSgkCMSbF62ZZfGs84JeU"
                .parse()
                .unwrap(),
            base_token_program: token_program(),
            quote_token_program: token_program(),
        };

        // Tx 35uU… used PumpSwap `sell(10 SOL raw, min_out=0)` on
        // base=WSOL, quote=meme, then the current two fee-recipient accounts.
        let ix = build_sell_base_ix(user, pool, 10_000_000_000, 0, &ctx);
        assert_eq!(&ix.data[..8], &anchor_disc("sell"));
        assert_eq!(&ix.data[8..16], &10_000_000_000u64.to_le_bytes());
        assert_eq!(&ix.data[16..24], &0u64.to_le_bytes());
        assert_eq!(ix.accounts.len(), 23);
        let expected = [
            "2tMFFmzTJ1VEgAoGYPejbrHWYuWXGqakCu3HvMpWR6vW",
            "12Rzw9CS8XFAwmL93UzKUE8toM1ALSwybAqUVjsjgzeK",
            "ADyA8hdefvWN2dbGGWFotbzWxrAvLW83WG6QCVXvJKqw",
            "So11111111111111111111111111111111111111112",
            "ALAsGUCCUC6YemESZuojNa3SVeJcB7ptUMRhDX8xhPa",
            "G1AYApT46JdhmZ7DyTv9gWpPsdchcgaF6LhPKh3rgnzo",
            "F371PSyeWqEXLDMZqexiEYgFxtG8JtRAj47FTvWdFqdp",
            "AXsr5fHsDXjGDSJJcR4PQLKVHaVSXTDzAYaEupP1irM4",
            "FJh697s5Zyybr3gdaaFy79niSbjFCx9KfHVcRwWsTgPU",
            "JCRGumoE9Qi5BBgULTgdgTLjSgkCMSbF62ZZfGs84JeU",
            "7UBvNtmz4WgEgmH4T76RAYjouvG8CyNPMRwzuJ3sgyiD",
            "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA",
            "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA",
            "11111111111111111111111111111111",
            "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL",
            "GS4CU59F31iL7aR2Q8zVS8DRrcRnXX1yjQ66TqNVQnaR",
            "pAMMBay6oceH9fJKBRHGP5D4bD4sWpmSwMn52FMfXEA",
            "FR5mb9Uxcce9GHc7Nkqxw7eC727G8b4AwAJU8pN5uwFn",
            "8N3GDaZ2iwN65oxVatKTLPNooAVUJTbfiVJ1ahyqwjSk",
            "5PHirr8joyTMp9JMm6nW7hNDVyEYdkzDqazxPD7RaTjx",
            "pfeeUxB6jkeY1Hxd7CsFCAjcbHA9rWtchMGdZ6VojVZ",
            "A7hAgCzFw14fejgCp387JUJRMNyz4j89JKnhtKU8piqW",
            "F2276P2GVJWL69YLKUmxZqg1ettgBuf14xvN2rzjJBEw",
        ];
        assert_eq!(
            ix.accounts
                .iter()
                .map(|meta| meta.pubkey.to_string())
                .collect::<Vec<_>>(),
            expected
        );
    }

    #[test]
    fn inverted_exit_buys_wsol_base_with_meme_quote() {
        let user = pk(1);
        let pool = pk(2);
        let meme = pk(9);
        let mut ctx = PumpSwapCtx::for_test();
        ctx.base_mint = wsol_mint();
        ctx.quote_mint = meme;
        let ix = build_buy_exact_quote_in_ix(user, pool, 42_000_000, 1_000_000, &ctx);
        assert_eq!(&ix.data[..8], &anchor_disc("buy_exact_quote_in"));
        assert_eq!(&ix.data[8..16], &42_000_000u64.to_le_bytes());
        assert_eq!(&ix.data[16..24], &1_000_000u64.to_le_bytes());
        assert_eq!(ix.accounts.len(), 25);
        assert_eq!(ix.accounts[3].pubkey, wsol_mint());
        assert_eq!(ix.accounts[4].pubkey, meme);
        assert_eq!(ix.accounts[5].pubkey, wsol_ata(&user));
        assert_eq!(
            ix.accounts[6].pubkey,
            associated_token_address_for_program(&user, &meme, &token_program())
        );
    }

    #[test]
    fn wrap_create_ata_and_close_are_present() {
        let user = pk(1);
        let mint = pk(3);
        let wrap = wrap_wsol_ixs(user, 500_000_000);
        assert_eq!(wrap.len(), 3);
        assert_eq!(wrap[0].program_id, ata_program());
        assert_eq!(wrap[1].program_id, system_program::ID);
        let create = create_ata_idempotent_ix(user, user, mint, token_2022_program());
        assert_eq!(create.program_id, ata_program());
        assert_eq!(
            create.accounts[1].pubkey,
            associated_token_address_for_program(&user, &mint, &token_2022_program())
        );
        assert_eq!(close_wsol_ix(user).program_id, token_program());
    }

    #[test]
    fn wsol_base_meme_quote_is_inverted() {
        let wsol = wsol_mint();
        let meme = pk(9);
        assert_eq!(
            pool_orientation_from_mints(meme, wsol),
            PoolOrientation::Canonical
        );
        assert_eq!(
            pool_orientation_from_mints(wsol, meme),
            PoolOrientation::Inverted
        );
        assert_eq!(
            pool_orientation_from_mints(pk(1), pk(2)),
            PoolOrientation::Unknown
        );
        let quote = 85_000_000_000u64;
        let base = 1_000_000_000_000u64;
        let canonical =
            mark_sol_per_whole_token_oriented(quote, base, 6, PoolOrientation::Canonical).unwrap();
        let inverted =
            mark_sol_per_whole_token_oriented(base, quote, 6, PoolOrientation::Inverted).unwrap();
        assert!((canonical - 0.000085).abs() < 1e-12, "{canonical}");
        assert!((inverted - 0.000085).abs() < 1e-12, "{inverted}");
    }
}
