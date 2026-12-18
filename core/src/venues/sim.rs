//! In-process EVM V4 paper-fill simulation (2026-07-26 plan Phase 2's "revm
//! sim path incl. hook bytecode and effective-fee measurement for V4").
//!
//! Same fork-and-run posture as `safety::simulate::simulate_round_trip` (V3):
//! `revm` + `AlloyDB` fork of live chain state, a funded EOA, deploy-and-call.
//! The key difference is WHAT gets deployed and called: the real
//! `validation/src/RadarSwapperV4.sol` creation bytecode (not a
//! honeypot-only stripped-down harness), driven through its actual
//! `execute(Hop[], amountIn, minAmountOut)` entrypoint. Because the sim runs
//! the real contract against the real `PoolManager` and the real hook
//! bytecode at that address, a launchpad hook's `AFTER_SWAP_RETURNS_DELTA`
//! skim (§1.3 — measured ~0.6%/leg on the reference hook) is automatically
//! baked into the simulated fill; there is no separate "hook fee" parameter
//! to keep in sync by hand.
//!
//! Scope (deliberate, per plan §1.1's native-ETH-first finding): single-hop,
//! native-ETH-quoted pools only (`currency0/1 == address(0)`). 16 of the 17
//! single-hop-copyable leader trades observed in prod are native-quoted, so
//! this covers the overwhelming common case; a WETH-quoted V4 pool would
//! need a way to fund the swapper's ERC20 balance inside the fork (no
//! `deposit()`-style mint like a custom WETH's `Swapper` harness uses in
//! `safety::simulate` — this chain's canonical WETH storage layout isn't
//! assumed here) and is left as a follow-up, not silently mis-simulated.
//! `simulate_v4_round_trip` returns `Err` outright for a non-native quote
//! currency rather than guessing.

use crate::venues::pool_key::PoolKey;
use alloy::eips::BlockId;
use alloy::primitives::{Address, Bytes, Signed, Uint, U256};
use alloy::providers::{Provider, ProviderBuilder};
use alloy::sol;
use alloy::sol_types::{SolCall, SolValue};
use anyhow::{anyhow, Result};
use revm::db::{AlloyDB, CacheDB};
use revm::primitives::{AccountInfo, ExecutionResult, Output, TxKind, KECCAK_EMPTY};
use revm::{DatabaseCommit, Evm};

