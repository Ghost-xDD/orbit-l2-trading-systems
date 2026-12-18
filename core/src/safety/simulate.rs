//! In-process EVM honeypot simulation.
//!
//! Reproduces the Foundry reference harness at
//! `validation/test/HoneypotSim.t.sol` inside `revm`: fork the latest chain
//! state over RPC, fund a fresh wallet, buy the token from its Uniswap V3
//! pool with WETH, transfer the tokens to a second fresh wallet, sell them
//! back to WETH, and compute the round-trip haircut in bps. Any revert on the
//! buy/transfer/sell path flags the token as a honeypot.
//!
//! ## Approach (documented per Task 6)
//!
//! * **Fork DB**: we back `revm` with the crate-native `revm::db::AlloyDB`
//!   (enabled via the `alloydb` feature, which pins `alloy-provider 0.3` — the
//!   exact version the rest of the crate uses) wrapped in `CacheDB` so repeated
//!   SLOADs during a swap are cached. The DB is pinned to a concrete block
//!   number fetched once up front, so every lazy fetch is consistent.
//! * **Runtime**: `AlloyDB` must block on async RPC calls while `revm` executes
//!   synchronously. `#[tokio::test]` uses a current-thread runtime, on which
//!   `AlloyDB::new`'s `block_in_place` path is unavailable. We therefore run the
//!   whole synchronous EVM inside `spawn_blocking` and hand `AlloyDB` its own
//!   dedicated `Runtime` (`with_runtime`), which sidesteps the "runtime within a
//!   runtime" panic.
//! * **WETH funding**: rather than guess the custom WETH's `balanceOf` storage
//!   slot, we deploy the `Swapper` with `value` and let its constructor wrap the
//!   ETH into WETH via the real `weth.deposit()` — exactly as the harness does.
//! * **Caller**: the `Swapper` methods (`buy`/`moveTokensTo`/`sellAll`) have no
//!   caller checks, so we drive them from a plain funded EOA. This avoids
//!   EIP-3607 (which rejects top-level txs from accounts with code) while
//!   preserving the identical honeypot semantics as calling wallet-to-wallet.

use alloy::eips::BlockId;
use alloy::primitives::{Address, Bytes, U256};
use alloy::providers::{Provider, ProviderBuilder};
use alloy::sol;
use alloy::sol_types::{SolCall, SolValue};
use anyhow::{anyhow, Result};
use revm::db::{AlloyDB, CacheDB};
use revm::primitives::{AccountInfo, ExecutionResult, Output, TxKind, KECCAK_EMPTY};
use revm::{DatabaseCommit, Evm};

