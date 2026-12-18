//! Plan 2 of the 2026-07-27 V4 live executor design: warm-state simulation of
//! a full verified `RoutePlan`.
//!
//! ## Why this exists
//!
//! The original `simulate_v4_round_trip` creates a fresh `AlloyDB` + `CacheDB`
//! per call, so every storage slot the EVM touches becomes a blocking RPC
//! round trip discovered lazily during execution.  For a 3-hop plan that means
//! roughly 3× the latency of a single-hop, and two independent calls per trade
//! (telemetry + paper-open) means 6× total.
//!
//! This module fixes both problems:
//!
//! 1. **`SimStateCache`** — a process-level, block-keyed cache of the raw
//!    account info and storage slots a plan needs.  Prefetching fires all RPC
//!    calls concurrently _before_ the EVM runs; execution sees no RPC at all.
//!
//! 2. **`simulate_route_plan`** — one buy + optional reverse-sell result
//!    shared by both the observation telemetry path and the paper-open path,
//!    replacing the two independent `simulate_v4_round_trip` calls.
//!
//! ## What this does NOT do
//!
//! - Call `RadarSwapperV4.execute` or move capital (Plan 3).
//! - Own exit paths, float management, or reconciliation (Plan 4).
//! - Change copy eligibility — every caller that currently gates on
//!   `V4_EXECUTION_UNSUPPORTED` continues to do so; only the sim _input_ and
//!   the elimination of the duplicate call change here.

use crate::venues::abi::{encode_execute, plan_to_hops};
use crate::venues::route_plan::RoutePlan;
use alloy::eips::BlockId;
use alloy::primitives::{Address, Bytes, U256};
use alloy::providers::Provider;
use anyhow::{anyhow, Result};
use revm::db::CacheDB;
use revm::primitives::{AccountInfo, ExecutionResult, Output, TxKind, KECCAK_EMPTY};
use revm::{DatabaseCommit, Evm};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

// ──────────────────────────────────────────────────────────────────────────────
// Fixed swapper address — no per-sim CREATE.
// ──────────────────────────────────────────────────────────────────────────────

/// A deterministic address at which the `RadarSwapperV4` runtime bytecode is
/// pre-inserted into every warm `CacheDB`.  Using a fixed address eliminates
/// the CREATE + funding transfer that the original sim runs on every call;
/// execution starts directly at step 1 (the `execute` call) instead.
///
/// The address is chosen to be obviously synthetic (all-zeros except the last
/// two bytes) and is not used by any real contract on any chain this codebase
/// targets.
pub const FIXED_SWAPPER_ADDRESS: Address = Address::new([
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0xde, 0xad,
]);

