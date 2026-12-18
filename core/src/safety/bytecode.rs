use sha2::{Digest, Sha256};

#[derive(Debug, Clone)]
pub enum BytecodeVerdict {
    Clean,
    Dangerous(String),
}

/// Dangerous function selectors (4-byte). Presence in runtime bytecode is a
/// strong signal the owner retains a risky capability. This is a screen, not
/// proof — the revm simulation (Task 6) is the authority on sellability.
///
/// Known blind spots (false negatives) this screen does NOT catch: proxy
/// contracts (EIP-1167 minimal proxy, transparent/UUPS, diamond) whose
/// dangerous logic lives in an unscanned implementation contract, and
/// non-standard or renamed selectors.
const DANGEROUS: &[(&str, [u8; 4])] = &[
    ("mint", [0x40, 0xc1, 0x0f, 0x19]),
    ("setFee", [0x69, 0xfe, 0x0e, 0x2d]),
    ("setTaxes", [0xc6, 0x47, 0xb2, 0x0e]),
    ("pause", [0x84, 0x56, 0xcb, 0x59]),
    ("setBlacklist", [0x15, 0x3b, 0x0d, 0x1e]),
    ("setMaxWallet", [0x5d, 0x00, 0x44, 0xca]),
];

/// SHA-256 fingerprints of known claw-back executable templates, taken over
/// the runtime bytecode with its Solidity CBOR metadata trailer stripped
/// (see [`strip_cbor_metadata`]). Each entry is a single malicious contract
/// template observed live-draining our swapper's exact balance within
/// seconds of a buy (positions #376, #390, #394, #429, #433 —
/// docs/superpowers/specs/2026-07-14-clawback-bytecode-block-design.md).
///
/// The template exposes only standard-looking ERC-20 selectors (no entry in
/// `DANGEROUS` fires on it) but grants a privileged address an allowance
/// bypass, letting it move any holder's balance without approval. Comparing
/// only the executable — not the appended metadata, which differs per
/// deployment/compiler run — catches every redeploy of the same template.
const KNOWN_CLAWBACK_FINGERPRINTS: &[[u8; 32]] = &[[
    0x57, 0x67, 0xb9, 0xfe, 0xf5, 0x5f, 0xb2, 0xb2, 0x8c, 0x1c, 0x95, 0x4c, 0x7b, 0x27, 0x8c, 0xec,
    0x49, 0xa3, 0xca, 0x34, 0x66, 0x37, 0x54, 0x4a, 0x1f, 0x16, 0xed, 0xed, 0x27, 0xc0, 0x1c, 0xf4,
]];

pub fn classify_bytecode(runtime: &[u8]) -> BytecodeVerdict {
    if is_known_clawback_family(runtime) {
        return BytecodeVerdict::Dangerous("known claw-back bytecode family".to_string());
    }
    for (name, sel) in DANGEROUS {
        if contains_selector(runtime, sel) {
            return BytecodeVerdict::Dangerous((*name).to_string());
        }
    }
    BytecodeVerdict::Clean
}