/// Creation (constructor) bytecode of the `Swapper` contract defined in
/// `validation/test/HoneypotSim.t.sol` — the proven reference honeypot harness.
///
/// This is the CREATE bytecode, captured with `forge inspect Swapper bytecode`
/// (forge 1.2.3-stable, solc 0.8.24 — see the trailing metadata `...0008180033`).
/// The constructor takes `(address pool, address token, address weth)`,
/// auto-detects token0/token1 ordering by calling `pool.token0()`, and wraps
/// any `msg.value` into WETH via `weth.deposit()`. We append the ABI-encoded
/// constructor args and CREATE it with value inside revm.
///
/// To regenerate (if the harness changes): `cd validation && forge inspect Swapper bytecode`.
const SWAPPER_CREATION: &str = "0x610100604052604051620010a6380380620010a683398181016040528101906200002a919062000248565b8273ffffffffffffffffffffffffffffffffffffffff1660808173ffffffffffffffffffffffffffffffffffffffff16815250508173ffffffffffffffffffffffffffffffffffffffff1660a08173ffffffffffffffffffffffffffffffffffffffff16815250508073ffffffffffffffffffffffffffffffffffffffff1660c08173ffffffffffffffffffffffffffffffffffffffff16815250508073ffffffffffffffffffffffffffffffffffffffff168373ffffffffffffffffffffffffffffffffffffffff16630dfe16816040518163ffffffff1660e01b8152600401602060405180830381865afa15801562000127573d5f803e3d5ffd5b505050506040513d601f19601f820116820180604052508101906200014d9190620002a1565b73ffffffffffffffffffffffffffffffffffffffff1614151560e0811515815250505f341115620001da5760c05173ffffffffffffffffffffffffffffffffffffffff1663d0e30db0346040518263ffffffff1660e01b81526004015f604051808303818588803b158015620001c1575f80fd5b505af1158015620001d4573d5f803e3d5ffd5b50505050505b505050620002d1565b5f80fd5b5f73ffffffffffffffffffffffffffffffffffffffff82169050919050565b5f6200021282620001e7565b9050919050565b620002248162000206565b81146200022f575f80fd5b50565b5f81519050620002428162000219565b92915050565b5f805f60608486031215620002625762000261620001e3565b5b5f620002718682870162000232565b9350506020620002848682870162000232565b9250506040620002978682870162000232565b9150509250925092565b5f60208284031215620002b957620002b8620001e3565b5b5f620002c88482850162000232565b91505092915050565b60805160a05160c05160e051610d40620003665f395f81816101c6015281816101e9015281816102920152818161044a0152818161046c01528181610514015281816105e2015261065201525f818161062d015261067701525f818160ed015281816102d10152818161030e01528181610607015261069d01525f81816101890152818161040d01526105530152610d405ff3fe608060405234801561000f575f80fd5b506004361061004a575f3560e01c806316e457f01461004e5780636dd39f191461006d578063d96a094a1461009d578063fa461e33146100cd575b5f80fd5b6100566100e9565b6040516100649291906107e9565b60405180910390f35b61008760048036038101906100829190610872565b6102ce565b60405161009491906108b7565b60405180910390f35b6100b760048036038101906100b291906108fa565b610408565b6040516100c49190610925565b60405180910390f35b6100e760048036038101906100e291906109d2565b610551565b005b5f807f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff166370a08231306040518263ffffffff1660e01b81526004016101449190610a52565b602060405180830381865afa15801561015f573d5f803e3d5ffd5b505050506040513d601f19601f820116820180604052508101906101839190610a7f565b91505f807f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff1663128acb08307f000000000000000000000000000000000000000000000000000000000000000015877f0000000000000000000000000000000000000000000000000000000000000000156102275773fffd8963efd1fc6a506488495d951d5263988d2561022e565b6401000276a45b6040518563ffffffff1660e01b815260040161024d9493929190610afb565b60408051808303815f875af1158015610268573d5f803e3d5ffd5b505050506040513d601f19601f8201168201806040525081019061028c9190610b65565b915091507f00000000000000000000000000000000000000000000000000000000000000006102bb57806102bd565b815b6102c690610bd0565b925050509091565b5f7f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff1663a9059cbb837f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff166370a08231306040518263ffffffff1660e01b81526004016103659190610a52565b602060405180830381865afa158015610380573d5f803e3d5ffd5b505050506040513d601f19601f820116820180604052508101906103a49190610a7f565b6040518363ffffffff1660e01b81526004016103c1929190610c16565b6020604051808303815f875af11580156103dd573d5f803e3d5ffd5b505050506040513d601f19601f820116820180604052508101906104019190610c67565b9050919050565b5f805f7f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff1663128acb08307f0000000000000000000000000000000000000000000000000000000000000000877f00000000000000000000000000000000000000000000000000000000000000006104a95773fffd8963efd1fc6a506488495d951d5263988d256104b0565b6401000276a45b6040518563ffffffff1660e01b81526004016104cf9493929190610afb565b60408051808303815f875af11580156104ea573d5f803e3d5ffd5b505050506040513d601f19601f8201168201806040525081019061050e9190610b65565b915091507f000000000000000000000000000000000000000000000000000000000000000061053d578161053f565b805b61054890610bd0565b92505050919050565b7f000000000000000000000000000000000000000000000000000000000000000073ffffffffffffffffffffffffffffffffffffffff163373ffffffffffffffffffffffffffffffffffffffff16146105df576040517f08c379a00000000000000000000000000000000000000000000000000000000081526004016105d690610cec565b60405180910390fd5b5f7f000000000000000000000000000000000000000000000000000000000000000061062b577f000000000000000000000000000000000000000000000000000000000000000061064d565b7f00000000000000000000000000000000000000000000000000000000000000005b90505f7f000000000000000000000000000000000000000000000000000000000000000061069b577f00000000000000000000000000000000000000000000000000000000000000006106bd565b7f00000000000000000000000000000000000000000000000000000000000000005b90505f861315610744578173ffffffffffffffffffffffffffffffffffffffff1663a9059cbb33886040518363ffffffff1660e01b8152600401610702929190610c16565b6020604051808303815f875af115801561071e573d5f803e3d5ffd5b505050506040513d601f19601f820116820180604052508101906107429190610c67565b505b5f8513156107c9578073ffffffffffffffffffffffffffffffffffffffff1663a9059cbb33876040518363ffffffff1660e01b8152600401610787929190610c16565b6020604051808303815f875af11580156107a3573d5f803e3d5ffd5b505050506040513d601f19601f820116820180604052508101906107c79190610c67565b505b505050505050565b5f819050919050565b6107e3816107d1565b82525050565b5f6040820190506107fc5f8301856107da565b61080960208301846107da565b9392505050565b5f80fd5b5f80fd5b5f73ffffffffffffffffffffffffffffffffffffffff82169050919050565b5f61084182610818565b9050919050565b61085181610837565b811461085b575f80fd5b50565b5f8135905061086c81610848565b92915050565b5f6020828403121561088757610886610810565b5b5f6108948482850161085e565b91505092915050565b5f8115159050919050565b6108b18161089d565b82525050565b5f6020820190506108ca5f8301846108a8565b92915050565b6108d9816107d1565b81146108e3575f80fd5b50565b5f813590506108f4816108d0565b92915050565b5f6020828403121561090f5761090e610810565b5b5f61091c848285016108e6565b91505092915050565b5f6020820190506109385f8301846107da565b92915050565b5f819050919050565b6109508161093e565b811461095a575f80fd5b50565b5f8135905061096b81610947565b92915050565b5f80fd5b5f80fd5b5f80fd5b5f8083601f84011261099257610991610971565b5b8235905067ffffffffffffffff8111156109af576109ae610975565b5b6020830191508360018202830111156109cb576109ca610979565b5b9250929050565b5f805f80606085870312156109ea576109e9610810565b5b5f6109f78782880161095d565b9450506020610a088782880161095d565b935050604085013567ffffffffffffffff811115610a2957610a28610814565b5b610a358782880161097d565b925092505092959194509250565b610a4c81610837565b82525050565b5f602082019050610a655f830184610a43565b92915050565b5f81519050610a79816108d0565b92915050565b5f60208284031215610a9457610a93610810565b5b5f610aa184828501610a6b565b91505092915050565b610ab38161093e565b82525050565b610ac281610818565b82525050565b5f82825260208201905092915050565b50565b5f610ae65f83610ac8565b9150610af182610ad8565b5f82019050919050565b5f60a082019050610b0e5f830187610a43565b610b1b60208301866108a8565b610b286040830185610aaa565b610b356060830184610ab9565b8181036080830152610b4681610adb565b905095945050505050565b5f81519050610b5f81610947565b92915050565b5f8060408385031215610b7b57610b7a610810565b5b5f610b8885828601610b51565b9250506020610b9985828601610b51565b9150509250929050565b7f4e487b71000000000000000000000000000000000000000000000000000000005f52601160045260245ffd5b5f610bda8261093e565b91507f80000000000000000000000000000000000000000000000000000000000000008203610c0c57610c0b610ba3565b5b815f039050919050565b5f604082019050610c295f830185610a43565b610c3660208301846107da565b9392505050565b610c468161089d565b8114610c50575f80fd5b50565b5f81519050610c6181610c3d565b92915050565b5f60208284031215610c7c57610c7b610810565b5b5f610c8984828501610c53565b91505092915050565b5f82825260208201905092915050565b7f6261642063616c6c6261636b00000000000000000000000000000000000000005f82015250565b5f610cd6600c83610c92565b9150610ce182610ca2565b602082019050919050565b5f6020820190508181035f830152610d0381610cca565b905091905056fea26469706673582212206afdc315b5923d5a0ba2edde50e5c7f9d744f6a1504163ffce9aa866aaffbe0164736f6c63430008180033";

