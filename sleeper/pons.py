"""Pons V2 domain core: launch decode, CREATE2, curve quotes, snipe tax."""

from __future__ import annotations

from collections.abc import Iterable
from dataclasses import dataclass
from pathlib import Path

from eth_abi import decode, encode
from eth_utils import keccak, to_canonical_address, to_checksum_address

BPS = 10_000
SELECTOR_LAUNCH_AND_BUY = bytes.fromhex("f85f8e41")
SELECTOR_BUY = bytes.fromhex("59a87bc1")
SELECTOR_SELL = bytes.fromhex("d04c6983")
SELECTOR_SNIPE_TAX_START_BPS = bytes.fromhex("50e25ac2")
SELECTOR_SNIPE_TAX_SECONDS = bytes.fromhex("6783774b")

LAUNCH_AND_BUY = "0xe33e9e479dF8802CB0866d5d05258bEc4cF62948"
LAUNCH_DEPLOYER = "0x3711cEa4fEAdE896c913c68F01eDa97cB06d1A42"
FACTORY = "0x7eD598BcEf8bd9Edd8C97A195C6d13f40801EC7e"
MEME_HOOK = "0xE5e702641Ea86F4ae6cC3cDaeD2B886f976Be044"
FEE_ESCROW = "0xd3AFEB2a57f70eF218Aa82451c51B2fb0416Ac9e"
BUYBACK_VAULT = "0x42df2a798f82289E177311362e8f5ccC45c1219c"
PROTOCOL_FEE_RECIPIENT = "0xFdde5A1e3CDf791DA71E49F817d70C7Ced72Cc36"
# Factory currentFeePolicy recipient observed 2026-08-28 (TROBI / FlockFall).
# Warm path snapshots this; CREATE2 is wrong if it is stale.
LIVE_PROTOCOL_FEE_RECIPIENT = to_checksum_address(
    "0x263ed295dafae1d9aadd6e56c4b6f9f38ee019dd"
)
CONFIG_0_ECONOMICS = bytes.fromhex(
    "a9fc75d4203a33fe660e8fa32c74c3aa41c1fda4bf23d3a39b6bc22a1f8b1ca7"
)
SUPPLY = 1_000_000_000 * 10**18
CURVE_FEE_BPS = 100
PHANTOM_QUOTE = 1_680_000_000_000_000_000
GRADUATION_THRESHOLD = 4_200_000_000_000_000_000
PROTOCOL_FEE_SHARE_BPS = 3_000
BUYBACK_BURN_BPS = 5_000
HOOK_FEE_BPS = 100
MAX_INTERNAL_PRICE_IMPACT_BPS = 300
POISON_TOKEN_CEILING = 0x1_0000
ZERO_ADDRESS = "0x0000000000000000000000000000000000000000"

_BYTECODE_DIR = Path(__file__).resolve().parent / "tests" / "fixtures" / "bytecode"

_TOKEN_PARAMS_T = (
    "(string,string,string,string,(string,string,string,string,string),"
    "address,uint16,bool,bytes32,bytes32)"
)
_LAUNCH_AND_BUY_TYPES = (
    _TOKEN_PARAMS_T,
    "uint256",
    "address",
    "uint256",
    "uint256",
    "address",
    "address[]",
)
_CURVE_INIT_TYPES = (
    "address",
    "address",
    "address",
    "address",
    "(address,uint16,uint16,uint16,uint16)",
    "address",
    "address",
    "uint256",
    "uint256",
    "uint256",
    "bool",
    "uint256",
)
_TOKEN_INIT_TYPES = (
    "string",
    "string",
    "string",
    "string",
    "(string,string,string,string,string)",
    "address",
    "address",
    "address",
    "uint256",
)


@dataclass(frozen=True)
class Socials:
    twitter: str
    telegram: str
    discord: str
    website: str
    farcaster: str


@dataclass(frozen=True)
class TokenParams:
    name: str
    symbol: str
    logo: str
    description: str
    socials: Socials
    creator_fee_recipient: str
    creator_tax_bps: int
    buyback_enabled: bool
    expected_economics: bytes
    salt: bytes


@dataclass(frozen=True)
class LaunchAndBuy:
    params: TokenParams
    launch_config_id: int
    pair_token: str
    quote_in: int
    min_tokens_out: int
    recipient: str
    snipe_tax_exemptions: tuple[str, ...]


@dataclass(frozen=True)
class LaunchSnapshot:
    token: str
    curve: str
    pair_token: str
    pool_fee: int = 0
    tick_spacing: int = 200