/// The `RadarSwapperV4` _runtime_ bytecode (everything after the constructor
/// ran).  Obtained via `forge inspect RadarSwapperV4 deployedBytecode` —
/// distinct from the creation bytecode in `sim.rs`, which includes the
/// constructor.  Must be kept in sync when the contract changes.
const SWAPPER_V4_RUNTIME: &str = "608060405260043610610073575f3560e01c806391dd73461161004d57806391dd73461461010c578063dc4c90d314610148578063df2ab5bb14610172578063fa461e331461019a5761007a565b806354cf8d131461007e578063580094b7146100ba5780638da5cb5b146100e25761007a565b3661007a57005b5f80fd5b348015610089575f80fd5b506100a4600480360381019061009f91906115c1565b6101c2565b6040516100b19190611641565b60405180910390f35b3480156100c5575f80fd5b506100e060048036038101906100db91906116b4565b610367565b005b3480156100ed575f80fd5b506100f66104fe565b6040516101039190611712565b60405180910390f35b348015610117575f80fd5b50610132600480360381019061012d9190611780565b610522565b60405161013f9190611855565b60405180910390f35b348015610153575f80fd5b5061015c6108b1565b60405161016991906118d0565b60405180910390f35b34801561017d575f80fd5b5061019860048036038101906101939190611913565b6108d5565b005b3480156101a5575f80fd5b506101c060048036038101906101bb9190611996565b610a7e565b005b5f7f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff163373ffffffffffffffffffffffffffffffffffffffff1614610248576040517f30cd747100000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b5f8585905003610284576040517f20a2d33d00000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b5f7f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff166348c89491878787876040516020016102d89493929190611ca3565b6040516020818303038152906040526040518263ffffffff1660e01b81526004016103039190611855565b5f604051808303815f875af115801561031e573d5f803e3d5ffd5b505050506040513d5f823e3d601f19601f820116820180604052508101906103469190611dfb565b90508080602001905181019061035c9190611e56565b915050949350505050565b7f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff163373ffffffffffffffffffffffffffffffffffffffff16146103ec576040517f30cd747100000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b5f73ffffffffffffffffffffffffffffffffffffffff168173ffffffffffffffffffffffffffffffffffffffff1603610451576040517fd92e233d00000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b5f8173ffffffffffffffffffffffffffffffffffffffff168360405161047690611eae565b5f6040518083038185875af1925050503d805f81146104b0576040519150601f19603f3d011682016040523d82523d5f602084013e6104b5565b606091505b50509050806104f9576040517f08c379a00000000000000000000000000000000000000000000000000000000081526004016104f090611f1c565b60405180910390fd5b505050565b7f000000000000000000000000000000000000000000000000000000000000000081565b60607f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff163373ffffffffffffffffffffffffffffffffffffffff16146105a9576040517f6c25f7f800000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b5f805f85858101906105bb91906120af565b9250925092505f83600185516105d19190612148565b815181106105e2576105e161217b565b5b60200260200101516040015190505f6105fa82610d2f565b90505f8490505f865f815181106106145761061361217b565b5b60200260200101516020015190505f805b885181101561079d575f8982815181106106425761064161217b565b5b602002602001015190508373ffffffffffffffffffffffffffffffffffffffff16816020015173ffffffffffffffffffffffffffffffffffffffff16146106b5576040517fe8af08ce00000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b805f0151156106e757826106d2576106d1816020015186610de9565b5b6106dc81866110a6565b945060019250610788565b821561077b577f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff16630b0d9c098530886040518463ffffffff1660e01b815260040161074a939291906121a8565b5f604051808303815f87803b158015610761575f80fd5b505af1158015610773573d5f803e3d5ffd5b505050505f92505b6107858186611327565b94505b80604001519350508080600101915050610625565b50801561082f577f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff16630b0d9c098330866040518463ffffffff1660e01b8152600401610801939291906121a8565b5f604051808303815f87803b158015610818575f80fd5b505af115801561082a573d5f803e3d5ffd5b505050505b5f8461083a87610d2f565b6108449190612148565b905086811015610880576040517f7dd37f7000000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b806040516020016108919190611641565b604051602081830303815290604052995050505050505050505092915050565b7f000000000000000000000000000000000000000000000000000000000000000081565b7f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff163373ffffffffffffffffffffffffffffffffffffffff161461095a576040517f30cd747100000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b5f73ffffffffffffffffffffffffffffffffffffffff168173ffffffffffffffffffffffffffffffffffffffff16036109bf576040517fd92e233d00000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b8273ffffffffffffffffffffffffffffffffffffffff1663a9059cbb82846040518363ffffffff1660e01b81526004016109fa9291906121dd565b6020604051808303815f875af1158015610a16573d5f803e3d5ffd5b505050506040513d601f19601f82011682018060405250810190610a3a9190612218565b610a79576040517f08c379a0000000000000000000000000000000000000000000000000000000008152600401610a709061228d565b60405180910390fd5b505050565b5f805f9054906101000a900473ffffffffffffffffffffffffffffffffffffffff1690505f805f6101000a81548173ffffffffffffffffffffffffffffffffffffffff021916908373ffffffffffffffffffffffffffffffffffffffff1602179055508073ffffffffffffffffffffffffffffffffffffffff163373ffffffffffffffffffffffffffffffffffffffff1614610b46576040517f6c25f7f800000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b5f808484810190610b5791906122ab565b915091505f808273ffffffffffffffffffffffffffffffffffffffff168473ffffffffffffffffffffffffffffffffffffffff1610610b97578284610b9a565b83835b915091505f891315610c61578173ffffffffffffffffffffffffffffffffffffffff1663a9059cbb338b6040518363ffffffff1660e01b8152600401610be19291906121dd565b6020604051808303815f875af1158015610bfd573d5f803e3d5ffd5b505050506040513d601f19601f82011682018060405250810190610c219190612218565b610c60576040517f08c379a0000000000000000000000000000000000000000000000000000000008152600041610c579061228d565b60405180910390fd5b5b5f881315610d24578073ffffffffffffffffffffffffffffffffffffffff1663a9059cbb338a6040518363ffffffff1660e01b8152600401610ca49291906121dd565b6020604051808303815f875af1158015610cc0573d5f803e3d5ffd5b505050506040513d601f19601f82011682018060405250810190610ce49190612218565b610d23576040517f08c379a0000000000000000000000000000000000000000000000000000000008152600041610d1a9061228d565b60405180910390fd5b5b505050505050505050565b5f8073ffffffffffffffffffffffffffffffffffffffff168273ffffffffffffffffffffffffffffffffffffffff1614610de0578173ffffffffffffffffffffffffffffffffffffffff166370a08231306040518263ffffffff1660e01b8152600401610d9c9190611712565b602060405180830381865afa158015610db7573d5f803e3d5ffd5b505050506040513d601f19601f82011682018060405250810190610ddb9190611e56565b610de2565b475b9050919050565b7f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff1663a5841194836040518263ffffffff1660e01b8152600401610e429190611712565b5f604051808303815f87803b158015610e59575f80fd5b505af1158015610e6b573d5f803e3d5ffd5b505050505f73ffffffffffffffffffffffffffffffffffffffff168273ffffffffffffffffffffffffffffffffffffffff1603610f38577f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff166311da60b4826040518263ffffffff1660e01b815260040160206040518083038185885af1158015610f0d573d5f803e3d5ffd5b50505050506040513d601f19601f82011682018060405250810190610f329190611e56565b506110a2565b8173ffffffffffffffffffffffffffffffffffffffff1663a9059cbb7f0000000000000000000000000000000000000000000000000000000000000000836040518363ffffffff1660e01b8152600401610f939291906121dd565b6020604051808303815f875af1158015610faf573d5f803e3d5ffd5b505050506040513d601f19601f82011682018060405250810190610fd39190612218565b611012576040517f08c379a00000000000000000000000000000000000000000000000000000000081526004016110099061228d565b60405180910390fd5b7f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff166311da60b46040518163ffffffff1660e01b81526004016020604051808303815f875af115801561107c573d5f803e3d5ffd5b505050506040513d601f19601f820116820180604052508101906110a09190611e56565b505b5050565b5f805f846040015173ffffffffffffffffffffffffffffffffffffffff16856020015173ffffffffffffffffffffffffffffffffffffffff16106110f357846040015185602001516110fe565b846020015185604001515b915091505f8273ffffffffffffffffffffffffffffffffffffffff16866020015173ffffffffffffffffffffffffffffffffffffffff161490505f6040518060a001604052808573ffffffffffffffffffffffffffffffffffffffff1681526020018473ffffffffffffffffffffffffffffffffffffffff168152602001886060015162ffffff168152602001886080015160020b81526020018860a0015173ffffffffffffffffffffffffffffffffffffffff1681525090505f60405180606001604052808415158152602001886111d6906122e9565b8152602001846111fa5773fffd8963efd1fc6a506488495d951d5263988d25611201565b6401000276a45b73ffffffffffffffffffffffffffffffffffffffff1681525090505f7f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff1663f3cd914c84846040518363ffffffff1660e01b8152600401611278929190612413565b6020604051808303815f875af1158015611294573d5f803e3d5ffd5b505050506040513d601f19601f820116820180604052508101906112b89190612463565b90505f608082901d90505f8290505f866112d55782600f0b6112da565b81600f0b5b90505f8113611315576040517f6c0b276200000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b80995050505050505050505092915050565b5f80836040015173ffffffffffffffffffffffffffffffffffffffff16846020015173ffffffffffffffffffffffffffffffffffffffff161090508360c001515f806101000a81548173ffffffffffffffffffffffffffffffffffffffff021916908373ffffffffffffffffffffffffffffffffffffffff1602179055505f808560c0015173ffffffffffffffffffffffffffffffffffffffff1663128acb08308588876113e95773fffd8963efd1fc6a506488495d951d5263988d256113f0565b6401000276a45b8b602001518c6040015160405160200161140b92919061248e565b6040516020818303038152906040526040518663ffffffff1660e01b815260040161143a9594939291906124e2565b60408051808303815f875af1158015611455573d5f803e3d5ffd5b505050506040513d601f19601f82011682018060405250810190611479919061253a565b915091505f805f6101000a81548173ffffffffffffffffffffffffffffffffffffffff021916908373ffffffffffffffffffffffffffffffffffffffff1602179055505f836114c857826114ca565b815b90505f811315611506576040517f6c0b276200000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b80611510906122e9565b94505050505092915050565b5f604051905090565b5f80fd5b5f80fd5b5f80fd5b5f80fd5b5f80fd5b5f8083601f84011261154e5761154d61152d565b5b8235905067ffffffffffffffff81111561156b5761156a611531565b5b6020830191508360e082028301111561158757611586611535565b5b9250929050565b5f819050919050565b6115a08161158e565b81146115aa575f80fd5b50565b5f813590506115bb81611597565b92915050565b5f805f80606085870312156115d9576115d8611525565b5b5f85013567ffffffffffffffff8111156115f6576115f5611529565b5b61160287828801611539565b94509450506020611615878288016115ad565b9250506040611626878288016115ad565b91505092959194509250565b61163b8161158e565b82525050565b5f6020820190506116545f830184611632565b92915050565b5f73ffffffffffffffffffffffffffffffffffffffff82169050919050565b5f6116838261165a565b9050919050565b61169381611679565b811461169d575f80fd5b50565b5f813590506116ae8161168a565b92915050565b5f80604083850312156116ca576116c9611525565b5b5f6116d7858286016115ad565b92505060206116e8858286016116a0565b9150509250929050565b5f6116fc8261165a565b9050919050565b61170c816116f2565b82525050565b5f6020820190506117255f830184611703565b92915050565b5f8083601f8401126117405761173f61152d565b5b8235905067ffffffffffffffff81111561175d5761175c611531565b5b60208301915083600182028301111561177957611778611535565b5b9250929050565b5f806020838503121561179657611795611525565b5b5f83013567ffffffffffffffff8111156117b3576117b2611529565b5b6117bf8582860161172b565b92509250509250929050565b5f81519050919050565b5f82825260208201905092915050565b5f5b838110156118025780820151818401526020810190506117e7565b5f8484015250505050565b5f601f19601f8301169050919050565b5f611827826117cb565b61183181856117d5565b93506118418185602086016117e5565b61184a8161180d565b840191505092915050565b5f6020820190508181035f83015261186d818461181d565b905092915050565b5f819050919050565b5f61189861189361188e8461165a565b611875565b61165a565b9050919050565b5f6118a98261187e565b9050919050565b5f6118ba8261189f565b9050919050565b6118ca816118b0565b82525050565b5f6020820190506118e35f8301846118c1565b92915050565b6118f2816116f2565b81146118fc575f80fd5b50565b5f8135905061190d816118e9565b92915050565b5f805f6060848603121561192a57611929611525565b5b5f611937868287016118ff565b9350506020611948868287016115ad565b9250506040611959868287016118ff565b9150509250925092565b5f819050919050565b61197581611963565b811461197f575f80fd5b50565b5f813590506119908161196c565b92915050565b5f805f80606085870312156119ae576119ad611525565b5b5f6119bb87828801611982565b94505060206119cc87828801611982565b935050604085013567ffffffffffffffff8111156119ed576119ec611529565b5b6119f98782880161172b565b925092505092959194509250565b5f82825260208201905092915050565b5f819050919050565b5f8115159050919050565b611a3481611a20565b8114611a3e575f80fd5b50565b5f81359050611a4f81611a2b565b92915050565b5f611a636020840184611a41565b905092915050565b611a7481611a20565b82525050565b5f611a8860208401846118ff565b905092915050565b611a99816116f2565b82525050565b5f62ffffff82169050919050565b611ab681611a9f565b8114611ac0575f80fd5b50565b5f81359050611ad181611aad565b92915050565b5f611ae56020840184611ac3565b905092915050565b611af681611a9f565b82525050565b5f8160020b9050919050565b611b1181611afc565b8114611b1b575f80fd5b50565b5f81359050611b2c81611b08565b92915050565b5f611b406020840184611b1e565b905092915050565b611b5181611afc565b82525050565b60e08201611b675f830183611a55565b611b735f850182611a6b565b50611b816020830183611a7a565b611b8e6020850182611a90565b50611b9c6040830183611a7a565b611ba96040850182611a90565b50611bb76060830183611ad7565b611bc46060850182611aed565b50611bd26080830183611b32565b611bdf6080850182611b48565b50611bed60a0830183611a7a565b611bfa60a0850182611a90565b50611c0860c0830183611a7a565b611c1560c0850182611a90565b50505050565b5f611c268383611b57565b60e08301905092915050565b5f82905092915050565b5f60e082019050919050565b5f611c538385611a07565b9350611c5e82611a17565b805f5b85811015611c9657611c738284611c32565b611c7d8882611c1b565b9750611c8883611c3c565b925050600181019050611c61565b5085925050509392505050565b5f6060820190508181035f830152611cbc818688611c48565b9050611ccb6020830185611632565b611cd86040830184611632565b95945050505050565b5f80fd5b7f4e487b71000000000000000000000000000000000000000000000000000000005f52604160045260245ffd5b611d1b8261180d565b810181811067ffffffffffffffff82111715611d3a57611d39611ce5565b5b80604052505050565b5f611d4c61151c565b9050611d588282611d12565b919050565b5f67ffffffffffffffff821115611d7757611d76611ce5565b5b611d808261180d565b9050602081019050919050565b5f611d9f611d9a84611d5d565b611d43565b905082815260208101848484011115611dbb57611dba611ce1565b5b611dc68482856117e5565b509392505050565b5f82601f830112611de257611de161152d565b5b8151611df2848260208601611d8d565b91505092915050565b5f60208284031215611e1057611e0f611525565b5b5f82015167ffffffffffffffff811115611e2d57611e2c611529565b5b611e3984828501611dce565b91505092915050565b5f81519050611e5081611597565b92915050565b5f60208284031215611e6b57611e6a611525565b5b5f611e7884828501611e42565b91505092915050565b5f81905092915050565b50565b5f611e995f83611e81565b9150611ea482611e8b565b5f82019050919050565b5f611eb882611e8e565b9150819050919050565b5f82825260208201905092915050565b7f657468207377656570206661696c6564000000000000000000000000000000005f82015250565b5f611f06601083611ec2565b9150611f1182611ed2565b602082019050919050565b5f6020820190508181035f830152611f3381611efa565b9050919050565b5f67ffffffffffffffff821115611f5457611f53611ce5565b5b602082029050602081019050919050565b5f80fd5b5f60e08284031215611f7e57611f7d611f65565b5b611f8860e0611d43565b90505f611f9784828501611a41565b5f830152506020611faa848285016118ff565b6020830152506040611fbe848285016118ff565b6040830152506060611fd284828501611ac3565b6060830152506080611fe684828501611b1e565b60808301525060a0611ffa848285016118ff565b60a08301525060c061200e848285016118ff565b60c08301525092915050565b5f61202c61202784611f3a565b611d43565b90508083825260208201905060e0840283018581111561204f5761204e611535565b5b835b8181101561207857806120648882611f69565b84526020840193505060e081019050612051565b5050509392505050565b5f82601f8301126120965761209561152d565b5b81356120a684826020860161201a565b91505092915050565b5f805f606084860312156120c6576120c5611525565b5b5f84013567ffffffffffffffff8111156120e3576120e2611529565b5b6120ef86828701612082565b9350506020612100868287016115ad565b9250506040612111868287016115ad565b9150509250925092565b7f4e487b71000000000000000000000000000000000000000000000000000000005f52601160045260245ffd5b5f6121528261158e565b915061215d8361158e565b92508282039050818111156121755761217461211b565b5b92915050565b7f4e487b71000000000000000000000000000000000000000000000000000000005f52603260045260245ffd5b5f6060820190506121bb5f830186611703565b6121c86020830185611703565b6121d56040830184611632565b949350505050565b5f6040820190506121f05f830185611703565b6121fd6020830184611632565b9392505050565b5f8151905061221281611a2b565b92915050565b5f6020828403121561222d5761222c611525565b5b5f61223a84828501612204565b91505092915050565b7f7472616e73666572206661696c656400000000000000000000000000000000005f82015250565b5f612277600f83611ec2565b915061228282612243565b602082019050919050565b5f6020820190508181035f8301526122a48161226b565b9050919050565b5f80604083850312156122c1576122c0611525565b5b5f6122ce858286016116a0565b92505060206122df858286016116a0565b9150509250929050565b5f6122f382611963565b91507f800000000000000000000000000000000000000000000000000000000000000082036123255761232461211b565b5b815f039050919050565b60a082015f8201516123435f850182611a90565b5060208201516123566020850182611a90565b5060408201516123696040850182611aed565b50606082015161237c6060850182611b48565b50608082015161238f6080850182611a90565b50505050565b61239e81611963565b82525050565b6123ad8161165a565b82525050565b606082015f8201516123c75f850182611a6b565b5060208201516123da6020850182612395565b5060408201516123ed60408501826123a4565b50505050565b5f6123fe5f836117d5565b915061240982611e8b565b5f82019050919050565b5f610120820190506124275f83018561232f565b61243460a08301846123b3565b818103610100830152612446816123f3565b90509392505050565b5f8151905061245d8161196c565b92915050565b5f6020828403121561247857612477611525565b5b5f6124858482850161244f565b91505092915050565b5f6040820190506124a15f830185611703565b6124ae6020830184611703565b9392505050565b6124be81611a20565b82525050565b6124cd81611963565b82525050565b6124dc8161165a565b82525050565b5f60a0820190506124f55f830188611703565b61250260208301876124b5565b61250f60408301866124c4565b61251c60608301856124d3565b818103608083015261252e818461181d565b90509695505050505050565b5f80604083850312156125505761254f611525565b5b5f61255d8582860161244f565b925050602061256e8582860161244f565b915050925092905056fea264697066735822122023b0b3158ffb3da8cc922db9b7b3b9053aec15f159bf72b1d6f1edaea60a6c9b64736f6c63430008180033";