sol! {
    function buy(uint256 wethIn) external returns (uint256 tokensOut);
    function moveTokensTo(address dst) external returns (bool ok);
    function sellAll() external returns (uint256 tokensIn, uint256 wethOut);
    function balanceOf(address who) external view returns (uint256);
}

pub struct SimParams {
    pub rpc_url: String,
    pub pool: Address,
    pub token: Address,
    pub weth: Address,
    /// Informational only, for caller bookkeeping. The simulation does NOT use
    /// this value: the deployed `Swapper` auto-detects token0/token1 ordering
    /// from the live pool via `pool.token0()`. A wrong value here therefore has
    /// no effect on the sim result.
    pub weth_is_token0: bool,
    pub weth_in_wei: u128,
}

pub struct SimOutput {
    pub buy_ok: bool,
    pub transfer_ok: bool,
    pub sell_ok: bool,
    pub tokens_out: U256,
    pub weth_back: U256,
    pub haircut_bps: u64,
}

impl SimOutput {
    fn honeypot() -> Self {
        SimOutput {
            buy_ok: false,
            transfer_ok: false,
            sell_ok: false,
            tokens_out: U256::ZERO,
            weth_back: U256::ZERO,
            haircut_bps: u64::MAX,
        }
    }
}

/// Fork latest state and run buy -> transfer -> sell. Any revert sets the
/// corresponding `*_ok` to false. `haircut_bps = (in - back) * 10_000 / in`.
pub async fn simulate_round_trip(p: SimParams) -> Result<SimOutput> {
    // revm + AlloyDB execute synchronously and block on RPC internally, so run
    // the whole thing off the async runtime on a blocking thread.
    tokio::task::spawn_blocking(move || run_sim(p))
        .await
        .map_err(|e| anyhow!("simulation task panicked: {e}"))?
}

