use solana_sdk::pubkey::Pubkey;

pub const DBC: &str = "dbcij3LWUppWqq96dh6gJWwBifmcGfLSB5D4DuSMaqN";
pub const PUMPSWAP: &str = "pAMMBay6oceH9fJKBRHGP5D4bD4sWpmSwMn52FMfXEA";
pub const WSOL: &str = "So11111111111111111111111111111111111111112";
pub const HELPER: &str = "FhVo3mqL8PW5pH5U2CN4XE33DokiyZnUwuGpH2hmHLuM";
/// Official Jito mainnet tip accounts (never-follow).
/// Do **not** replace these with the plan’s truncated `3AVi9…J3n` (does not parse)
/// or the old `…GwdMs` copy — those eight literals were invalid.
pub const JITO_TIPS: &[&str] = &[
    "96gYZGLnJYVFmbjzopPSU6QiEV5fGqZNyN9nmNhvrZU5",
    "HFqU5x63VTqvQss8hp11i4wVV8bD44PvwucfZ2bU7gRe",
    "Cw8CFyM9FkoMi7K7Crf6HNQqf4uEMzpKw6QNghXLvLkY",
    "ADaUMid9yfUytqMBgopwjb2DTLSokTSzL1zt6iGPaS49",
    "DfXygSm4jCyNCybVYYK6DwvWqjKee8pbDmJGcLWNDXjh",
    "ADuUkR4vqLUMWXxW9gh6D6L8pMSawimctcNZ5pGwDcEt",
    "DttWaMuVvTiduZRnguLF7jNxTgiMBZ1hyAumKUiL2KRL",
    "3AVi9Tg9Uo68tJfuvoKvqKNWKkC5wPdSSdeBnizKZ6jT",
];

pub fn never_follow(pk: &Pubkey) -> bool {
    if pk == &solana_sdk::system_program::ID {
        return true;
    }
    let s = pk.to_string();
    s == DBC || s == PUMPSWAP || s == WSOL || s == HELPER || JITO_TIPS.contains(&s.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_and_jito_tips_are_never_follow() {
        assert!(never_follow(&HELPER.parse().unwrap()));
        assert!(never_follow(
            &"96gYZGLnJYVFmbjzopPSU6QiEV5fGqZNyN9nmNhvrZU5"
                .parse()
                .unwrap()
        ));
        assert!(!never_follow(
            &"3g77ujTZbSfrWUzgdM5QTQUYsTk2Ycpqz7UzDykq3yMj"
                .parse()
                .unwrap()
        ));
    }

    #[test]
    fn programs_wsol_and_system_are_never_follow() {
        assert!(never_follow(&DBC.parse().unwrap()));
        assert!(never_follow(&PUMPSWAP.parse().unwrap()));
        assert!(never_follow(&WSOL.parse().unwrap()));
        assert!(never_follow(&solana_sdk::system_program::ID));
        assert_eq!(JITO_TIPS.len(), 8);
        for tip in JITO_TIPS {
            assert!(never_follow(&tip.parse().unwrap()), "{tip}");
        }
    }

    #[test]
    fn jito_tips_pin_official_mainnet_literals() {
        // Plan copies `3AVi9…J3n` / `…GwdMs` were invalid — keep these eight.
        const OFFICIAL: &[&str] = &[
            "96gYZGLnJYVFmbjzopPSU6QiEV5fGqZNyN9nmNhvrZU5",
            "HFqU5x63VTqvQss8hp11i4wVV8bD44PvwucfZ2bU7gRe",
            "Cw8CFyM9FkoMi7K7Crf6HNQqf4uEMzpKw6QNghXLvLkY",
            "ADaUMid9yfUytqMBgopwjb2DTLSokTSzL1zt6iGPaS49",
            "DfXygSm4jCyNCybVYYK6DwvWqjKee8pbDmJGcLWNDXjh",
            "ADuUkR4vqLUMWXxW9gh6D6L8pMSawimctcNZ5pGwDcEt",
            "DttWaMuVvTiduZRnguLF7jNxTgiMBZ1hyAumKUiL2KRL",
            "3AVi9Tg9Uo68tJfuvoKvqKNWKkC5wPdSSdeBnizKZ6jT",
        ];
        assert_eq!(JITO_TIPS, OFFICIAL);
        for tip in JITO_TIPS {
            let _: Pubkey = tip.parse().expect(tip);
        }
        assert!("3AVi9Tg9Uo68tJfuvoKvqkUWQ72WaAzak2nB7KFgJ3n"
            .parse::<Pubkey>()
            .is_err());
    }

    #[test]
    fn pumpswap_is_official_oceh9_program() {
        const OFFICIAL: &str = "pAMMBay6oceH9fJKBRHGP5D4bD4sWpmSwMn52FMfXEA";
        assert_eq!(PUMPSWAP, OFFICIAL);
        let _: Pubkey = PUMPSWAP.parse().expect("PUMPSWAP must parse");
        assert_ne!(
            PUMPSWAP, "pAMMBay6xeYbW5YxwWdA1PdMeUCgrZUWXdh6MxtduG9",
            "null on-chain id from the 21 Aug spec"
        );
    }
}