/// Creation bytecode of `validation/src/RadarSwapperV4.sol` (`forge inspect
/// RadarSwapperV4 bytecode`, forge 1.2.3-stable / solc 0.8.24). Constructor
/// takes `(address poolManager)`. MUST be regenerated together with the copy
/// embedded in `venues::abi`'s `sol!` binding if the contract changes
/// — the two exist separately because `sol!`'s `bytecode` attribute needs a
/// literal, not a shared `const` (see that module's comment).
const SWAPPER_V4_CREATION: &str = "0x60c060405234801562000010575f80fd5b506040516200275e3803806200275e83398181016040528101906200003691906200010a565b3373ffffffffffffffffffffffffffffffffffffffff1660808173ffffffffffffffffffffffffffffffffffffffff16815250508073ffffffffffffffffffffffffffffffffffffffff1660a08173ffffffffffffffffffffffffffffffffffffffff1681525050506200013a565b5f80fd5b5f73ffffffffffffffffffffffffffffffffffffffff82169050919050565b5f620000d482620000a9565b9050919050565b620000e681620000c8565b8114620000f1575f80fd5b50565b5f815190506200010481620000db565b92915050565b5f60208284031215620001225762000121620000a5565b5b5f6200013184828501620000f4565b91505092915050565b60805160a0516125ae620001b05f395f818161028701528181610526015281816106ef015281816107a6015281816108b301528181610deb01528181610ea401528181610f5601528181611014015261121f01525f81816101c5015281816103690152818161050001526108d701526125ae5ff3fe608060405260043610610073575f3560e01c806391dd73461161004d57806391dd73461461010c578063dc4c90d314610148578063df2ab5bb14610172578063fa461e331461019a5761007a565b806354cf8d131461007e578063580094b7146100ba5780638da5cb5b146100e25761007a565b3661007a57005b5f80fd5b348015610089575f80fd5b506100a4600480360381019061009f91906115c1565b6101c2565b6040516100b19190611641565b60405180910390f35b3480156100c5575f80fd5b506100e060048036038101906100db91906116b4565b610367565b005b3480156100ed575f80fd5b506100f66104fe565b6040516101039190611712565b60405180910390f35b348015610117575f80fd5b50610132600480360381019061012d9190611780565b610522565b60405161013f9190611855565b60405180910390f35b348015610153575f80fd5b5061015c6108b1565b60405161016991906118d0565b60405180910390f35b34801561017d575f80fd5b5061019860048036038101906101939190611913565b6108d5565b005b3480156101a5575f80fd5b506101c060048036038101906101bb9190611996565b610a7e565b005b5f7f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff163373ffffffffffffffffffffffffffffffffffffffff1614610248576040517f30cd747100000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b5f8585905003610284576040517f20a2d33d00000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b5f7f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff166348c89491878787876040516020016102d89493929190611ca3565b6040516020818303038152906040526040518263ffffffff1660e01b81526004016103039190611855565b5f604051808303815f875af115801561031e573d5f803e3d5ffd5b505050506040513d5f823e3d601f19601f820116820180604052508101906103469190611dfb565b90508080602001905181019061035c9190611e56565b915050949350505050565b7f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff163373ffffffffffffffffffffffffffffffffffffffff16146103ec576040517f30cd747100000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b5f73ffffffffffffffffffffffffffffffffffffffff168173ffffffffffffffffffffffffffffffffffffffff1603610451576040517fd92e233d00000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b5f8173ffffffffffffffffffffffffffffffffffffffff168360405161047690611eae565b5f6040518083038185875af1925050503d805f81146104b0576040519150601f19603f3d011682016040523d82523d5f602084013e6104b5565b606091505b50509050806104f9576040517f08c379a00000000000000000000000000000000000000000000000000000000081526004016104f090611f1c565b60405180910390fd5b505050565b7f000000000000000000000000000000000000000000000000000000000000000081565b60607f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff163373ffffffffffffffffffffffffffffffffffffffff16146105a9576040517f6c25f7f800000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b5f805f85858101906105bb91906120af565b9250925092505f83600185516105d19190612148565b815181106105e2576105e161217b565b5b60200260200101516040015190505f6105fa82610d2f565b90505f8490505f865f815181106106145761061361217b565b5b60200260200101516020015190505f805b885181101561079d575f8982815181106106425761064161217b565b5b602002602001015190508373ffffffffffffffffffffffffffffffffffffffff16816020015173ffffffffffffffffffffffffffffffffffffffff16146106b5576040517fe8af08ce00000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b805f0151156106e757826106d2576106d1816020015186610de9565b5b6106dc81866110a6565b945060019250610788565b821561077b577f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff16630b0d9c098530886040518463ffffffff1660e01b815260040161074a939291906121a8565b5f604051808303815f87803b158015610761575f80fd5b505af1158015610773573d5f803e3d5ffd5b505050505f92505b6107858186611327565b94505b80604001519350508080600101915050610625565b50801561082f577f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff16630b0d9c098330866040518463ffffffff1660e01b8152600401610801939291906121a8565b5f604051808303815f87803b158015610818575f80fd5b505af115801561082a573d5f803e3d5ffd5b505050505b5f8461083a87610d2f565b6108449190612148565b905086811015610880576040517f7dd37f7000000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b806040516020016108919190611641565b604051602081830303815290604052995050505050505050505092915050565b7f000000000000000000000000000000000000000000000000000000000000000081565b7f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff163373ffffffffffffffffffffffffffffffffffffffff161461095a576040517f30cd747100000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b5f73ffffffffffffffffffffffffffffffffffffffff168173ffffffffffffffffffffffffffffffffffffffff16036109bf576040517fd92e233d00000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b8273ffffffffffffffffffffffffffffffffffffffff1663a9059cbb82846040518363ffffffff1660e01b81526004016109fa9291906121dd565b6020604051808303815f875af1158015610a16573d5f803e3d5ffd5b505050506040513d601f19601f82011682018060405250810190610a3a9190612218565b610a79576040517f08c379a0000000000000000000000000000000000000000000000000000000008152600401610a709061228d565b60405180910390fd5b505050565b5f805f9054906101000a900473ffffffffffffffffffffffffffffffffffffffff1690505f805f6101000a81548173ffffffffffffffffffffffffffffffffffffffff021916908373ffffffffffffffffffffffffffffffffffffffff1602179055508073ffffffffffffffffffffffffffffffffffffffff163373ffffffffffffffffffffffffffffffffffffffff1614610b46576040517f6c25f7f800000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b5f808484810190610b5791906122ab565b915091505f808273ffffffffffffffffffffffffffffffffffffffff168473ffffffffffffffffffffffffffffffffffffffff1610610b97578284610b9a565b83835b915091505f891315610c61578173ffffffffffffffffffffffffffffffffffffffff1663a9059cbb338b6040518363ffffffff1660e01b8152600401610be19291906121dd565b6020604051808303815f875af1158015610bfd573d5f803e3d5ffd5b505050506040513d601f19601f82011682018060405250810190610c219190612218565b610c60576040517f08c379a0000000000000000000000000000000000000000000000000000000008152600401610c579061228d565b60405180910390fd5b5b5f881315610d24578073ffffffffffffffffffffffffffffffffffffffff1663a9059cbb338a6040518363ffffffff1660e01b8152600401610ca49291906121dd565b6020604051808303815f875af1158015610cc0573d5f803e3d5ffd5b505050506040513d601f19601f82011682018060405250810190610ce49190612218565b610d23576040517f08c379a0000000000000000000000000000000000000000000000000000000008152600401610d1a9061228d565b60405180910390fd5b5b505050505050505050565b5f8073ffffffffffffffffffffffffffffffffffffffff168273ffffffffffffffffffffffffffffffffffffffff1614610de0578173ffffffffffffffffffffffffffffffffffffffff166370a08231306040518263ffffffff1660e01b8152600401610d9c9190611712565b602060405180830381865afa158015610db7573d5f803e3d5ffd5b505050506040513d601f19601f82011682018060405250810190610ddb9190611e56565b610de2565b475b9050919050565b7f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff1663a5841194836040518263ffffffff1660e01b8152600401610e429190611712565b5f604051808303815f87803b158015610e59575f80fd5b505af1158015610e6b573d5f803e3d5ffd5b505050505f73ffffffffffffffffffffffffffffffffffffffff168273ffffffffffffffffffffffffffffffffffffffff1603610f38577f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff166311da60b4826040518263ffffffff1660e01b815260040160206040518083038185885af1158015610f0d573d5f803e3d5ffd5b50505050506040513d601f19601f82011682018060405250810190610f329190611e56565b506110a2565b8173ffffffffffffffffffffffffffffffffffffffff1663a9059cbb7f0000000000000000000000000000000000000000000000000000000000000000836040518363ffffffff1660e01b8152600401610f939291906121dd565b6020604051808303815f875af1158015610faf573d5f803e3d5ffd5b505050506040513d601f19601f82011682018060405250810190610fd39190612218565b611012576040517f08c379a00000000000000000000000000000000000000000000000000000000081526004016110099061228d565b60405180910390fd5b7f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff166311da60b46040518163ffffffff1660e01b81526004016020604051808303815f875af115801561107c573d5f803e3d5ffd5b505050506040513d601f19601f820116820180604052508101906110a09190611e56565b505b5050565b5f805f846040015173ffffffffffffffffffffffffffffffffffffffff16856020015173ffffffffffffffffffffffffffffffffffffffff16106110f357846040015185602001516110fe565b846020015185604001515b915091505f8273ffffffffffffffffffffffffffffffffffffffff16866020015173ffffffffffffffffffffffffffffffffffffffff161490505f6040518060a001604052808573ffffffffffffffffffffffffffffffffffffffff1681526020018473ffffffffffffffffffffffffffffffffffffffff168152602001886060015162ffffff168152602001886080015160020b81526020018860a0015173ffffffffffffffffffffffffffffffffffffffff1681525090505f60405180606001604052808415158152602001886111d6906122e9565b8152602001846111fa5773fffd8963efd1fc6a506488495d951d5263988d25611201565b6401000276a45b73ffffffffffffffffffffffffffffffffffffffff1681525090505f7f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff1663f3cd914c84846040518363ffffffff1660e01b8152600401611278929190612413565b6020604051808303815f875af1158015611294573d5f803e3d5ffd5b505050506040513d601f19601f820116820180604052508101906112b89190612463565b90505f608082901d90505f8290505f866112d55782600f0b6112da565b81600f0b5b90505f8113611315576040517f6c0b276200000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b80995050505050505050505092915050565b5f80836040015173ffffffffffffffffffffffffffffffffffffffff16846020015173ffffffffffffffffffffffffffffffffffffffff161090508360c001515f806101000a81548173ffffffffffffffffffffffffffffffffffffffff021916908373ffffffffffffffffffffffffffffffffffffffff1602179055505f808560c0015173ffffffffffffffffffffffffffffffffffffffff1663128acb08308588876113e95773fffd8963efd1fc6a506488495d951d5263988d256113f0565b6401000276a45b8b602001518c6040015160405160200161140b92919061248e565b6040516020818303038152906040526040518663ffffffff1660e01b815260040161143a9594939291906124e2565b60408051808303815f875af1158015611455573d5f803e3d5ffd5b505050506040513d601f19601f82011682018060405250810190611479919061253a565b915091505f805f6101000a81548173ffffffffffffffffffffffffffffffffffffffff021916908373ffffffffffffffffffffffffffffffffffffffff1602179055505f836114c857826114ca565b815b90505f811315611506576040517f6c0b276200000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b80611510906122e9565b94505050505092915050565b5f604051905090565b5f80fd5b5f80fd5b5f80fd5b5f80fd5b5f80fd5b5f8083601f84011261154e5761154d61152d565b5b8235905067ffffffffffffffff81111561156b5761156a611531565b5b6020830191508360e082028301111561158757611586611535565b5b9250929050565b5f819050919050565b6115a08161158e565b81146115aa575f80fd5b50565b5f813590506115bb81611597565b92915050565b5f805f80606085870312156115d9576115d8611525565b5b5f85013567ffffffffffffffff8111156115f6576115f5611529565b5b61160287828801611539565b94509450506020611615878288016115ad565b9250506040611626878288016115ad565b91505092959194509250565b61163b8161158e565b82525050565b5f6020820190506116545f830184611632565b92915050565b5f73ffffffffffffffffffffffffffffffffffffffff82169050919050565b5f6116838261165a565b9050919050565b61169381611679565b811461169d575f80fd5b50565b5f813590506116ae8161168a565b92915050565b5f80604083850312156116ca576116c9611525565b5b5f6116d7858286016115ad565b92505060206116e8858286016116a0565b9150509250929050565b5f6116fc8261165a565b9050919050565b61170c816116f2565b82525050565b5f6020820190506117255f830184611703565b92915050565b5f8083601f8401126117405761173f61152d565b5b8235905067ffffffffffffffff81111561175d5761175c611531565b5b60208301915083600182028301111561177957611778611535565b5b9250929050565b5f806020838503121561179657611795611525565b5b5f83013567ffffffffffffffff8111156117b3576117b2611529565b5b6117bf8582860161172b565b92509250509250929050565b5f81519050919050565b5f82825260208201905092915050565b5f5b838110156118025780820151818401526020810190506117e7565b5f8484015250505050565b5f601f19601f8301169050919050565b5f611827826117cb565b61183181856117d5565b93506118418185602086016117e5565b61184a8161180d565b840191505092915050565b5f6020820190508181035f83015261186d818461181d565b905092915050565b5f819050919050565b5f61189861189361188e8461165a565b611875565b61165a565b9050919050565b5f6118a98261187e565b9050919050565b5f6118ba8261189f565b9050919050565b6118ca816118b0565b82525050565b5f6020820190506118e35f8301846118c1565b92915050565b6118f2816116f2565b81146118fc575f80fd5b50565b5f8135905061190d816118e9565b92915050565b5f805f6060848603121561192a57611929611525565b5b5f611937868287016118ff565b9350506020611948868287016115ad565b9250506040611959868287016118ff565b9150509250925092565b5f819050919050565b61197581611963565b811461197f575f80fd5b50565b5f813590506119908161196c565b92915050565b5f805f80606085870312156119ae576119ad611525565b5b5f6119bb87828801611982565b94505060206119cc87828801611982565b935050604085013567ffffffffffffffff8111156119ed576119ec611529565b5b6119f98782880161172b565b925092505092959194509250565b5f82825260208201905092915050565b5f819050919050565b5f8115159050919050565b611a3481611a20565b8114611a3e575f80fd5b50565b5f81359050611a4f81611a2b565b92915050565b5f611a636020840184611a41565b905092915050565b611a7481611a20565b82525050565b5f611a8860208401846118ff565b905092915050565b611a99816116f2565b82525050565b5f62ffffff82169050919050565b611ab681611a9f565b8114611ac0575f80fd5b50565b5f81359050611ad181611aad565b92915050565b5f611ae56020840184611ac3565b905092915050565b611af681611a9f565b82525050565b5f8160020b9050919050565b611b1181611afc565b8114611b1b575f80fd5b50565b5f81359050611b2c81611b08565b92915050565b5f611b406020840184611b1e565b905092915050565b611b5181611afc565b82525050565b60e08201611b675f830183611a55565b611b735f850182611a6b565b50611b816020830183611a7a565b611b8e6020850182611a90565b50611b9c6040830183611a7a565b611ba96040850182611a90565b50611bb76060830183611ad7565b611bc46060850182611aed565b50611bd26080830183611b32565b611bdf6080850182611b48565b50611bed60a0830183611a7a565b611bfa60a0850182611a90565b50611c0860c0830183611a7a565b611c1560c0850182611a90565b50505050565b5f611c268383611b57565b60e08301905092915050565b5f82905092915050565b5f60e082019050919050565b5f611c538385611a07565b9350611c5e82611a17565b805f5b85811015611c9657611c738284611c32565b611c7d8882611c1b565b9750611c8883611c3c565b925050600181019050611c61565b5085925050509392505050565b5f6060820190508181035f830152611cbc818688611c48565b9050611ccb6020830185611632565b611cd86040830184611632565b95945050505050565b5f80fd5b7f4e487b71000000000000000000000000000000000000000000000000000000005f52604160045260245ffd5b611d1b8261180d565b810181811067ffffffffffffffff82111715611d3a57611d39611ce5565b5b80604052505050565b5f611d4c61151c565b9050611d588282611d12565b919050565b5f67ffffffffffffffff821115611d7757611d76611ce5565b5b611d808261180d565b9050602081019050919050565b5f611d9f611d9a84611d5d565b611d43565b905082815260208101848484011115611dbb57611dba611ce1565b5b611dc68482856117e5565b509392505050565b5f82601f830112611de257611de161152d565b5b8151611df2848260208601611d8d565b91505092915050565b5f60208284031215611e1057611e0f611525565b5b5f82015167ffffffffffffffff811115611e2d57611e2c611529565b5b611e3984828501611dce565b91505092915050565b5f81519050611e5081611597565b92915050565b5f60208284031215611e6b57611e6a611525565b5b5f611e7884828501611e42565b91505092915050565b5f81905092915050565b50565b5f611e995f83611e81565b9150611ea482611e8b565b5f82019050919050565b5f611eb882611e8e565b9150819050919050565b5f82825260208201905092915050565b7f657468207377656570206661696c6564000000000000000000000000000000005f82015250565b5f611f06601083611ec2565b9150611f1182611ed2565b602082019050919050565b5f6020820190508181035f830152611f3381611efa565b9050919050565b5f67ffffffffffffffff821115611f5457611f53611ce5565b5b602082029050602081019050919050565b5f80fd5b5f60e08284031215611f7e57611f7d611f65565b5b611f8860e0611d43565b90505f611f9784828501611a41565b5f830152506020611faa848285016118ff565b6020830152506040611fbe848285016118ff565b6040830152506060611fd284828501611ac3565b6060830152506080611fe684828501611b1e565b60808301525060a0611ffa848285016118ff565b60a08301525060c061200e848285016118ff565b60c08301525092915050565b5f61202c61202784611f3a565b611d43565b90508083825260208201905060e0840283018581111561204f5761204e611535565b5b835b8181101561207857806120648882611f69565b84526020840193505060e081019050612051565b5050509392505050565b5f82601f8301126120965761209561152d565b5b81356120a684826020860161201a565b91505092915050565b5f805f606084860312156120c6576120c5611525565b5b5f84013567ffffffffffffffff8111156120e3576120e2611529565b5b6120ef86828701612082565b9350506020612100868287016115ad565b9250506040612111868287016115ad565b9150509250925092565b7f4e487b71000000000000000000000000000000000000000000000000000000005f52601160045260245ffd5b5f6121528261158e565b915061215d8361158e565b92508282039050818111156121755761217461211b565b5b92915050565b7f4e487b71000000000000000000000000000000000000000000000000000000005f52603260045260245ffd5b5f6060820190506121bb5f830186611703565b6121c86020830185611703565b6121d56040830184611632565b949350505050565b5f6040820190506121f05f830185611703565b6121fd6020830184611632565b9392505050565b5f8151905061221281611a2b565b92915050565b5f6020828403121561222d5761222c611525565b5b5f61223a84828501612204565b91505092915050565b7f7472616e73666572206661696c656400000000000000000000000000000000005f82015250565b5f612277600f83611ec2565b915061228282612243565b602082019050919050565b5f6020820190508181035f8301526122a48161226b565b9050919050565b5f80604083850312156122c1576122c0611525565b5b5f6122ce858286016116a0565b92505060206122df858286016116a0565b9150509250929050565b5f6122f382611963565b91507f800000000000000000000000000000000000000000000000000000000000000082036123255761232461211b565b5b815f039050919050565b60a082015f8201516123435f850182611a90565b5060208201516123566020850182611a90565b5060408201516123696040850182611aed565b50606082015161237c6060850182611b48565b50608082015161238f6080850182611a90565b50505050565b61239e81611963565b82525050565b6123ad8161165a565b82525050565b606082015f8201516123c75f850182611a6b565b5060208201516123da6020850182612395565b5060408201516123ed60408501826123a4565b50505050565b5f6123fe5f836117d5565b915061240982611e8b565b5f82019050919050565b5f610120820190506124275f83018561232f565b61243460a08301846123b3565b818103610100830152612446816123f3565b90509392505050565b5f8151905061245d8161196c565b92915050565b5f6020828403121561247857612477611525565b5b5f6124858482850161244f565b91505092915050565b5f6040820190506124a15f830185611703565b6124ae6020830184611703565b9392505050565b6124be81611a20565b82525050565b6124cd81611963565b82525050565b6124dc8161165a565b82525050565b5f60a0820190506124f55f830188611703565b61250260208301876124b5565b61250f60408301866124c4565b61251c60608301856124d3565b818103608083015261252e818461181d565b90509695505050505050565b5f80604083850312156125505761254f611525565b5b5f61255d8582860161244f565b925050602061256e8582860161244f565b915050925092905056fea264697066735822122023b0b3158ffb3da8cc922db9b7b3b9053aec15f159bf72b1d6f1edaea60a6c9b64736f6c63430008180033";