fn run_sim(p: SimParams) -> Result<SimOutput> {
    let weth_in = U256::from(p.weth_in_wei);
    // Fund the deploying wallet with plenty of ETH, and deposit a buffer of
    // WETH (2x the buy size) into the buying wallet via its constructor.
    let deposit = weth_in.saturating_mul(U256::from(2));
    let user: Address = "0x00000000000000000000000000000000000000A0"
        .parse()
        .expect("valid literal address");

    // Dedicated runtime for AlloyDB's RPC fetches (see module docs).
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;

    let provider = ProviderBuilder::new().on_http(p.rpc_url.parse()?);

    // Pin to a concrete latest block so every lazy fetch is consistent.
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

    // Deal the caller EOA a large ETH balance (revm equivalent of vm.deal).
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

    // 1. Deploy Swapper wallet A with value -> constructor wraps ETH into WETH.
    let create_data = swapper_create_data(&p)?;
    let wallet_a = match deploy(&mut evm, create_data.clone(), deposit)? {
        Some(addr) => addr,
        None => return Ok(SimOutput::honeypot()),
    };

    // 2. buy(weth_in) from wallet A.
    let buy_data = buyCall { wethIn: weth_in }.abi_encode();
    let tokens_out = match call(&mut evm, wallet_a, buy_data.into())? {
        Some(out) => word_at(&out, 0),
        None => return Ok(SimOutput::honeypot()),
    };
    if tokens_out.is_zero() {
        return Ok(SimOutput::honeypot());
    }

    // 3. Deploy a fresh Swapper wallet B (no value) to receive the tokens.
    let wallet_b = match deploy(&mut evm, create_data, U256::ZERO)? {
        Some(addr) => addr,
        None => {
            // buy succeeded; report the partial verdict rather than fabricate.
            return Ok(SimOutput {
                buy_ok: true,
                transfer_ok: false,
                sell_ok: false,
                tokens_out,
                weth_back: U256::ZERO,
                haircut_bps: u64::MAX,
            });
        }
    };

    // 4. Transfer A -> B and verify no transfer tax (received == tokens_out).
    let move_data = moveTokensToCall { dst: wallet_b }.abi_encode();
    let transfer_call_ok = call(&mut evm, wallet_a, move_data.into())?.is_some();
    let received = token_balance(&mut evm, p.token, wallet_b)?;
    let transfer_ok = transfer_call_ok && received == tokens_out;

    // 5. sellAll() from whichever wallet holds the tokens (B after a clean
    //    transfer; the harness sells from B).
    let sell_data = sellAllCall {}.abi_encode();
    let (weth_back, sell_ok) = match call(&mut evm, wallet_b, sell_data.into())? {
        // sellAll returns (tokensIn, wethOut); wethOut is the second word.
        Some(out) => {
            let back = word_at(&out, 1);
            (back, !back.is_zero())
        }
        None => (U256::ZERO, false),
    };

    // buy_ok is guaranteed true here (buy failure returns early above), but we
    // keep it in the invariant so haircut_bps is authoritative: ANY failed leg
    // (buy, transfer-tax/blocked, or sell) forces u64::MAX so the safety gate
    // rejects the token. Without this, a small-transfer-tax honeypot that still
    // round-trips under max_haircut_bps would be reported as sellable.
    let buy_ok = true;
    let haircut_bps = if !buy_ok || !transfer_ok || !sell_ok {
        u64::MAX
    } else if weth_back >= weth_in {
        0
    } else {
        let num = (weth_in - weth_back) * U256::from(10_000u64);
        u64::try_from(num / weth_in).unwrap_or(u64::MAX)
    };

    Ok(SimOutput {
        buy_ok,
        transfer_ok,
        sell_ok,
        tokens_out,
        weth_back,
        haircut_bps,
    })
}