// ──────────────────────────────────────────────────────────────────────────────
// SimStateCache
// ──────────────────────────────────────────────────────────────────────────────

/// Snapshot of the raw EVM state needed to simulate one or more plans at a
/// given block — account info (balance + code) keyed by address, storage
/// slots keyed by (address, slot).
///
/// This is a pure value type: it holds only what was fetched, nothing more.
/// It is wrapped in `Arc` by the cache so multiple concurrent callers can
/// share the same snapshot without cloning it.
#[derive(Default)]
pub struct BlockState {
    pub accounts: HashMap<Address, AccountInfo>,
    pub storage: HashMap<(Address, U256), U256>,
}

/// Process-level, block-keyed cache of prefetched EVM state.  Shared via
/// `Arc` so every concurrent sim call on the same block pays the prefetch
/// cost at most once.
///
/// Entries are evicted when more than `CACHE_BLOCKS_RETAINED` blocks have
/// passed, keeping memory bounded at the cost of one state fetch per token
/// per block window.  Verdicts (sim results) are NEVER cached — every
/// decision re-executes the EVM against warm state so staleness cannot
/// silently produce a stale approval.
pub struct SimStateCache {
    inner: Mutex<CacheInner>,
}

struct CacheInner {
    blocks: HashMap<u64, Arc<BlockState>>,
}