sol! {
    struct Hop {
        bool isV4;
        address tokenIn;
        address tokenOut;
        uint24 fee;
        int24 tickSpacing;
        address hooks;
        address v3Pool;
    }

    function execute(Hop[] hops, uint256 amountIn, uint256 minAmountOut) external returns (uint256 amountOut);
}

pub struct V4SimParams {
    pub rpc_url: String,
    pub pool_manager: Address,
    pub key: PoolKey,
    pub amount_in_wei: u128,
}

/// Outcome of one EVM call in the sim. The `Reverted` payload is the only
/// evidence that distinguishes a launchpad gate (`ExternalBuysDisabled`) from
/// a honeypot round-trip failure, so it must never be dropped — see the
/// launchpad design §0 amendment A2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallOutcome {
    Success(Bytes),
    Reverted(Bytes),
    Halted(String),
}

impl CallOutcome {
    pub fn is_success(&self) -> bool {
        matches!(self, CallOutcome::Success(_))
    }

    pub fn success_data(&self) -> Option<&Bytes> {
        match self {
            CallOutcome::Success(b) => Some(b),
            _ => None,
        }
    }

    pub fn revert_data(&self) -> Option<&Bytes> {
        match self {
            CallOutcome::Reverted(b) => Some(b),
            _ => None,
        }
    }