@dataclass(frozen=True)
class PoolKey:
    currency0: str
    currency1: str
    fee: int
    tick_spacing: int
    hooks: str

    def derive_pool_id(self) -> bytes:
        tick = self.tick_spacing
        if tick >= 0:
            tick_word = tick.to_bytes(32, "big")
        else:
            tick_word = (tick & ((1 << 256) - 1)).to_bytes(32, "big")
        buf = (
            _addr_word(self.currency0)
            + _addr_word(self.currency1)
            + int(self.fee).to_bytes(32, "big")
            + tick_word
            + _addr_word(self.hooks)
        )
        return keccak(buf)


@dataclass(frozen=True)
class NotEthPair:
    pair_token: str


@dataclass(frozen=True)
class FeePolicySnapshot:
    protocol_fee_recipient: str = PROTOCOL_FEE_RECIPIENT
    protocol_fee_share_bps: int = PROTOCOL_FEE_SHARE_BPS
    buyback_burn_bps: int = BUYBACK_BURN_BPS
    hook_fee_bps: int = HOOK_FEE_BPS
    max_internal_price_impact_bps: int = MAX_INTERNAL_PRICE_IMPACT_BPS


PINNED_FEE_POLICY = FeePolicySnapshot()
LIVE_FEE_POLICY = FeePolicySnapshot(protocol_fee_recipient=LIVE_PROTOCOL_FEE_RECIPIENT)


@dataclass(frozen=True)
class SnipeTerms:
    start_bps: int
    seconds: int



