# Wallet `0x9c8f…` — copyability (exit-speed adjusted)

Generated: 2026-08-05T02:08:50.563161+00:00

## Your point is correct

GMGN/our first-pass "hold time" was misleading. He often:
1. dumps a large chunk in seconds–minutes
2. leaves a dust bag that makes hold time look long

Measured on bought-token inventory (not GMGN labels):

| Metric | p25 | p50 | p75 |
|--------|----:|----:|----:|
| Time to sell **50%** of bought tokens | 13s | 223s | ~20h |
| Time to sell **80%** | 98s | 33m | ~30h |
| Last sell − first buy (inflated) | — | 31m | ~32h |

**26/161** closed tokens = dust-bag pattern (half out fast, rest much later).

## Fast scalp vs slower (what you can actually copy)

| Cohort | n | Winrate | Net | ROI | Notes |
|--------|--:|--------:|----:|----:|-------|
| **FAST** (80% out ≤120s or 50% ≤30s or ≥70% sell-$ in 60s) | 67 | 75% | +$46k | 32% | **Uncopyable** — your lag/impact |
| **SLOWER** | 94 | 49% | +$113k | 59% | Only plausible copy set |
| Dust-bag / half-out-fast | 33 | 70% | +$46k | 62% | Looks good on paper; still hostile to copy |

## Re-cut of the <$10k "edge"

| <10k bucket | n | Net |
|-------------|--:|----:|
| FAST | 25 | +$9.5k |
| SLOWER | 30 | +$43.5k |

So some micro edge is real and slower — but the **flash micro prints are exactly the zone that hurts copytraders**.

## Slow trades by entry MC (copy-relevant)

| Entry MC | n | WR | Net | ROI |
|----------|--:|---:|----:|----:|
| <10k | 30 | 70% | +$43k | high but thin Liq / hard to copy size |
| 10–50k | 25 | 36% | **−$8k** | bad |
| **50–250k** | 26 | 54% | **+$95k** | **+98%** |
| 250k+ | 12 | 8% | −$20k | avoid |

## Practical copy settings (data-grounded)

Given impact + his flash exits:

1. **Do not chase his sub-10k flash scalps** — even though *he* wins there.
2. **Min MC ≈ $50k** (not $10k) if the goal is *your* PnL copying him — that's where slower trades actually paid (+$95k / +98% ROI in sample).
3. **Max MC ≈ $250k** — slow 250k+ bled.
4. Extra filters that matter more than a $10k floor:
   - skip if you’re entering into a sub-minute round-trip style fill
   - prefer tokens where he still holds meaningful size after ~1–2 minutes (avoid pure hit-and-run)
   - size small; he clips hard

**Bottom line:** A flat “avoid <$10k” is directionally right for *copy survival*, but for the wrong reason if you only look at his PnL. His best *uncopyable* prints are fast micros; his best *copyable* prints in this sample are **slower $50–250k** entries.