    pub fn halt_reason(&self) -> Option<String> {
        match self {
            CallOutcome::Halted(r) => Some(r.clone()),
            _ => None,
        }
    }
}

/// Which step of the round trip failed. Replaces the old undifferentiated
/// `V4SimOutput::failed()`, whose single value collapsed seven distinct causes
/// into one `v4_sim_unsellable` gate reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum V4SimStep {
    SwapperDeploy,
    FloatFund,
    Buy,
    Sell,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V4SimFailure {
    pub step: V4SimStep,
    pub revert_data: Option<Bytes>,
    pub halt: Option<String>,
}

pub struct V4SimOutput {
    pub buy_ok: bool,
    pub sell_ok: bool,
    pub tokens_out: U256,
    pub native_back: U256,
    pub haircut_bps: u64,
    pub failure: Option<V4SimFailure>,
}

impl V4SimOutput {
    fn failed_at(step: V4SimStep, outcome: &CallOutcome) -> Self {
        V4SimOutput {
            buy_ok: false,
            sell_ok: false,
            tokens_out: U256::ZERO,
            native_back: U256::ZERO,
            haircut_bps: u64::MAX,
            failure: Some(V4SimFailure {
                step,
                revert_data: outcome.revert_data().cloned(),
                halt: outcome.halt_reason(),
            }),
        }
    }
}

