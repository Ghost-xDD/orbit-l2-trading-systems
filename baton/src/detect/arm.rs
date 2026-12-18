use solana_sdk::pubkey::Pubkey;

use crate::follow::{FollowState, HotRole};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArmedMint {
    pub mint: Pubkey,
    pub curve: Option<Pubkey>,
    pub launcher: Pubkey,
    pub ts_unix: i64,
}

pub fn should_arm(signer: &Pubkey, follow: &FollowState) -> bool {
    follow
        .hot
        .iter()
        .any(|h| h.pubkey == *signer && matches!(h.role, HotRole::Launcher | HotRole::Pending))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constants::HELPER;
    use crate::follow::seed_launcher;

    fn pk(n: u8) -> Pubkey {
        let mut a = [0u8; 32];
        a[31] = n;
        Pubkey::new_from_array(a)
    }

    #[test]
    fn helper_signer_does_not_arm() {
        let s = seed_launcher(pk(1), 0);
        assert!(!should_arm(&HELPER.parse().unwrap(), &s));
        assert!(should_arm(&pk(1), &s));
    }
}
