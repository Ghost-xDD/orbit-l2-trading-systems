use crate::detect::addr;
use alloy::primitives::Address;

// Hub roster: research/instant-deployers/cluster-watch/roster.json
pub fn spinner() -> Address {
    addr("0x8afa869e6fc12a9b93d672cf0b06c87415cac421")
}

pub fn treasury_7e35() -> Address {
    addr("0x7e353977b5b0b6627c59d51d2337cfa9afa76bd6")
}

pub fn working_cap() -> Address {
    addr("0x5432c5b33248a2e35b805c2d920d93ed63e68124")
}

pub fn ecb429() -> Address {
    addr("0xecb429d40bde67bac0f3c8806e5a0f402134eb72")
}

pub fn spray_hubs() -> [Address; 1] {
    [ecb429()]
}

pub fn is_spray_hub(address: Address) -> bool {
    spray_hubs().contains(&address)
}

pub fn canonical_hubs() -> [Address; 3] {
    [spinner(), treasury_7e35(), working_cap()]
}

pub fn callback_sinks() -> [Address; 4] {
    [
        addr("0x0048236efc26147a1f1f61512495f9ad6a9161db"),
        addr("0x519ff29f70d0709ed1525bc6bb74c368a46bc87a"),
        addr("0x17258d70086afccc54a6c319b6448eed9dd2f633"),
        addr("0x323ebaf19eea93701e1930fbea2f43ca379176cd"),
    ]
}

pub fn c0e40_desk() -> Address {
    addr("0xc0e40feb41bfd9dd71acb098da0c7755a3ea792a")
}

pub fn ad398_desk() -> Address {
    addr("0x6ad398c103c6faae46a33c936acb72895b802d1e")
}

pub fn callback_desk_banks() -> [Address; 2] {
    [c0e40_desk(), ad398_desk()]
}

pub fn never_arm() -> Vec<Address> {
    let mut out = vec![
        addr("0xa5aab3f0c6eeadf30ef1d3eb997108e976351feb"), // pons factory
        addr("0xcaf681a66d020601342297493863e78c959e5cb2"),
        addr("0x0000ffffbe8efe702c8703ae3477ff5de3d319c0"), // Instant launcher
        spinner(),
        treasury_7e35(),
        working_cap(),
        addr("0xa9707935dd88323fba9aa9d6a95e3ab82c1ba786"),
        addr("0x24f81fed941938f320cdd3aaf5e9301f1665654b"),
        addr("0x0eaced04ec017ea0d9985b6bcd16657b5b2dac78"),
        addr("0xb8a02aacc313283bdce72e6e1a4e35b893f567fe"),
        addr("0xfc00aa3b6185e0627543e54de6ec3c5aa57c192e"),
        addr("0xb9206df0eea45f14d7851f16637a74b8e5443513"),
        addr("0xaa89854a44706b4d55430e2246a5ce843a280624"),
        addr("0x89fa3b313b75eb49ccf11b199c7f20600cf873a0"),
    ];
    out.extend(callback_sinks());
    out.extend(callback_desk_banks());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_hubs_are_the_live_desk() {
        let h = canonical_hubs();
        assert_eq!(h[0], addr("0x8afa869e6fc12a9b93d672cf0b06c87415cac421"));
        assert_eq!(h[1], addr("0x7e353977b5b0b6627c59d51d2337cfa9afa76bd6"));
        assert_eq!(h[2], addr("0x5432c5b33248a2e35b805c2d920d93ed63e68124"));
    }

    #[test]
    fn ecb429_is_spray_not_canonical_hub() {
        assert!(is_spray_hub(ecb429()));
        assert!(!canonical_hubs().contains(&ecb429()));
    }

    #[test]
    fn callback_desk_banks_are_c0e40_and_6ad() {
        let banks = callback_desk_banks();
        assert_eq!(banks[0], c0e40_desk());
        assert_eq!(
            banks[1],
            addr("0x6ad398c103c6faae46a33c936acb72895b802d1e")
        );
        assert!(never_arm().contains(&banks[0]));
        assert!(never_arm().contains(&banks[1]));
    }
}