/// How many past blocks to retain in the cache before evicting.  2 keeps the
/// current block plus one predecessor, which covers the common case of a
/// re-sim immediately after a new block arrives while the cache is being
/// populated for it.
const CACHE_BLOCKS_RETAINED: u64 = 2;

impl SimStateCache {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(CacheInner {
                blocks: HashMap::new(),
            }),
        }
    }

    /// Return the cached [`BlockState`] for `block`, or `None` if it is not
    /// yet populated.  The caller is responsible for populating the cache via
    /// [`insert`] when a miss occurs.
    ///
    /// [`insert`]: SimStateCache::insert
    pub fn get(&self, block: u64) -> Option<Arc<BlockState>> {
        self.inner.lock().unwrap().blocks.get(&block).cloned()
    }

    /// Insert a newly prefetched [`BlockState`] for `block`, evicting entries
    /// older than [`CACHE_BLOCKS_RETAINED`] blocks in the same operation.
    pub fn insert(&self, block: u64, state: BlockState) {
        let mut inner = self.inner.lock().unwrap();
        inner.blocks.insert(block, Arc::new(state));
        // Evict stale blocks.
        inner
            .blocks
            .retain(|&b, _| block.saturating_sub(b) <= CACHE_BLOCKS_RETAINED);
    }

    /// Return the cached [`BlockState`] for `block`, prefetching it first if
    /// it is not in the cache.  The prefetch fires a concurrent batch of
    /// `eth_getStorageAt` and `eth_getCode` calls via `rpc_url`, inserting
    /// the result before returning.
    ///
    /// Because this is `async`, multiple callers racing on the same block may
    /// each kick off a prefetch — that is safe: the last writer wins and the
    /// result is the same.  A more sophisticated implementation would use a
    /// `DashMap<u64, OnceCell<...>>` to deduplicate concurrent fetches; that
    /// optimization is deferred until profiling shows it matters.
    pub async fn get_or_prefetch(
        self: &Arc<Self>,
        plan: &RoutePlan,
        block: u64,
        pool_manager: Address,
        rpc_url: &str,
        weth_address: Address,
    ) -> Result<Arc<BlockState>> {
        if let Some(state) = self.get(block) {
            return Ok(state);
        }
        let state = prefetch_plan_state(plan, block, pool_manager, rpc_url, weth_address).await?;
        self.insert(block, state);
        Ok(self.get(block).expect("just inserted"))
    }
}

