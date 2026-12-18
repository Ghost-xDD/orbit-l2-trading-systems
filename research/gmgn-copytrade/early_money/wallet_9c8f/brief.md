# Wallet `0x9c8ff2cb10eb8306c98765ae3f9b2e8a4c6233ee`

Generated: 2026-08-05T02:02:33.958592+00:00

## Profile (GMGN 30d)
- **709 buys / 1282 sells**, realized **+$556k**, ~**43%** winrate
- Funded with **2 ETH** from `0x516ac603f68b405a4e382f08bd5646bb07a29db3`
- High-frequency RH meme scalper (not a quiet early-money wallet)

## Sample
- 400 buys + 400 sells → **167 closed tokens**
- Entry MC = first buy `price_usd × total_supply`
- Entry MC median ~**$30,683** (p25 $8,079 / p75 $94,613)

## PnL by entry market cap

| Entry MC | n | Winrate | Net PnL | ROI | Avg PnL |
|----------|--:|--------:|--------:|----:|--------:|
| <5k | 16 | 87.5% | $3,568 | 39.4% | $223 |
| 5-10k | 40 | 67.5% | $50,332 | 167.2% | $1,258 |
| 10-25k | 20 | 55.0% | $4,860 | 17.3% | $243 |
| 25-50k | 22 | 50.0% | $3,607 | 9.2% | $164 |
| 50-100k | 28 | 67.9% | $36,790 | 42.2% | $1,314 |
| 100-250k | 21 | 52.4% | $57,167 | 65.6% | $2,722 |
| 250k+ | 19 | 15.8% | $-11,019 | -15.7% | $-580 |
| unknown | 1 | 100.0% | $2,203 | 768.8% | $2,203 |

## Min-MC filter simulation

| Min MC | Kept | Skipped | Winrate | Net PnL | ROI | PnL skipped |
|--------|-----:|--------:|--------:|--------:|----:|------------:|
| $0 | 166 | 0 | 57.8% | $145,304 | 41.4% | $0 |
| $5,000 | 150 | 16 | 54.7% | $141,736 | 41.5% | $3,568 |
| $10,000 | 110 | 56 | 50.0% | $91,405 | 29.3% | $53,900 |
| $15,000 | 101 | 65 | 47.5% | $88,001 | 29.4% | $57,304 |
| $20,000 | 94 | 72 | 46.8% | $83,966 | 28.9% | $61,339 |
| $25,000 | 90 | 76 | 48.9% | $86,545 | 30.5% | $58,759 |
| $50,000 | 68 | 98 | 48.5% | $82,938 | 33.9% | $62,366 |
| $100,000 | 40 | 126 | 35.0% | $46,148 | 29.4% | $99,156 |

## Answer on <$10k filter

**Do not set min MC at $10k for this wallet — that cuts his best bucket.**

| Bucket | n | Winrate | Net | ROI |
|--------|--:|--------:|----:|----:|
| **< $10k** | 56 | **73%** | **+$54k** | **+138%** |
| ≥ $10k | 110 | 50% | +$91k | +29% |

- **5–10k** alone: 40 trades, 68% WR, **+$50k**, **+167% ROI** (strongest zone)
- **$10k floor** would skip ~$54k of edge in this sample and drop ROI 41% → 29%
- Weak zone is actually **250k+** (16% WR, **-16% ROI**) — late entries, not micros

### Practical copy setting (data-grounded)
1. **Prefer allowing low MC** (especially ~5–25k) — that is where he prints on ROI
2. If you need a floor for execution/slippage safety only, use something like **$3k–$5k**, not $10k
3. Optional **max MC ~$200–250k** (or skip 250k+) — where his expectancy dies
4. Expect high frequency / fast churn; size down vs your cabal wallets

### Caveats
- Closed-token matching on a 400+400 event window (not full lifetime)
- Copying sub-$10k fills is harder (slippage/rugs) even if *his* fills were good

---

See `brief_copyability.md` for exit-speed adjusted recommendation (supersedes naive <$10k take).
