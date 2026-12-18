import { TokenDetail, ScoreEntry } from "@/lib/db";

const BLOCKSCOUT = "https://robinhoodchain.blockscout.com";
const DEXSCREENER = "https://dexscreener.com/robinhood";

function ScoreBadgeLarge({ score }: { score: number }) {
  const cls = score >= 75 ? "score-high" : score >= 40 ? "score-mid" : "score-low";
  return (
    <span className={`score-badge ${cls}`} style={{ fontSize: 22, padding: "3px 12px", minWidth: 56 }}>
      {score}
    </span>
  );
}

function sig(label: string, value: React.ReactNode, colorClass = "") {
  return (
    <div className="signal-row">
      <span className="signal-label">{label}</span>
      <span className={`signal-value ${colorClass}`}>{value}</span>
    </div>
  );
}

function velocityColor(v: number | null): string {
  if (v == null) return "muted";
  if (v >= 40) return "green";
  if (v >= 8)  return "";
  return "red";
}
function pressureColor(v: number | null): string {
  if (v == null) return "muted";
  if (v >= 2.5) return "green";
  if (v < 0.8)  return "red";
  return "";
}
function concColor(v: number | null): string {
  if (v == null) return "muted";
  if (v > 30) return "yellow";
  if (v < 10) return "green";
  return "";
}

function SignalCard({ s }: { s: ScoreEntry }) {
  return (
    <div className="card">
      <div className="card-title">Signal breakdown</div>
      {sig(
        "Buyer velocity",
        s.buyers_per_min != null
          ? `${s.buyers_per_min.toFixed(0)}/min`
          : "not measured",
        velocityColor(s.buyers_per_min),
      )}
      {sig(
        "Buy/sell pressure",
        s.buy_sell_ratio != null
          ? `${s.buy_sell_ratio.toFixed(1)}× buys`
          : "not measured",
        pressureColor(s.buy_sell_ratio),
      )}
      {sig(
        "Top-10 concentration",
        s.top10_pct != null
          ? `${Number(s.top10_pct).toFixed(1)}% of bought`
          : "not measured",
        concColor(s.top10_pct),
      )}
      {sig(
        "Liquidity trend",
        s.liquidity_growing == null
          ? "not measured"
          : s.liquidity_growing
          ? "growing ✓"
          : "flat/falling",
        s.liquidity_growing ? "green" : s.liquidity_growing === false ? "yellow" : "muted",
      )}
      {sig(
        "Supply in pool @ launch",
        s.pool_supply_pct_at_gate != null
          ? `${s.pool_supply_pct_at_gate}%`
          : "not measured",
        s.pool_supply_pct_at_gate != null && s.pool_supply_pct_at_gate >= 70
          ? "green"
          : s.pool_supply_pct_at_gate != null && s.pool_supply_pct_at_gate < 40
          ? "yellow"
          : "",
      )}
      {sig(
        "Sim haircut",
        s.haircut_bps != null ? `${s.haircut_bps}bps` : "—",
        s.haircut_bps != null && s.haircut_bps < 100 ? "green" : "",
      )}
    </div>
  );
}

function fmt(ts: string) {
  return new Date(ts).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" });
}

export function TokenDetailView({ d }: { d: TokenDetail }) {
  const latest = d.scores.at(-1);

  return (
    <>
      <a className="back-link" href="/">← Back to scanner</a>

      <div className="detail-header">
        <div className="detail-address">{d.token_address}</div>
        <div className="detail-meta">
          {d.passed === null && (
            <span className="badge badge-pending">⏳ Gate pending</span>
          )}
          {d.passed === true && (
            <span className="badge badge-pass">
              ✓ Passed{d.haircut_bps != null ? ` — ${d.haircut_bps}bps haircut` : ""}
            </span>
          )}
          {d.passed === false && (
            <span className="badge badge-reject">✕ {d.reject_reason ?? "Rejected"}</span>
          )}
          {latest && <ScoreBadgeLarge score={latest.score} />}
          <a
            className="row-link"
            href={`${DEXSCREENER}/${d.pool_address}`}
            target="_blank"
            rel="noopener noreferrer"
          >
            📈 Chart
          </a>
          <a
            className="row-link"
            href={`${BLOCKSCOUT}/token/${d.token_address}`}
            target="_blank"
            rel="noopener noreferrer"
          >
            🔍 Contract
          </a>
          <a
            className="row-link"
            href={`${BLOCKSCOUT}/address/${d.pool_address}`}
            target="_blank"
            rel="noopener noreferrer"
          >
            Pool
          </a>
        </div>
        <div className="detail-pool" style={{ marginTop: 6 }}>
          Pool: {d.pool_address}
        </div>
      </div>

      {/* Latest signal breakdown */}
      {latest && (
        <div className="cards">
          <SignalCard s={latest} />
          <div className="card">
            <div className="card-title">Context</div>
            {sig("Detected", new Date(d.detected_at).toLocaleString())}
            {sig("Score checkpoints", `${d.scores.length}`)}
            {sig("Funding / smart wallets", "not wired in Phase 1", "muted")}
          </div>
        </div>
      )}

      {/* Score history */}
      {d.scores.length > 0 && (
        <>
          <div className="card-title" style={{ marginBottom: 8 }}>Score history</div>
          <div className="score-history">
            {[...d.scores].reverse().map((s, i) => {
              const cls = s.score >= 75 ? "score-high" : s.score >= 40 ? "score-mid" : "score-low";
              return (
                <div className="score-row" key={i}>
                  <div className="score-row-num">
                    <span className={`score-badge ${cls}`}>{s.score}</span>
                  </div>
                  <div className="score-row-detail">
                    <div className="score-row-expl">{s.explanation}</div>
                  </div>
                  <div className="score-row-time">{fmt(s.scored_at)}</div>
                </div>
              );
            })}
          </div>
        </>
      )}

      {d.scores.length === 0 && d.passed && (
        <div className="empty">Scoring window not yet started.</div>
      )}
    </>
  );
}