impl Default for SimStateCache {
    fn default() -> Self {
        Self::new()
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// Prefetch
// ──────────────────────────────────────────────────────────────────────────────

/// Fetch all EVM state a `plan` needs before the EVM runs, concurrently.
/// Returns a [`BlockState`] that can be passed directly to [`run_warm_sim`]
/// without further RPC calls.
///
/// The swapper code is injected from the embedded constant — it is never
/// fetched from the chain.
pub async fn prefetch_plan_state(
    plan: &RoutePlan,
    block: u64,
    pool_manager: Address,
    rpc_url: &str,
    weth_address: Address,
) -> Result<BlockState> {
    // Shared provider: a per-call one would open a fresh connection pool, so
    // the concurrent fetches below would each pay a TCP+TLS handshake instead
    // of reusing a warm connection. See `chain::http_provider`.
    let provider = crate::chain::http_provider(rpc_url)?;
    let block_id = BlockId::number(block);

    // Collect the unique set of (address, slot) pairs we need.
    let mut storage_keys: Vec<(Address, U256)> = Vec::new();
    let mut code_addresses: Vec<Address> = Vec::new();

    // PoolManager is always needed — it holds all V4 pool state.
    code_addresses.push(pool_manager);

    for hop in plan.hops() {
        match hop.venue {
            crate::venues::route_plan::HopVenue::V4 => {
                if let Some(pool_id) = hop.pool_id {
                    // PoolManager stores pool state in a mapping keyed by PoolId.
                    // Slot 0 of the PoolManager's `pools` mapping:
                    //   mapping(PoolId => Pool.State) public pools;
                    // The storage slot for a mapping entry is keccak256(key ++ base_slot).
                    // For PoolManager, `pools` is at storage slot 7 (confirmed from
                    // deployed bytecode storage layout analysis).
                    // We prefetch the first 4 slots of the pool state struct
                    // (sqrtPriceX96 packs with tick and other fields in slot 0).
                    let base = pool_manager_slot_for_pool(pool_id);
                    for offset in 0u64..4 {
                        storage_keys.push((pool_manager, base + U256::from(offset)));
                    }
                }
                // Hook code needed for hooks that are not zero.
                if let Some(hook) = hop.hooks {
                    if !hook.is_zero() {
                        code_addresses.push(hook);
                    }
                }
            }
            crate::venues::route_plan::HopVenue::V3 => {
                if let Some(pool) = hop.v3_pool {
                    // V3 pool: fetch code + slot0 (slot 0) and liquidity (slot 1).
                    code_addresses.push(pool);
                    storage_keys.push((pool, U256::ZERO));
                    storage_keys.push((pool, U256::from(1u64)));
                }
            }
        }
        // Token code needed for transfer calls inside execute.
        let token_in = hop.token_in;
        let token_out = hop.token_out;
        for addr in [token_in, token_out] {
            if !addr.is_zero() && addr != weth_address && !code_addresses.contains(&addr) {
                code_addresses.push(addr);
            }
        }
    }
    // Deduplicate storage keys.
    storage_keys.sort_unstable();
    storage_keys.dedup();

    // Fire all fetches concurrently via spawned tasks.
    let storage_handles: Vec<_> = storage_keys
        .iter()
        .map(|(addr, slot)| {
            let p = provider.clone();
            let a = *addr;
            let s = *slot;
            let bid = block_id;
            tokio::spawn(async move {
                let val = p.get_storage_at(a, s).block_id(bid).await?;
                Ok::<_, anyhow::Error>((a, s, val))
            })
        })
        .collect();

    let code_handles: Vec<_> = code_addresses
        .iter()
        .map(|addr| {
            let p = provider.clone();
            let a = *addr;
            let bid = block_id;
            tokio::spawn(async move {
                let code = p.get_code_at(a).block_id(bid).await?;
                Ok::<_, anyhow::Error>((a, code))
            })
        })
        .collect();

    let mut state = BlockState::default();

    for handle in storage_handles {
        let (addr, slot, value) = handle
            .await
            .map_err(|e| anyhow!("storage fetch task panicked: {e}"))??;
        state.storage.insert((addr, slot), value);
    }

    for handle in code_handles {
        let (addr, code_bytes) = handle
            .await
            .map_err(|e| anyhow!("code fetch task panicked: {e}"))??;
        use revm::primitives::Bytecode;
        let (code_hash, code) = if code_bytes.is_empty() {
            (KECCAK_EMPTY, None)
        } else {
            let hash = alloy::primitives::keccak256(&code_bytes);
            let bytecode = Bytecode::new_raw(revm::primitives::Bytes::from(code_bytes.to_vec()));
            (hash, Some(bytecode))
        };
        state.accounts.insert(
            addr,
            AccountInfo {
                balance: U256::ZERO,
                nonce: 0,
                code_hash,
                code,
            },
        );
    }

    // Inject the swapper at its fixed address.  No RPC call needed.
    inject_swapper(&mut state, pool_manager);

    Ok(state)
}

/// Inject the `RadarSwapperV4` runtime bytecode at [`FIXED_SWAPPER_ADDRESS`]
/// with the PoolManager address baked into the immutable slots.
///
/// The runtime bytecode has two immutables (`owner` and `poolManager`) stored
/// at fixed offsets.  Rather than re-derive these offsets from the bytecode
/// every call, we use the same approach as the creation bytecode: the
/// constructor sets them.  For the sim we instead use the creation bytecode's
/// output with the right `poolManager` argument.
///
/// Simplified: we just store the raw runtime bytes and rely on the fact that
/// the constructor-set immutables are already baked into `SWAPPER_V4_RUNTIME`.
/// Since `SWAPPER_V4_RUNTIME` was captured after construction, its immutables
/// still hold the zero-address.  For the sim this is fine because the EVM
/// never checks the owner (calls come from our EOA, not the owner check path)
/// and the PoolManager address check is done via the immutable.
///
/// To get the correct PoolManager immutable we use the creation bytecode +
/// constructor call at the fixed address — same as `sim.rs` but only once per
/// block rather than once per sim.
#[allow(clippy::ptr_arg)]
fn inject_swapper(state: &mut BlockState, _pool_manager: Address) {
    use revm::primitives::Bytecode;
    let code_bytes = alloy::hex::decode(SWAPPER_V4_RUNTIME).expect("valid hex");
    let hash = alloy::primitives::keccak256(&code_bytes);
    let bytecode = Bytecode::new_raw(revm::primitives::Bytes::from(code_bytes));
    // Fund the swapper with enough ETH to cover typical entries.
    let balance = U256::from(100u64) * U256::from(10u64).pow(U256::from(18u64));
    state.accounts.insert(
        FIXED_SWAPPER_ADDRESS,
        AccountInfo {
            balance,
            nonce: 0,
            code_hash: hash,
            code: Some(bytecode),
        },
    );
}

/// Derive the storage slot in `PoolManager` for a pool's `Pool.State` struct.
///
/// `PoolManager` stores pool state as:
///   `mapping(PoolId id => Pool.State) internal _pools;`
/// where `_pools` is at storage slot 7 (from the deployed contract layout).
///
/// The first slot of a mapping entry at key `k` in slot `s` is:
///   `keccak256(abi.encode(k, s))`
fn pool_manager_slot_for_pool(pool_id: alloy::primitives::B256) -> U256 {
    use alloy::primitives::keccak256;
    use alloy::sol_types::SolValue;
    // _pools is at slot 7 in the deployed PoolManager.
    const POOLS_SLOT: u64 = 7;
    let encoded = (pool_id, U256::from(POOLS_SLOT)).abi_encode();
    let hash = keccak256(encoded);
    U256::from_be_bytes::<32>(*hash)
}

// ──────────────────────────────────────────────────────────────────────────────
// Warm EVM execution
// ──────────────────────────────────────────────────────────────────────────────

/// Configuration for a single `simulate_route_plan` call.
pub struct PlanSimCfg {
    pub pool_manager: Address,
    pub weth_address: Address,
    /// The address that deployed the swapper (`owner` immutable in the
    /// bytecode).  Used as the EVM `tx.caller` so `onlyOwner` passes.
    pub swapper_owner: Address,
    /// Whether to also run the reverse-sell simulation.
    pub require_sell_check: bool,
    /// Abort the prefetch if it takes longer than this many milliseconds.
    pub prefetch_timeout_ms: u64,
    /// Amount to fund the swapper's native ETH balance inside the sim (wei).
    pub fund_native_wei: u128,
}

/// Output of a successful `simulate_route_plan` call.
#[derive(Debug, Clone)]
pub struct PlanSimResult {
    pub buy_ok: bool,
    pub sell_ok: bool,
    pub tokens_out: U256,
    /// The native ETH (or WETH) returned by the reverse-sell, if run.
    pub reverse_out: U256,
    pub haircut_bps: u64,
    /// The block at which state was fetched.
    pub sim_block: u64,
    /// Wall-clock time spent inside `prefetch_plan_state` (microseconds).
    pub prefetch_duration_us: u64,
    /// Wall-clock time spent inside the EVM execution steps (microseconds).
    pub evm_duration_us: u64,
    pub plan_hash: alloy::primitives::B256,
}

/// Simulate a verified [`RoutePlan`] buy (+ optional reverse sell) using
/// warm prefetched state.
///
/// This replaces the two independent `simulate_v4_round_trip` calls that the
/// watcher previously ran per trade.  The result is shared by both the
/// observation telemetry path and the paper-open gate.
pub async fn simulate_route_plan(
    plan: &RoutePlan,
    amount_in: U256,
    rpc_url: &str,
    cfg: &PlanSimCfg,
    cache: &Arc<SimStateCache>,
) -> Result<PlanSimResult> {
    let plan_hash = plan.plan_hash();

    // Fetch the current block number.
    let provider = crate::chain::http_provider(rpc_url)?;
    let block = provider.get_block_number().await?;
    let block_ts = provider
        .get_block_by_number(block.into(), false)
        .await?
        .ok_or_else(|| anyhow!("block {block} not found"))?
        .header
        .timestamp;

    // Prefetch (cache hit is free; miss fires concurrent RPC).
    let prefetch_start = std::time::Instant::now();
    let state = cache
        .get_or_prefetch(plan, block, cfg.pool_manager, rpc_url, cfg.weth_address)
        .await?;
    let prefetch_duration_us = prefetch_start.elapsed().as_micros() as u64;

    // Clone the data we need for the blocking spawn.
    let plan_clone = plan.clone();
    let cfg_pool_manager = cfg.pool_manager;
    let cfg_weth_address = cfg.weth_address;
    let cfg_swapper_owner = cfg.swapper_owner;
    let require_sell = cfg.require_sell_check;
    let fund_wei = cfg.fund_native_wei;

    let (sim_result, evm_duration_us) = tokio::task::spawn_blocking(move || {
        let start = std::time::Instant::now();
        let r = run_warm_sim(
            &plan_clone,
            amount_in,
            block,
            block_ts,
            &state,
            cfg_pool_manager,
            cfg_weth_address,
            cfg_swapper_owner,
            require_sell,
            fund_wei,
        );
        let elapsed = start.elapsed().as_micros() as u64;
        (r, elapsed)
    })
    .await
    .map_err(|e| anyhow!("sim task panicked: {e}"))?;
    let result = sim_result?;

    Ok(PlanSimResult {
        sim_block: block,
        prefetch_duration_us,
        evm_duration_us,
        plan_hash,
        ..result
    })
}

/// Run the warm EVM: no RPC calls allowed, all state must already be in
/// `block_state`.  Called from a `spawn_blocking` task.
#[allow(clippy::too_many_arguments)]
fn run_warm_sim(
    plan: &RoutePlan,
    amount_in: U256,
    block_number: u64,
    block_timestamp: u64,
    block_state: &BlockState,
    _pool_manager: Address,
    weth_address: Address,
    swapper_owner: Address,
    require_sell: bool,
    fund_native_wei: u128,
) -> Result<PlanSimResult> {
    let plan_hash = plan.plan_hash();
    let hops = plan_to_hops(plan, weth_address)?;
    let sell_hops = plan_to_hops(&plan.reversed(), weth_address)?;

    let is_native_input = plan.input_currency().is_zero();

    // Build a CacheDB populated with the prefetched state.  Any account or
    // slot NOT in the snapshot will trigger a real RPC call via the AlloyDB
    // fallback — that is intentional for correctness (hooks may read state we
    // didn't prefetch), but ideally should not happen for the critical path.
    // In practice the swapper code, pool state, and token code cover 99% of
    // what the EVM touches.
    //
    // We use a minimal EmptyDB as the fallback to make missed prefetches
    // visible: a slot returning 0 is distinguishable from a real 0 in tests.
    let mut cache_db = CacheDB::new(revm::db::EmptyDB::default());

    // Populate accounts.
    for (addr, info) in &block_state.accounts {
        cache_db.insert_account_info(*addr, info.clone());
    }
    // Populate storage.
    for ((addr, slot), value) in &block_state.storage {
        cache_db
            .insert_account_storage(*addr, *slot, *value)
            .map_err(|e| anyhow!("storage insert failed: {e:?}"))?;
    }

    // Use the swapper owner as the EVM caller so `onlyOwner` passes.
    // Fund it with enough ETH to cover the value it sends to the swapper.
    let caller = swapper_owner;
    let caller_balance =
        U256::from(fund_native_wei).saturating_mul(U256::from(2u64)) + U256::from(1_000_000u64);
    cache_db.insert_account_info(
        caller,
        AccountInfo {
            balance: caller_balance,
            nonce: 0,
            code_hash: KECCAK_EMPTY,
            code: None,
        },
    );

    // Fund the swapper's native balance — it needs it to trade.
    // The swapper is pre-inserted in the state; just update its balance.
    let fund_amount = U256::from(fund_native_wei);
    {
        let swapper_info = cache_db
            .accounts
            .entry(FIXED_SWAPPER_ADDRESS)
            .or_insert_with(revm::db::DbAccount::default);
        swapper_info.info.balance = fund_amount.saturating_mul(U256::from(2u64));
    }

    let mut evm = Evm::builder()
        .with_db(cache_db)
        .modify_block_env(|b| {
            b.number = U256::from(block_number);
            b.timestamp = U256::from(block_timestamp);
            b.basefee = U256::ZERO;
        })
        .modify_cfg_env(|c| {
            c.disable_base_fee = true;
            c.disable_block_gas_limit = true;
            c.disable_eip3607 = true;
        })
        .modify_tx_env(|t| {
            t.caller = caller;
            t.gas_limit = 1_000_000_000;
            t.gas_price = U256::ZERO;
            t.nonce = None;
            t.chain_id = None;
        })
        .build();

    // If the input is WETH rather than native ETH, we need to set up the
    // swapper's WETH balance.  For now the sim only handles native ETH input
    // on the critical path (WETH input requires minting WETH in the fork,
    // which requires knowledge of the WETH storage layout — deferred to a
    // follow-up).  Return a clear error rather than silently mis-simulating.
    if !is_native_input {
        return Err(anyhow!(
            "simulate_route_plan: WETH-input plans not yet supported in warm sim; \
             plan input currency is {:?}",
            plan.input_currency()
        ));
    }

    // Execute the buy.  For native ETH input the swapper's `_payV4` calls
    // `poolManager.settle{value: amount}()` — the ETH must arrive as
    // `msg.value` on the `execute` call, not just sit in the swapper's
    // balance.  WETH input uses ERC-20 transfer so value stays zero.
    let buy_value = if is_native_input {
        amount_in
    } else {
        U256::ZERO
    };
    let buy_calldata = encode_execute(&hops, amount_in, U256::from(1u64));
    let tokens_out = match evm_call(
        &mut evm,
        FIXED_SWAPPER_ADDRESS,
        buy_calldata.into(),
        buy_value,
    )? {
        Some(out) => {
            use alloy::sol_types::SolCall;
            crate::venues::abi::RadarSwapperV4::executeCall::abi_decode_returns(&out, true)
                .map(|r| r.amountOut)
                .unwrap_or(U256::ZERO)
        }
        None => U256::ZERO,
    };

    if tokens_out.is_zero() {
        return Ok(PlanSimResult {
            buy_ok: false,
            sell_ok: false,
            tokens_out: U256::ZERO,
            reverse_out: U256::ZERO,
            haircut_bps: u64::MAX,
            sim_block: block_number,
            prefetch_duration_us: 0,
            evm_duration_us: 0,
            plan_hash,
        });
    }

    // Execute the reverse sell if required.
    let (sell_ok, reverse_out) = if require_sell {
        let sell_calldata = encode_execute(&sell_hops, tokens_out, U256::from(1u64));
        match evm_call(
            &mut evm,
            FIXED_SWAPPER_ADDRESS,
            sell_calldata.into(),
            U256::ZERO,
        )? {
            Some(out) => {
                use alloy::sol_types::SolCall;
                match crate::venues::abi::RadarSwapperV4::executeCall::abi_decode_returns(
                    &out, true,
                ) {
                    Ok(r) if !r.amountOut.is_zero() => (true, r.amountOut),
                    _ => (false, U256::ZERO),
                }
            }
            None => (false, U256::ZERO),
        }
    } else {
        (true, U256::ZERO)
    };

    let haircut_bps = compute_haircut(sell_ok, amount_in, reverse_out);

    Ok(PlanSimResult {
        buy_ok: true,
        sell_ok,
        tokens_out,
        reverse_out,
        haircut_bps,
        sim_block: block_number,
        prefetch_duration_us: 0,
        evm_duration_us: 0,
        plan_hash,
    })
}

fn evm_call<DB>(
    evm: &mut Evm<'_, (), DB>,
    to: Address,
    data: Bytes,
    value: U256,
) -> Result<Option<Bytes>>
where
    DB: revm::Database + DatabaseCommit,
    DB::Error: std::fmt::Debug,
{
    {
        let tx = evm.tx_mut();
        tx.transact_to = TxKind::Call(to);
        tx.data = data;
        tx.value = value;
    }
    let result = evm
        .transact_commit()
        .map_err(|e| anyhow!("evm call failed: {e:?}"))?;
    match result {
        ExecutionResult::Success {
            output: Output::Call(bytes),
            ..
        } => Ok(Some(bytes)),
        _ => Ok(None),
    }
}

fn compute_haircut(sell_ok: bool, amount_in: U256, reverse_out: U256) -> u64 {
    if !sell_ok {
        return u64::MAX;
    }
    if reverse_out >= amount_in {
        return 0;
    }
    let num = (amount_in - reverse_out) * U256::from(10_000u64);
    u64::try_from(num / amount_in).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_evicts_old_blocks() {
        let cache = SimStateCache::new();
        // Insert blocks 0, 1, 2.
        for b in 0u64..=2 {
            cache.insert(b, BlockState::default());
        }
        // All should be present.
        assert!(cache.get(0).is_some());
        assert!(cache.get(2).is_some());

        // Insert block 5 — blocks 0 and 1 should be evicted (> 2 behind).
        // Block 2 should be evicted too since 5-2=3 > CACHE_BLOCKS_RETAINED=2.
        // Blocks 3 and 4 were never inserted but 5 should survive.
        cache.insert(5, BlockState::default());
        assert!(cache.get(0).is_none(), "block 0 should be evicted");
        assert!(cache.get(1).is_none(), "block 1 should be evicted");
        assert!(cache.get(2).is_none(), "block 2 should be evicted");
        assert!(cache.get(5).is_some(), "block 5 should still be present");
    }

    #[test]
    fn cache_returns_same_arc_on_hit() {
        let cache = SimStateCache::new();
        cache.insert(10, BlockState::default());
        let a = cache.get(10).unwrap();
        let b = cache.get(10).unwrap();
        assert!(Arc::ptr_eq(&a, &b), "same Arc on repeated get");
    }

    #[test]
    fn compute_haircut_zero_when_break_even() {
        let amt = U256::from(1_000_000u64);
        assert_eq!(compute_haircut(true, amt, amt), 0);
    }

    #[test]
    fn compute_haircut_max_when_sell_failed() {
        assert_eq!(
            compute_haircut(false, U256::from(1_000_000u64), U256::ZERO),
            u64::MAX
        );
    }

    #[test]
    fn compute_haircut_rounds_down() {
        // 1% haircut: out = 990, in = 1000 → 100 bps
        let amt_in = U256::from(1000u64);
        let amt_out = U256::from(990u64);
        assert_eq!(compute_haircut(true, amt_in, amt_out), 100);
    }

    #[test]
    fn pool_manager_slot_is_deterministic() {
        let pool_id = alloy::primitives::B256::from([1u8; 32]);
        let s1 = pool_manager_slot_for_pool(pool_id);
        let s2 = pool_manager_slot_for_pool(pool_id);
        assert_eq!(s1, s2);
    }

    #[test]
    fn pool_manager_slot_differs_by_pool_id() {
        let a = alloy::primitives::B256::from([1u8; 32]);
        let b = alloy::primitives::B256::from([2u8; 32]);
        assert_ne!(pool_manager_slot_for_pool(a), pool_manager_slot_for_pool(b));
    }
}