def snipe_tax_bps(*, elapsed: int, start_bps: int, seconds: int) -> int:
    if elapsed >= seconds:
        return 0
    return start_bps >> ((elapsed * 14) // seconds)


def cap_snipe_bps(snipe_bps: int, *, fee_bps: int, creator_tax_bps: int) -> int:
    if snipe_bps <= 0:
        return 0
    return min(snipe_bps, BPS - fee_bps - creator_tax_bps - 100)


def encode_snipe_tax_start_bps() -> bytes:
    return SELECTOR_SNIPE_TAX_START_BPS


def encode_snipe_tax_seconds() -> bytes:
    return SELECTOR_SNIPE_TAX_SECONDS


def _addr_key(value: str) -> str:
    return value.lower()


def is_snipe_exempt(
    recipient: str,
    *,
    creator: str,
    creator_fee_recipient: str,
    exemptions: Iterable[str],
) -> bool:
    key = _addr_key(recipient)
    if key == _addr_key(creator) or key == _addr_key(creator_fee_recipient):
        return True
    return any(key == _addr_key(item) for item in exemptions)


def _checksum(value: str | bytes) -> str:
    return to_checksum_address(value)


def _addr_word(address: str) -> bytes:
    raw = bytes.fromhex(_addr_key(address)[2:])
    return raw.rjust(32, b"\x00")


def sort_currencies(token: str, pair: str) -> tuple[str, str]:
    left = _checksum(token)
    right = _checksum(pair)
    if int(left, 16) < int(right, 16):
        return left, right
    return right, left


def predicted_pool_key(snap: LaunchSnapshot, hooks: str) -> PoolKey:
    currency0, currency1 = sort_currencies(snap.token, snap.pair_token)
    return PoolKey(
        currency0=currency0,
        currency1=currency1,
        fee=int(snap.pool_fee),
        tick_spacing=int(snap.tick_spacing),
        hooks=_checksum(hooks),
    )


def decode_launch_and_buy(data: bytes) -> LaunchAndBuy | None:
    if len(data) < 4 or data[:4] != SELECTOR_LAUNCH_AND_BUY:
        return None
    try:
        decoded = decode(_LAUNCH_AND_BUY_TYPES, data[4:])
    except Exception:
        return None
    params_raw, config_id, pair_token, quote_in, min_out, recipient, exemptions = decoded
    (
        name,
        symbol,
        logo,
        description,
        socials_raw,
        creator_fee_recipient,
        creator_tax_bps,
        buyback_enabled,
        expected_economics,
        salt,
    ) = params_raw
    if not name or not symbol:
        return None
    socials = Socials(*socials_raw)
    params = TokenParams(
        name=name,
        symbol=symbol,
        logo=logo,
        description=description,
        socials=socials,
        creator_fee_recipient=_checksum(creator_fee_recipient),
        creator_tax_bps=int(creator_tax_bps),
        buyback_enabled=bool(buyback_enabled),
        expected_economics=bytes(expected_economics),
        salt=bytes(salt),
    )
    return LaunchAndBuy(
        params=params,
        launch_config_id=int(config_id),
        pair_token=_checksum(pair_token),
        quote_in=int(quote_in),
        min_tokens_out=int(min_out),
        recipient=_checksum(recipient),
        snipe_tax_exemptions=tuple(_checksum(item) for item in exemptions),
    )


def encode_launch_and_buy(call: LaunchAndBuy) -> bytes:
    params = call.params
    socials = params.socials
    encoded = encode(
        _LAUNCH_AND_BUY_TYPES,
        [
            (
                params.name,
                params.symbol,
                params.logo,
                params.description,
                (
                    socials.twitter,
                    socials.telegram,
                    socials.discord,
                    socials.website,
                    socials.farcaster,
                ),
                params.creator_fee_recipient,
                params.creator_tax_bps,
                params.buyback_enabled,
                params.expected_economics,
                params.salt,
            ),
            call.launch_config_id,
            call.pair_token,
            call.quote_in,
            call.min_tokens_out,
            call.recipient,
            list(call.snipe_tax_exemptions),
        ],
    )
    return SELECTOR_LAUNCH_AND_BUY + encoded


def _creation_code(kind: str) -> bytes:
    return (_BYTECODE_DIR / f"{kind}.creation.bin").read_bytes()


def _create2(deployer: str, salt: bytes, init_code: bytes) -> str:
    digest = keccak(b"\xff" + to_canonical_address(deployer) + salt + keccak(init_code))
    return _checksum(digest[12:])


def _launch_salt(original_deployer: str, params_salt: bytes) -> bytes:
    return keccak(encode(["address", "bytes32"], [original_deployer, params_salt]))


def _curve_init_code(call: LaunchAndBuy, fee_policy: FeePolicySnapshot) -> bytes:
    args = encode(
        _CURVE_INIT_TYPES,
        [
            call.pair_token,
            call.params.creator_fee_recipient,
            FACTORY,
            MEME_HOOK,
            (
                fee_policy.protocol_fee_recipient,
                fee_policy.protocol_fee_share_bps,
                fee_policy.buyback_burn_bps,
                fee_policy.hook_fee_bps,
                fee_policy.max_internal_price_impact_bps,
            ),
            FEE_ESCROW,
            BUYBACK_VAULT,
            PHANTOM_QUOTE,
            CURVE_FEE_BPS,
            call.params.creator_tax_bps,
            call.params.buyback_enabled,
            GRADUATION_THRESHOLD,
        ],
    )
    return _creation_code("curve") + args


def _token_init_code(call: LaunchAndBuy, original_deployer: str, curve: str) -> bytes:
    socials = call.params.socials
    args = encode(
        _TOKEN_INIT_TYPES,
        [
            call.params.name,
            call.params.symbol,
            call.params.logo,
            call.params.description,
            (
                socials.twitter,
                socials.telegram,
                socials.discord,
                socials.website,
                socials.farcaster,
            ),
            original_deployer,
            curve,
            FACTORY,
            SUPPLY,
        ],
    )
    return _creation_code("token") + args


def _ceil_div(num: int, den: int) -> int:
    return (num + den - 1) // den


def is_poison_address(address: str) -> bool:
    return int(_addr_key(address), 16) < POISON_TOKEN_CEILING


def predict_launch(
    data: bytes,
    tx_from: str,
    *,
    fee_policy: FeePolicySnapshot | None,
) -> LaunchSnapshot | NotEthPair | None:
    if not isinstance(fee_policy, FeePolicySnapshot):
        return None
    call = decode_launch_and_buy(data)
    if call is None:
        return None
    if _addr_key(call.pair_token) != _addr_key(ZERO_ADDRESS):
        return NotEthPair(pair_token=call.pair_token)
    if call.launch_config_id != 0:
        return None
    economics = call.params.expected_economics
    if economics != bytes(32) and economics != CONFIG_0_ECONOMICS:
        return None
    original_deployer = _checksum(tx_from)
    salt = _launch_salt(original_deployer, call.params.salt)
    curve = _create2(LAUNCH_DEPLOYER, salt, _curve_init_code(call, fee_policy))
    token = _create2(LAUNCH_DEPLOYER, salt, _token_init_code(call, original_deployer, curve))
    if is_poison_address(token) or is_poison_address(curve):
        return None
    return LaunchSnapshot(token=token, curve=curve, pair_token=call.pair_token)


@dataclass(frozen=True)
class BuyQuote:
    tokens_out: int
    fee: int
    tax: int
    snipe: int
    net_in: int
    spent: int
    refund: int

    @property
    def curve_buy_fee(self) -> int:
        """CurveBuy.fee bundles base fee and snipe tax."""
        return self.fee + self.snipe


@dataclass(frozen=True)
class SellQuote:
    quote_out: int
    fee: int
    tax: int
    gross_out: int


@dataclass
class CurveModel:
    token_reserve: int
    real_quote_reserve: int
    phantom_quote: int
    total_supply: int
    graduation_threshold: int
    fee_bps: int
    creator_tax_bps: int
    k: int

    @classmethod
    def from_pins(cls, *, creator_tax_bps: int = 0) -> CurveModel:
        return cls(
            token_reserve=SUPPLY,
            real_quote_reserve=0,
            phantom_quote=PHANTOM_QUOTE,
            total_supply=SUPPLY,
            graduation_threshold=GRADUATION_THRESHOLD,
            fee_bps=CURVE_FEE_BPS,
            creator_tax_bps=creator_tax_bps,
            k=PHANTOM_QUOTE * SUPPLY,
        )

    @property
    def quote_reserve(self) -> int:
        return self.phantom_quote + self.real_quote_reserve

    @property
    def reserved_tokens(self) -> int:
        return self.total_supply * self.phantom_quote // (
            self.phantom_quote + self.graduation_threshold
        )

    @property
    def sellable(self) -> int:
        return self.token_reserve - self.reserved_tokens

    def quote_buy(
        self,
        *,
        quote_in: int,
        recipient: str,
        elapsed: int,
        terms: SnipeTerms,
        creator: str,
        creator_fee_recipient: str,
        exemptions: Iterable[str],
    ) -> BuyQuote:
        raw = snipe_tax_bps(elapsed=elapsed, start_bps=terms.start_bps, seconds=terms.seconds)
        if is_snipe_exempt(
            recipient,
            creator=creator,
            creator_fee_recipient=creator_fee_recipient,
            exemptions=exemptions,
        ):
            raw = 0
        snipe_bps = cap_snipe_bps(
            raw, fee_bps=self.fee_bps, creator_tax_bps=self.creator_tax_bps
        )
        fee = quote_in * self.fee_bps // BPS
        tax = quote_in * self.creator_tax_bps // BPS
        snipe = quote_in * snipe_bps // BPS
        net_in = quote_in - fee - tax - snipe
        max_net_in = self.graduation_threshold - self.real_quote_reserve
        spent = quote_in
        refund = 0
        if net_in > max_net_in:
            spent = (max_net_in * quote_in) // net_in
            refund = quote_in - spent
            fee = spent * self.fee_bps // BPS
            tax = spent * self.creator_tax_bps // BPS
            snipe = spent * snipe_bps // BPS
            net_in = spent - fee - tax - snipe
        new_x = self.quote_reserve + net_in
        # Floor `tokenReserve - k // newX` is 1 wei high vs FlockFall creator
        # when k % newX != 0. Ceil k-div matches live amountOut remainder.
        tokens_out = self.token_reserve - _ceil_div(self.k, new_x)
        return BuyQuote(
            tokens_out=tokens_out,
            fee=fee,
            tax=tax,
            snipe=snipe,
            net_in=net_in,
            spent=spent,
            refund=refund,
        )

    def apply_buy(
        self,
        *,
        quote_in: int,
        recipient: str,
        elapsed: int,
        terms: SnipeTerms,
        creator: str,
        creator_fee_recipient: str,
        exemptions: Iterable[str],
    ) -> BuyQuote:
        quoted = self.quote_buy(
            quote_in=quote_in,
            recipient=recipient,
            elapsed=elapsed,
            terms=terms,
            creator=creator,
            creator_fee_recipient=creator_fee_recipient,
            exemptions=exemptions,
        )
        self.real_quote_reserve += quoted.net_in
        self.token_reserve -= quoted.tokens_out
        self.k = self.token_reserve * self.quote_reserve
        return quoted

    def quote_sell(self, tokens_in: int) -> SellQuote:
        new_y = self.token_reserve + tokens_in
        gross_out = self.quote_reserve - _ceil_div(self.k, new_y)
        fee = gross_out * self.fee_bps // BPS
        tax = gross_out * self.creator_tax_bps // BPS
        return SellQuote(
            quote_out=gross_out - fee - tax,
            fee=fee,
            tax=tax,
            gross_out=gross_out,
        )

    def apply_sell(self, tokens_in: int) -> SellQuote:
        quoted = self.quote_sell(tokens_in)
        self.real_quote_reserve -= quoted.gross_out
        self.token_reserve += tokens_in
        self.k = self.token_reserve * self.quote_reserve
        return quoted


def min_tokens_out(predicted_out: int, slippage_pct: int = 20) -> int:
    return predicted_out * (100 - slippage_pct) // 100


