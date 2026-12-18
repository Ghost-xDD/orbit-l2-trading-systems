use solana_sdk::pubkey::Pubkey;

use crate::constants::WSOL;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PoolOp {
    CreatePool { mint: Pubkey, pool: Pubkey },
    Withdraw { pool: Pubkey },
    Other,
}

pub fn anchor_disc(ix_name: &str) -> [u8; 8] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"global:");
    h.update(ix_name.as_bytes());
    let digest = h.finalize();
    let mut out = [0u8; 8];
    out.copy_from_slice(&digest[..8]);
    out
}

pub fn classify_pumpswap(data: &[u8], accounts: &[Pubkey]) -> PoolOp {
    if data.len() < 8 {
        return PoolOp::Other;
    }
    let disc = &data[..8];
    if disc == anchor_disc("create_pool") {
        let Some(&pool) = accounts.first() else {
            return PoolOp::Other;
        };
        let Some(mint) = non_wsol_mint(accounts) else {
            return PoolOp::Other;
        };
        PoolOp::CreatePool { mint, pool }
    } else if disc == anchor_disc("withdraw") {
        match accounts.first() {
            Some(&pool) => PoolOp::Withdraw { pool },
            None => PoolOp::Other,
        }
    } else if disc == anchor_disc("buy") || disc == anchor_disc("sell") {
        PoolOp::Other
    } else {
        PoolOp::Other
    }
}

fn non_wsol_mint(accounts: &[Pubkey]) -> Option<Pubkey> {
    let wsol: Pubkey = WSOL.parse().ok()?;
    // PumpSwap create_pool IDL: [0] pool, [3] base_mint, [4] quote_mint.
    if accounts.len() > 4 {
        for a in [accounts[3], accounts[4]] {
            if a != wsol {
                return Some(a);
            }
        }
    }
    accounts.iter().skip(1).copied().find(|a| *a != wsol)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn create_pool_disc_is_eight_bytes_and_stable() {
        let mut h = Sha256::new();
        h.update(b"global:create_pool");
        let digest = h.finalize();
        let mut expected = [0u8; 8];
        expected.copy_from_slice(&digest[..8]);

        let got = anchor_disc("create_pool");
        assert_eq!(got.len(), 8);
        assert_eq!(got, expected);
    }
}