/// Creation bytecode with `(pool, token, weth)` constructor args appended.
fn swapper_create_data(p: &SimParams) -> Result<Bytes> {
    let mut data = alloy::hex::decode(SWAPPER_CREATION)?;
    let args = (p.pool, p.token, p.weth).abi_encode();
    data.extend_from_slice(&args);
    Ok(data.into())
}

/// CREATE a contract with `value`; returns the deployed address, or `None` if
/// the deployment reverted/halted.
fn deploy<DB>(evm: &mut Evm<'_, (), DB>, data: Bytes, value: U256) -> Result<Option<Address>>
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
    match result {
        ExecutionResult::Success {
            output: Output::Create(_, addr),
            ..
        } => Ok(addr),
        _ => Ok(None),
    }
}

/// Call a contract method (value 0); returns the output bytes, or `None` on
/// revert/halt.
fn call<DB>(evm: &mut Evm<'_, (), DB>, to: Address, data: Bytes) -> Result<Option<Bytes>>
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
    match result {
        ExecutionResult::Success {
            output: Output::Call(bytes),
            ..
        } => Ok(Some(bytes)),
        _ => Ok(None),
    }
}

/// Read an ERC-20 `balanceOf(who)` via a committed call.
fn token_balance<DB>(evm: &mut Evm<'_, (), DB>, token: Address, who: Address) -> Result<U256>
where
    DB: revm::Database + DatabaseCommit,
    DB::Error: std::fmt::Debug,
{
    let data = balanceOfCall { who }.abi_encode();
    Ok(call(evm, token, data.into())?
        .map(|out| word_at(&out, 0))
        .unwrap_or(U256::ZERO))
}

/// Read the `n`-th 32-byte ABI word from `data` (0-indexed). Zero if absent.
fn word_at(data: &[u8], n: usize) -> U256 {
    let start = n * 32;
    let end = start + 32;
    if data.len() >= end {
        U256::from_be_slice(&data[start..end])
    } else {
        U256::ZERO
    }
}