/// Fork latest state and run a native-ETH buy of `p.amount_in_wei` followed
/// immediately by a sell of everything received, through the real
/// `RadarSwapperV4` contract against the real `PoolManager`/hook at
/// `p.pool_manager`/`p.key.hooks`. `Err` (not a failed sim) for anything
/// this scope doesn't cover — a non-native quote currency, or a `key` that
/// isn't actually native-quoted.
pub async fn simulate_v4_round_trip(p: V4SimParams) -> Result<V4SimOutput> {
    let currency0: Address = p.key.currency0.parse()?;
    let currency1: Address = p.key.currency1.parse()?;
    if !currency0.is_zero() && !currency1.is_zero() {
        return Err(anyhow!(
            "simulate_v4_round_trip only supports native-ETH-quoted pools (currency0/1 == 0x0); got {}/{}",
            p.key.currency0,
            p.key.currency1
        ));
    }
    let token = if currency0.is_zero() {
        currency1
    } else {
        currency0
    };

    tokio::task::spawn_blocking(move || run_sim(p, token))
        .await
        .map_err(|e| anyhow!("v4 simulation task panicked: {e}"))?
}

fn run_sim(p: V4SimParams, token: Address) -> Result<V4SimOutput> {
    let amount_in = U256::from(p.amount_in_wei);
    // Fund the deploying/calling EOA with plenty of ETH — both to deploy the
    // swapper and to top it up with the native float it trades from (the
    // "funds live here" posture RadarSwapperV4 assumes, per its doc
    // comment — never pulled from the caller mid-`execute`).
    let deposit = amount_in.saturating_mul(U256::from(2));
    let user: Address = "0x00000000000000000000000000000000000000A1"
        .parse()
        .expect("valid literal address");

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;

    let provider = ProviderBuilder::new().on_http(p.rpc_url.parse()?);

    let (block_number, timestamp) = rt.block_on(async {
        let bn = provider.get_block_number().await?;
        let blk = provider
            .get_block_by_number(bn.into(), false)
            .await?
            .ok_or_else(|| anyhow!("latest block {bn} not found"))?;
        Ok::<_, anyhow::Error>((bn, blk.header.timestamp))
    })?;

    let alloydb = AlloyDB::with_runtime(provider, BlockId::number(block_number), rt);
    let mut cache_db = CacheDB::new(alloydb);

    cache_db.insert_account_info(
        user,
        AccountInfo {
            balance: U256::from(1_000u64) * U256::from(10u64).pow(U256::from(18u64)),
            nonce: 0,
            code_hash: KECCAK_EMPTY,
            code: None,
        },
    );

    let mut evm = Evm::builder()
        .with_db(cache_db)
        .modify_block_env(|b| {
            b.number = U256::from(block_number);
            b.timestamp = U256::from(timestamp);
            b.basefee = U256::ZERO;
        })
        .modify_cfg_env(|c| {
            c.disable_base_fee = true;
            c.disable_block_gas_limit = true;
            c.disable_eip3607 = true;
        })
        .modify_tx_env(|t| {
            t.caller = user;
            t.gas_limit = 1_000_000_000;
            t.gas_price = U256::ZERO;
            t.nonce = None;
            t.chain_id = None;
        })
        .build();

    // 1. Deploy RadarSwapperV4(poolManager) — no value; constructor isn't
    //    payable (mirrors the real deployment, see `execution::wallet`).
    let create_data = swapper_v4_create_data(p.pool_manager)?;
    let swapper = match deploy(&mut evm, create_data, U256::ZERO)? {
        (Some(addr), _) => addr,
        (None, outcome) => return Ok(V4SimOutput::failed_at(V4SimStep::SwapperDeploy, &outcome)),
    };

    // 2. Fund the swapper with a native ETH float via a plain value transfer
    //    (its `receive()` accepts it) — `deploy`'s non-payable constructor
    //    can't take value directly.
    let funded = fund_native(&mut evm, swapper, deposit)?;
    if !funded.is_success() {
        return Ok(V4SimOutput::failed_at(V4SimStep::FloatFund, &funded));
    }

    // 3. execute([buy hop], amount_in, 1) — native -> token.
    let buy_hop = Hop {
        isV4: true,
        tokenIn: Address::ZERO,
        tokenOut: token,
        fee: to_uint24(p.key.fee)?,
        tickSpacing: to_int24(p.key.tick_spacing)?,
        hooks: p.key.hooks.parse()?,
        v3Pool: Address::ZERO,
    };
    let buy_data = executeCall {
        hops: vec![buy_hop],
        amountIn: amount_in,
        minAmountOut: U256::from(1u64),
    }
    .abi_encode();
    let buy_outcome = call(&mut evm, swapper, buy_data.into())?;
    let Some(out) = buy_outcome.success_data() else {
        return Ok(V4SimOutput::failed_at(V4SimStep::Buy, &buy_outcome));
    };
    let tokens_out = executeCall::abi_decode_returns(out, true)
        .map(|r| r.amountOut)
        .unwrap_or(U256::ZERO);
    if tokens_out.is_zero() {
        return Ok(V4SimOutput::failed_at(V4SimStep::Buy, &buy_outcome));
    }

    // 4. execute([sell hop], tokens_out, 1) — token -> native.
    let sell_hop = Hop {
        isV4: true,
        tokenIn: token,
        tokenOut: Address::ZERO,
        fee: to_uint24(p.key.fee)?,
        tickSpacing: to_int24(p.key.tick_spacing)?,
        hooks: p.key.hooks.parse()?,
        v3Pool: Address::ZERO,
    };
    let sell_data = executeCall {
        hops: vec![sell_hop],
        amountIn: tokens_out,
        minAmountOut: U256::from(1u64),
    }
    .abi_encode();
    let sell_outcome = call(&mut evm, swapper, sell_data.into())?;
    let (native_back, sell_ok) = match sell_outcome.success_data() {
        Some(out) => match executeCall::abi_decode_returns(out, true) {
            Ok(r) if !r.amountOut.is_zero() => (r.amountOut, true),
            _ => (U256::ZERO, false),
        },
        None => (U256::ZERO, false),
    };

    let haircut_bps = if !sell_ok {
        u64::MAX
    } else if native_back >= amount_in {
        0
    } else {
        let num = (amount_in - native_back) * U256::from(10_000u64);
        u64::try_from(num / amount_in).unwrap_or(u64::MAX)
    };

    Ok(V4SimOutput {
        buy_ok: true,
        sell_ok,
        tokens_out,
        native_back,
        haircut_bps,
        failure: if sell_ok {
            None
        } else {
            Some(V4SimFailure {
                step: V4SimStep::Sell,
                revert_data: sell_outcome.revert_data().cloned(),
                halt: sell_outcome.halt_reason(),
            })
        },
    })
}

