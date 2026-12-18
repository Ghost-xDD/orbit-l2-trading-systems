//! Laptop stage bench for the fire path. Every test here is `#[ignore]`: run by hand
//! in release mode, never in CI. Absolutes are Apple-silicon numbers; only the
//! before/after ratios transfer to the Graviton box.
//!
//!     cd mirror && cargo test --release --lib bench_ -- --ignored --nocapture

use crate::bench::percentile_ns;

pub(crate) fn report(label: &str, samples: &mut Vec<u64>) {
    samples.sort_unstable();
    println!(
        "{label:<48} p50_us={:>8.1} p90_us={:>8.1} p99_us={:>8.1} min_us={:>8.1} n={}",
        percentile_ns(samples, 50.0) as f64 / 1000.0,
        percentile_ns(samples, 90.0) as f64 / 1000.0,
        percentile_ns(samples, 99.0) as f64 / 1000.0,
        samples.first().copied().unwrap_or(0) as f64 / 1000.0,
        samples.len()
    );
}

#[cfg(test)]
mod tests {
    use super::report;
    use crate::recover::peek_call;
    use crate::sign::sign_call;
    use crate::types::Call;
    use alloy::primitives::{Address, U256};
    use alloy::signers::local::PrivateKeySigner;
    use std::time::Instant;

    const ANVIL_0: &str = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
    const N: usize = 2000;

    fn elon_call() -> Call {
        Call {
            to: Address::repeat_byte(0x51),
            value: U256::ZERO,
            calldata: include_bytes!("../testdata/e492_elon.bin").to_vec(),
        }
    }

    #[test]
    #[ignore]
    fn bench_sign_backends() {
        use crate::sign::sign_call_hashed_with;
        let signer: PrivateKeySigner = ANVIL_0.parse().unwrap();
        let call = elon_call();
        let mut alloy = Vec::with_capacity(N);
        let mut fast = Vec::with_capacity(N);
        for i in 0..N as u64 {
            let t = Instant::now();
            let (a, _) =
                sign_call_hashed_with(&signer, i, &call, 400_000, 1_019_902_500, |_, _| None);
            alloy.push(t.elapsed().as_nanos() as u64);
            let t = Instant::now();
            let b = sign_call(&signer, i, &call, 400_000, 1_019_902_500);
            fast.push(t.elapsed().as_nanos() as u64);
            assert_eq!(a, b);
        }
        report("sign_call alloy/k256 (fallback path)", &mut alloy);
        report("sign_call libsecp256k1 (default)", &mut fast);
    }

    #[test]
    #[ignore]
    fn bench_peek_backends() {
        use crate::recover::peek_call_slow;
        let payloads =
            crate::feed::collect_signed_payloads(include_bytes!("../testdata/l2_batch.bin"));
        let mut slow = Vec::with_capacity(N);
        let mut fast = Vec::with_capacity(N);
        for _ in 0..N {
            let t = Instant::now();
            let a = payloads.iter().filter(|r| peek_call_slow(r).is_some()).count();
            slow.push(t.elapsed().as_nanos() as u64);
            let t = Instant::now();
            let b = payloads.iter().filter(|r| peek_call(r).is_some()).count();
            fast.push(t.elapsed().as_nanos() as u64);
            assert_eq!(a, b);
        }
        println!("bench_peek_backends payloads_per_block={}", payloads.len());
        report("peek x block: decode_2718 (slow)", &mut slow);
        report("peek x block: rlp walker (default)", &mut fast);
    }
}
