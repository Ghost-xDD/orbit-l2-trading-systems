#!/bin/bash
# Install the Alchemy exec RPC and compare it against the public endpoint.
# Prints latency only; the keyed URL is never echoed.
set -euo pipefail

ENVF=/var/lib/sleeper/sleeper.env
PUB=https://rpc.mainnet.chain.robinhood.com
ALCH=$(aws ssm get-parameter --name /sleeper/exec_rpc --with-decryption \
  --region us-east-1 --query Parameter.Value --output text)
test -n "$ALCH"

grep -v -E '^SLEEPER_EXEC_RPC=' "$ENVF" > "$ENVF.n"
printf 'SLEEPER_EXEC_RPC=%s\n' "$ALCH" >> "$ENVF.n"
chown sleeper:sleeper "$ENVF.n"
chmod 600 "$ENVF.n"
mv "$ENVF.n" "$ENVF"
echo "SLEEPER_EXEC_RPC installed"

echo "== sanity: chainId via alchemy =="
curl -s -X POST -H 'content-type: application/json' \
  --data '{"jsonrpc":"2.0","id":1,"method":"eth_chainId","params":[]}' "$ALCH" | head -c 120
echo

pct () { awk -v p="$2" 'BEGIN{c=0} {v[++c]=$1} END{n=int(c*p/100); if(n<1)n=1; printf "%.0f", v[n]*1000}' "$1"; }

bench () {
  local url="$1" label="$2" method="$3" params="$4" n=25
  local tmp; tmp=$(mktemp)
  for _ in $(seq $n); do
    curl -s -o /dev/null -w '%{time_starttransfer}\n' -X POST \
      -H 'content-type: application/json' \
      --data "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"$method\",\"params\":$params}" \
      "$url" >> "$tmp" || echo 9.999 >> "$tmp"
  done
  sort -n -o "$tmp" "$tmp"
  printf '  %-9s %-16s p50=%sms  p95=%sms  min=%sms\n' \
    "$label" "$method" "$(pct "$tmp" 50)" "$(pct "$tmp" 95)" "$(pct "$tmp" 4)"
  rm -f "$tmp"
}

echo "== fresh connection per call, 25 samples =="
for m in eth_chainId eth_blockNumber; do
  bench "$ALCH" alchemy "$m" '[]'
  bench "$PUB" public "$m" '[]'
done
BAL='["0x000000000000000000000000000000000000dEaD","latest"]'
bench "$ALCH" alchemy eth_getBalance "$BAL"
bench "$PUB" public eth_getBalance "$BAL"

echo "== keep-alive: 20 calls over one connection (what JsonRpc now does) =="
echo '{"jsonrpc":"2.0","id":1,"method":"eth_blockNumber","params":[]}' > /tmp/p.json
for label in alchemy public; do
  if [ "$label" = alchemy ]; then U="$ALCH"; else U="$PUB"; fi
  URLS=""
  for _ in $(seq 20); do URLS="$URLS $U"; done
  S=$(date +%s%N)
  # shellcheck disable=SC2086
  curl -s -o /dev/null -H 'content-type: application/json' \
    --data-binary @/tmp/p.json $URLS || true
  E=$(date +%s%N)
  awk -v ns=$(( E - S )) -v l="$label" \
    'BEGIN{printf "  %-9s 20 calls total=%.0fms  per-call=%.1fms\n", l, ns/1e6, ns/1e6/20}'
done
rm -f /tmp/p.json