/// `uint24` per the ABI, needed since `PoolKey.fee` is a plain `u32`.
fn to_uint24(v: u32) -> Result<Uint<24, 1>> {
    Uint::<24, 1>::try_from(v).map_err(|e| anyhow!("fee {v} out of uint24 range: {e}"))
}

/// `int24` per the ABI is sign-extended within a 32-byte word;
/// `alloy_sol_types` models it as `Signed<24, 1>` — build one from the
/// plain `i32` `PoolKey` already carries.
fn to_int24(v: i32) -> Result<Signed<24, 1>> {
    Signed::<24, 1>::try_from(v).map_err(|e| anyhow!("tickSpacing {v} out of int24 range: {e}"))
}

fn swapper_v4_create_data(pool_manager: Address) -> Result<Bytes> {
    let mut data = alloy::hex::decode(SWAPPER_V4_CREATION)?;
    data.extend_from_slice(&pool_manager.abi_encode());
    Ok(data.into())
}

fn deploy<DB>(
    evm: &mut Evm<'_, (), DB>,
    data: Bytes,
    value: U256,
) -> Result<(Option<Address>, CallOutcome)>
where
    DB: revm::Database + DatabaseCommit,
    DB::Error: std::fmt::Debug,
{
    {
        let tx = evm.tx_mut();
        tx.transact_to = TxKind::Create;
        tx.data = data;
        tx.value = value;
    }
    let result = evm
        .transact_commit()
        .map_err(|e| anyhow!("deploy transact failed: {e:?}"))?;
    Ok(match result {
        ExecutionResult::Success {
            output: Output::Create(_, addr),
            ..
        } => (addr, CallOutcome::Success(Bytes::new())),
        ExecutionResult::Success { output, .. } => (
            None,
            CallOutcome::Halted(format!("unexpected create output: {output:?}")),
        ),
        ExecutionResult::Revert { output, .. } => (None, CallOutcome::Reverted(output)),
        ExecutionResult::Halt { reason, .. } => (None, CallOutcome::Halted(format!("{reason:?}"))),
    })
}