/// Metadata-stripped SHA-256 fingerprint of `runtime`, hex-encoded. Exposed
/// for the reconciliation diagnostic (`execution::log_unknown_clawback_fingerprint`),
/// which logs this for any token that vanishes from the swapper so new
/// claw-back templates can be added to `KNOWN_CLAWBACK_FINGERPRINTS` without
/// needing to re-derive the hash by hand from raw bytecode each time.
pub fn fingerprint_hex(runtime: &[u8]) -> String {
    fingerprint_executable(runtime)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// True if `runtime`'s metadata-stripped executable fingerprint matches a
/// known claw-back template. Comparing the stripped executable (rather than
/// the raw bytes) means a redeploy that only changes the constructor args
/// (name/symbol/supply) or gets recompiled with a different solc build still
/// matches, since neither changes the executable logic.
fn is_known_clawback_family(runtime: &[u8]) -> bool {
    let fingerprint = fingerprint_executable(runtime);
    KNOWN_CLAWBACK_FINGERPRINTS.contains(&fingerprint)
}

/// SHA-256 over `runtime` with any trailing Solidity CBOR metadata removed.
/// Falls back to hashing the full, unstripped bytecode when the trailer
/// doesn't look like valid Solidity metadata — a parse failure must never
/// cause a false match, only a missed one.
fn fingerprint_executable(runtime: &[u8]) -> [u8; 32] {
    let executable = strip_cbor_metadata(runtime).unwrap_or(runtime);
    let mut hasher = Sha256::new();
    hasher.update(executable);
    hasher.finalize().into()
}

/// Strips the CBOR metadata Solidity appends to deployed bytecode. The final
/// two bytes of `code` encode the big-endian length of the metadata blob
/// that immediately precedes them; the blob itself is expected to be a CBOR
/// map (1 or 2 entries: some combination of `ipfs`/`bzzr0`/`bzzr1`/`solc`),
/// so the byte just before the length starts with `0xa1` or `0xa2`.
///
/// Returns `None` (rather than guessing) when the length is inconsistent
/// with the code size or the expected CBOR map header is absent, so callers
/// can conservatively fall back to hashing the whole blob instead of
/// stripping something that isn't actually metadata.
fn strip_cbor_metadata(code: &[u8]) -> Option<&[u8]> {
    if code.len() < 2 {
        return None;
    }
    let len_bytes = &code[code.len() - 2..];
    let meta_len = u16::from_be_bytes([len_bytes[0], len_bytes[1]]) as usize;
    let trailer_len = meta_len.checked_add(2)?;
    if trailer_len == 0 || trailer_len > code.len() {
        return None;
    }
    let meta_start = code.len() - trailer_len;
    match code.get(meta_start) {
        Some(0xa1) | Some(0xa2) => Some(&code[..meta_start]),
        _ => None,
    }
}

/// Matches a selector only where it follows the PUSH4 opcode (0x63), i.e. in
/// the Solidity function dispatcher, rather than anywhere in the blob. This
/// avoids false positives from incidental 4-byte sequences (embedded
/// constants, immutables, trailing CBOR metadata). It is still a heuristic
/// screen, not proof — see the note on DANGEROUS.
fn contains_selector(code: &[u8], sel: &[u8; 4]) -> bool {
    code.windows(5).any(|w| w[0] == 0x63 && &w[1..5] == sel)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a fake "deployed bytecode" blob: `executable` followed by a
    /// syntactically valid two-entry CBOR metadata trailer (`0xa2 ...`) whose
    /// length matches what the final two bytes claim — mirroring real
    /// solc output closely enough to exercise `strip_cbor_metadata`.
    fn with_metadata(executable: &[u8], metadata_filler: &[u8]) -> Vec<u8> {
        let mut meta = vec![0xa2];
        meta.extend_from_slice(metadata_filler);
        let mut out = executable.to_vec();
        out.extend_from_slice(&meta);
        out.extend_from_slice(&(meta.len() as u16).to_be_bytes());
        out
    }

    #[test]
    fn strip_cbor_metadata_removes_trailer() {
        let executable = b"EXECUTABLE_BYTES_HERE".to_vec();
        let full = with_metadata(&executable, b"solc-metadata-blob");
        assert_eq!(strip_cbor_metadata(&full), Some(executable.as_slice()));
    }

    #[test]
    fn strip_cbor_metadata_rejects_bad_length() {
        // Length field claims more bytes than exist in the blob.
        let code = vec![0x01, 0x02, 0xff, 0xff];
        assert_eq!(strip_cbor_metadata(&code), None);
    }

    #[test]
    fn strip_cbor_metadata_rejects_missing_cbor_header() {
        // Length is internally consistent, but the byte before it isn't a
        // CBOR map(1)/map(2) header, so this isn't real Solidity metadata.
        let mut code = vec![0xAB, 0xCD, 0xEF];
        code.extend_from_slice(&3u16.to_be_bytes());
        assert_eq!(strip_cbor_metadata(&code), None);
    }

    #[test]
    fn strip_cbor_metadata_handles_short_input() {
        assert_eq!(strip_cbor_metadata(&[]), None);
        assert_eq!(strip_cbor_metadata(&[0x01]), None);
    }

    #[test]
    fn known_family_exact_bytes_rejected() {
        // Reconstruct a blob whose *stripped* executable hashes to the known
        // fingerprint by using the real executable-length marker recorded
        // for the live #429 token (KITTYCOIN): 4995 bytes of executable.
        // We can't recompute the real executable here without the original
        // contract, so instead this test locks in the byte-for-byte
        // regression fixture captured from mainnet, exercised below.
        let runtime = clawback_fixture();
        assert!(
            matches!(classify_bytecode(&runtime), BytecodeVerdict::Dangerous(r) if r == "known claw-back bytecode family")
        );
    }

    #[test]
    fn known_family_with_different_metadata_still_rejected() {
        let mut runtime = clawback_fixture();
        // Swap the trailing metadata for a different (still well-formed)
        // blob, simulating a recompile with a different solc build/IPFS
        // hash. The executable prefix — and therefore the fingerprint — is
        // unchanged, so this must still be rejected.
        let meta_len =
            u16::from_be_bytes([runtime[runtime.len() - 2], runtime[runtime.len() - 1]]) as usize;
        let exec_len = runtime.len() - meta_len - 2;
        let executable = runtime[..exec_len].to_vec();
        runtime = with_metadata(
            &executable,
            b"a totally different compiler run's metadata bytes!!",
        );
        assert!(
            matches!(classify_bytecode(&runtime), BytecodeVerdict::Dangerous(r) if r == "known claw-back bytecode family")
        );
    }

    #[test]
    fn ordinary_erc20_like_bytecode_stays_clean() {
        // No dangerous selectors, no match against the claw-back fingerprint.
        let runtime = with_metadata(b"totally ordinary erc20 dispatcher bytes", b"solc-normal");
        assert!(matches!(
            classify_bytecode(&runtime),
            BytecodeVerdict::Clean
        ));
    }

    #[test]
    fn dangerous_selector_screen_still_works() {
        // 0x845 6cb59 = pause() selector, preceded by PUSH4 (0x63).
        let mut runtime = vec![0x60, 0x00, 0x63, 0x84, 0x56, 0xcb, 0x59, 0x14];
        runtime.extend_from_slice(b"padding to avoid tiny-input edge cases");
        assert!(
            matches!(classify_bytecode(&runtime), BytecodeVerdict::Dangerous(r) if r == "pause")
        );
    }

    /// Byte-for-byte deployed bytecode of the KITTYCOIN claw-back contract
    /// (token `0x75d3b5bccc676a31a0e12c1768da8c1ef5c8d8a8`, position #429),
    /// captured from Blockscout on 2026-07-14. Its metadata-stripped SHA-256
    /// is the fingerprint recorded in `KNOWN_CLAWBACK_FINGERPRINTS`.
    fn clawback_fixture() -> Vec<u8> {
        hex_decode(include_str!("clawback_fixture_hex.txt").trim())
    }

    fn hex_decode(s: &str) -> Vec<u8> {
        let s = s.strip_prefix("0x").unwrap_or(s);
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex fixture"))
            .collect()
    }
}
