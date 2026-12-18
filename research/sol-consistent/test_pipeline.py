import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT))


class TestSolConsistentPipeline(unittest.TestCase):
    def test_sql_contains_required_ctes_and_gates(self):
        sql_path = ROOT / "query_14d.sql"
        self.assertTrue(sql_path.is_file(), "query_14d.sql must exist")
        sql = sql_path.read_text()
        self.assertIn("8FE8iX3cgrc5x6eXgar2YJ7EAhASk4ymcbRh5oe1W65A", sql)
        self.assertIn("6Vo3245eszAb5wuqEMw8mGdbfRUdKbHhDHP5LcaGuTAB", sql)
        self.assertIn("HAVING MAX(is_buy) = 1 AND MIN(is_buy) = 0", sql)
        for col in (
            "pct_green_days",
            "green_days",
            "pnl_days",
            "wr_closed",
            "wr_all",
            "median_hold_s",
            "pct_under_60s",
            "net_14d_usd",
            "net_7d_usd",
            "worst_day_usd",
            "med_entry_fdv_usd",
            "p75_entry_fdv_usd",
            "grad_amm_pct",
            "curve_vol_pct",
            "med_buy_usd",
            "avg_win_usd",
            "p90_token_mult",
            "unresolved_pct",
            "pump_app_pct",
            "pump_eco_pct",
        ):
            self.assertIn(col, sql)

    def test_merge_and_filter_and_render_html(self):
        from build import merge_and_filter, render_html

        dune_rows = [
            {
                "wallet": "8FE8iX3cgrc5x6eXgar2YJ7EAhASk4ymcbRh5oe1W65A",
                "is_ref": True,
                "active_days": 15,
                "pnl_days": 15,
                "green_days": 12,
                "pct_green_days": "80.0",
                "tokens": 96,
                "closed_tokens": 82,
                "wins": 56,
                "wr_closed": "68.3",
                "wr_all": "58.3",
                "median_hold_s": 605,
                "med_win_hold_s": 1100,
                "pct_under_60s": 8.5,
                "net_14d_usd": 35568,
                "net_7d_usd": 18070,
                "worst_day_usd": -3442,
                "med_day_usd": 1844,
                "med_entry_fdv_usd": 40507,
                "p75_entry_fdv_usd": 142411,
                "grad_amm_pct": 89.4,
                "curve_vol_pct": 10.6,
                "med_buy_usd": 241,
                "med_token_spent_usd": 635,
                "avg_win_usd": 865,
                "p90_token_mult": 3.35,
                "unresolved_pct": 20.9,
                "pump_app_pct": "33.7",
                "pump_eco_pct": "80.7",
                "total_txs": 486,
                "buys": 300,
            },
            {
                "wallet": "LowCapTrencher111111111111111111111111111111",
                "is_ref": False,
                "active_days": 14,
                "pnl_days": 14,
                "green_days": 12,
                "pct_green_days": "85.7",
                "tokens": 200,
                "closed_tokens": 195,
                "wins": 100,
                "wr_closed": "51.2",
                "wr_all": "50.0",
                "median_hold_s": 400,
                "pct_under_60s": 10.0,
                "net_14d_usd": 15000,
                "net_7d_usd": 8000,
                "worst_day_usd": -200,
                "med_day_usd": 900,
                "med_entry_fdv_usd": 5200,
                "p75_entry_fdv_usd": 7800,
                "grad_amm_pct": 12.0,
                "curve_vol_pct": 88.0,
                "med_buy_usd": 95,
                "avg_win_usd": 45,
                "p90_token_mult": 1.35,
                "unresolved_pct": 2.0,
                "pump_app_pct": "50.0",
                "pump_eco_pct": "99.0",
                "total_txs": 900,
                "buys": 450,
            },
            {
                "wallet": "SniperBot11111111111111111111111111111111111",
                "is_ref": False,
                "active_days": 10,
                "pnl_days": 10,
                "green_days": 8,
                "pct_green_days": "80.0",
                "tokens": 40,
                "closed_tokens": 38,
                "wins": 20,
                "wr_closed": "52.6",
                "wr_all": "50.0",
                "median_hold_s": 400,
                "pct_under_60s": 10.0,
                "net_14d_usd": 10000,
                "net_7d_usd": 5000,
                "worst_day_usd": -500,
                "med_day_usd": 900,
                "med_entry_fdv_usd": 65000,
                "p75_entry_fdv_usd": 180000,
                "grad_amm_pct": 90.0,
                "curve_vol_pct": 10.0,
                "med_buy_usd": 300,
                "avg_win_usd": 800,
                "p90_token_mult": 2.4,
                "unresolved_pct": 5.0,
                "pump_app_pct": "0.0",
                "pump_eco_pct": "50.0",
                "total_txs": 120,
                "buys": 60,
            },
        ]
        gmgn_map = {
            "8FE8iX3cgrc5x6eXgar2YJ7EAhASk4ymcbRh5oe1W65A": {
                "7d": {
                    "native_balance": "150.6",
                    "realized_profit": "12286.5",
                    "pnl_stat": {"token_num": 58, "winrate": 0.404, "avg_holding_period": 2143, "pnl_2x_5x_num": 4, "pnl_gt_5x_num": 2},
                    "common": {"tags": [], "created_token_count": 0},
                },
                "30d": {
                    "native_balance": "150.6",
                    "realized_profit": "37992.5",
                    "pnl_stat": {"token_num": 203, "winrate": 0.509, "avg_holding_period": 2063, "pnl_2x_5x_num": 9, "pnl_gt_5x_num": 6},
                    "common": {"tags": [], "created_token_count": 0},
                },
            },
            "SniperBot11111111111111111111111111111111111": {
                "7d": {
                    "native_balance": "20.0",
                    "realized_profit": "5000.0",
                    "pnl_stat": {"token_num": 40, "winrate": 0.5, "avg_holding_period": 400, "pnl_2x_5x_num": 1, "pnl_gt_5x_num": 0},
                    "common": {"tags": ["sniper"], "created_token_count": 0},
                },
                "30d": {},
            },
        }
        rows = merge_and_filter(dune_rows, gmgn_map)
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["wallet"], "8FE8iX3cgrc5x6eXgar2YJ7EAhASk4ymcbRh5oe1W65A")
        self.assertTrue(rows[0]["is_pump_app"])
        self.assertTrue(rows[0]["is_low_wr"])
        page = render_html(rows, "2026-10-15 17:00")
        self.assertIn("https://gmgn.ai/sol/address/8FE8iX3cgrc5x6eXgar2YJ7EAhASk4ymcbRh5oe1W65A", page)
        self.assertIn('data-tab="pump_app"', page)
        self.assertIn('data-tab="low_wr"', page)


if __name__ == "__main__":
    unittest.main()