fn call<DB>(evm: &mut Evm<'_, (), DB>, to: Address, data: Bytes) -> Result<CallOutcome>
where
    DB: revm::Database + DatabaseCommit,
    DB::Error: std::fmt::Debug,
{
    {
        let tx = evm.tx_mut();
        tx.transact_to = TxKind::Call(to);
        tx.data = data;
        tx.value = U256::ZERO;
    }
    let result = evm
        .transact_commit()
        .map_err(|e| anyhow!("call transact failed: {e:?}"))?;
    Ok(match result {
        ExecutionResult::Success {
            output: Output::Call(bytes),
            ..
        } => CallOutcome::Success(bytes),
        ExecutionResult::Success { output, .. } => {
            // A CREATE output from a CALL is not reachable, but treat it as a
            // failure rather than silently reporting empty success.
            CallOutcome::Halted(format!("unexpected call output: {output:?}"))
        }
        ExecutionResult::Revert { output, .. } => CallOutcome::Reverted(output),
        ExecutionResult::Halt { reason, .. } => CallOutcome::Halted(format!("{reason:?}")),
    })
}

/// Plain native-ETH transfer (empty calldata) from the caller EOA to `to` —
/// used to fund the freshly-deployed swapper's float, since its constructor
/// isn't `payable`.
fn fund_native<DB>(evm: &mut Evm<'_, (), DB>, to: Address, value: U256) -> Result<CallOutcome>
where
    DB: revm::Database + DatabaseCommit,
    DB::Error: std::fmt::Debug,
{
    {
        let tx = evm.tx_mut();
        tx.transact_to = TxKind::Call(to);
        tx.data = Bytes::new();
        tx.value = value;
    }
    let result = evm
        .transact_commit()
        .map_err(|e| anyhow!("native funding transfer failed: {e:?}"))?;
    Ok(match result {
        ExecutionResult::Success {
            output: Output::Call(bytes),
            ..
        } => CallOutcome::Success(bytes),
        ExecutionResult::Success { output, .. } => {
            CallOutcome::Halted(format!("unexpected fund output: {output:?}"))
        }
        ExecutionResult::Revert { output, .. } => CallOutcome::Reverted(output),
        ExecutionResult::Halt { reason, .. } => CallOutcome::Halted(format!("{reason:?}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_int24_accepts_typical_tick_spacings() {
        assert!(to_int24(60).is_ok());
        assert!(to_int24(-60).is_ok());
        assert!(to_int24(200).is_ok());
    }

    #[test]
    fn to_int24_rejects_out_of_range() {
        assert!(to_int24(i32::MAX).is_err());
    }

    #[test]
    fn call_outcome_preserves_revert_payload() {
        // `ExternalBuysDisabled()` — the hook gate we must be able to see.
        let data = Bytes::from(vec![0x9e, 0x63, 0xf9, 0x91]);
        let outcome = CallOutcome::Reverted(data.clone());
        assert_eq!(outcome.revert_data(), Some(&data));
        assert!(!outcome.is_success());
    }

    #[test]
    fn failed_at_names_the_step_that_failed() {
        let outcome = CallOutcome::Reverted(Bytes::from(vec![0x9e, 0x63, 0xf9, 0x91]));
        let out = V4SimOutput::failed_at(V4SimStep::Buy, &outcome);
        let failure = out.failure.expect("a failed sim must name its step");
        assert_eq!(failure.step, V4SimStep::Buy);
        assert_eq!(
            failure.revert_data.as_ref().map(|b| b.as_ref()),
            Some([0x9e, 0x63, 0xf9, 0x91].as_slice()),
            "buy-revert bytes are the only evidence that separates a gated hook from a honeypot"
        );
        assert!(!out.buy_ok);
    }

    #[test]
    fn a_halt_is_recorded_distinctly_from_a_revert() {
        let out = V4SimOutput::failed_at(V4SimStep::Sell, &CallOutcome::Halted("OutOfGas".into()));
        let failure = out.failure.expect("halt is still a failure");
        assert_eq!(failure.step, V4SimStep::Sell);
        assert_eq!(failure.revert_data, None);
        assert_eq!(failure.halt.as_deref(), Some("OutOfGas"));
    }
}
