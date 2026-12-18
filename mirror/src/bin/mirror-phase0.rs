use alloy::primitives::Address;
use alloy::signers::local::PrivateKeySigner;
use anyhow::{anyhow, Context, Result};
use futures_util::{SinkExt, StreamExt};
use mirror::bench::{gate_ok, percentile_ns, synthetic_envelope};
use mirror::feed::{parse_feed_frame, FeedFrame};
use mirror::hot_path::{process_frame, process_payloads, triage, Triage};
use mirror::url::require_local_feed_url;
use std::collections::HashSet;
use std::env;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_tungstenite::{connect_async, tungstenite::Message};

const ANVIL_0: &str = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
const GOLDEN: Address = alloy::primitives::address!("668698b46a4bcd1c7396646c7bd628a6ed864f8d");
const DEFAULT_FEED: &str = "ws://127.0.0.1:9642/feed";
const DEFAULT_SEQUENCER: &str = "https://sequencer.mainnet.chain.robinhood.com";

fn main() {
    if let Err(err) = run() {
        eprintln!("mirror-phase0: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let mut args = env::args().skip(1);
    let cmd = args.next().unwrap_or_else(|| "bench".to_string());
    match cmd.as_str() {
        "bench" => cmd_bench(&args.collect::<Vec<_>>()),
        "live" => {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(cmd_live(&args.collect::<Vec<_>>()))
        }
        "rtt" => cmd_rtt(),
        other => Err(anyhow!("unknown command {other}; want bench|live|rtt")),
    }
}

fn cmd_bench(args: &[String]) -> Result<()> {
    let mut strict = false;
    let mut iters: usize = 100;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--strict" => strict = true,
            "--iters" => {
                i += 1;
                iters = args
                    .get(i)
                    .ok_or_else(|| anyhow!("--iters needs a value"))?
                    .parse()
                    .context("--iters")?;
            }
            other => return Err(anyhow!("unknown bench flag {other}")),
        }
        i += 1;
    }
    let signer: PrivateKeySigner = ANVIL_0.parse().context("anvil key")?;
    let roster = HashSet::from([
        GOLDEN,
        Address::repeat_byte(0x01),
        Address::repeat_byte(0x02),
        Address::repeat_byte(0x03),
        Address::repeat_byte(0x04),
    ]);
    let text = synthetic_envelope(include_bytes!("../../testdata/signed_tx.bin"), 200, 1, 1);
    for _ in 0..20 {
        let _ = process_frame(&text, &roster, &signer, 0);
    }
    let mut samples = Vec::with_capacity(iters);
    let mut recovered = 0usize;
    let mut hits = 0usize;
    for k in 0..iters {
        let out = process_frame(&text, &roster, &signer, k as u64);
        recovered = out.recovered;
        hits = out.roster_hits;
        samples.push(out.elapsed.as_nanos() as u64);
    }
    let p50 = percentile_ns(&samples, 50.0);
    let p99 = percentile_ns(&samples, 99.0);
    println!(
        "bench recovered={recovered} hits={hits} p50_us={} p99_us={} gate_ok={}",
        p50 / 1000,
        p99 / 1000,
        gate_ok(p99)
    );
    if strict && !gate_ok(p99) {
        anyhow::bail!("p99 exceeded 25ms in-process gate");
    }
    Ok(())
}

/// One websocket text message on its way to the worker.
struct LiveMsg {
    arrival: Instant,
    parsed_at: Instant,
    ordinal: usize,
    gap_ns: u64,
    frames: Vec<FeedFrame>,
}

struct WorkerOut {
    recs: Vec<LiveRec>,
    last_seq: u64,
    skipped_stale: u64,
    replays: u64,
    replay_frames_dropped: u64,
}

/// Per-message latency broken into the stages that can each stall independently.
struct LiveRec {
    ordinal: usize,
    seq: u64,
    frames: usize,
    payloads: usize,
    gap_ns: u64,
    parse_ns: u64,
    queue_ns: u64,
    proc_ns: u64,
    total_ns: u64,
}

async fn cmd_live(args: &[String]) -> Result<()> {
    let mut seconds: u64 = 30;
    let mut skip: usize = 20;
    let mut max_frames: usize = 4;
    let mut max_age = Duration::from_millis(100);
    let mut strict = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--seconds" => {
                i += 1;
                seconds = args
                    .get(i)
                    .ok_or_else(|| anyhow!("--seconds needs a value"))?
                    .parse()
                    .context("--seconds")?;
            }
            "--skip" => {
                i += 1;
                skip = args
                    .get(i)
                    .ok_or_else(|| anyhow!("--skip needs a value"))?
                    .parse()
                    .context("--skip")?;
            }
            "--max-frames" => {
                i += 1;
                max_frames = args
                    .get(i)
                    .ok_or_else(|| anyhow!("--max-frames needs a value"))?
                    .parse()
                    .context("--max-frames")?;
            }
            "--max-age-ms" => {
                i += 1;
                let ms: u64 = args
                    .get(i)
                    .ok_or_else(|| anyhow!("--max-age-ms needs a value"))?
                    .parse()
                    .context("--max-age-ms")?;
                max_age = Duration::from_millis(ms);
            }
            "--strict" => strict = true,
            other => return Err(anyhow!("unknown live flag {other}")),
        }
        i += 1;
    }
    let feed = env::var("MIRROR_FEED_WS").unwrap_or_else(|_| DEFAULT_FEED.to_string());
    require_local_feed_url(&feed).map_err(|_| anyhow!("refusing non-local mirror feed host"))?;
    let signer: PrivateKeySigner = ANVIL_0.parse().context("anvil key")?;
    let roster: HashSet<Address> = HashSet::new();
    let (tx, rx) = std::sync::mpsc::sync_channel::<LiveMsg>(64);
    let drops = Arc::new(AtomicU64::new(0));
    let drops_reader = Arc::clone(&drops);
    let worker = std::thread::spawn(move || {
        let mut recs: Vec<LiveRec> = Vec::new();
        let mut last_seq = 0u64;
        let mut skipped_stale = 0u64;
        let mut replays = 0u64;
        let mut replay_frames_dropped = 0u64;
        while let Ok(msg) = rx.recv() {
            let picked = Instant::now();
            let parse_ns = msg.parsed_at.duration_since(msg.arrival).as_nanos() as u64;
            let queue_ns = picked.duration_since(msg.parsed_at).as_nanos() as u64;
            let age = picked.duration_since(msg.arrival);
            if let Some(f) = msg.frames.last() {
                last_seq = f.sequence;
            }
            let frames = match triage(msg.frames.len(), age, max_frames, max_age) {
                Triage::SkipStale => {
                    skipped_stale += 1;
                    continue;
                }
                Triage::NewestFrameOnly => {
                    replays += 1;
                    replay_frames_dropped += msg.frames.len().saturating_sub(1) as u64;
                    &msg.frames[msg.frames.len() - 1..]
                }
                Triage::Process => &msg.frames[..],
            };
            let mut payloads = Vec::new();
            let mut seq = 0u64;
            for f in frames {
                seq = f.sequence;
                payloads.extend(f.payloads.iter().cloned());
            }
            let _out = process_payloads(&payloads, &roster, &signer, 0);
            let proc_ns = picked.elapsed().as_nanos() as u64;
            recs.push(LiveRec {
                ordinal: msg.ordinal,
                seq,
                frames: frames.len(),
                payloads: payloads.len(),
                gap_ns: msg.gap_ns,
                parse_ns,
                queue_ns,
                proc_ns,
                total_ns: msg.arrival.elapsed().as_nanos() as u64,
            });
        }
        WorkerOut {
            recs,
            last_seq,
            skipped_stale,
            replays,
            replay_frames_dropped,
        }
    });
    let mut handle = tokio::spawn(read_feed(feed, tx, drops_reader));
    let reader_err = tokio::select! {
        _ = tokio::time::sleep(Duration::from_secs(seconds)) => {
            handle.abort();
            let _ = (&mut handle).await;
            None
        }
        res = &mut handle => Some(match res {
            Ok(Err(e)) => e,
            Ok(Ok(())) => anyhow!("feed closed"),
            Err(_) => anyhow!("feed reader failed"),
        }),
    };
    if let Some(err) = reader_err {
        return Err(err);
    }
    let out = worker.join().unwrap_or_else(|_| WorkerOut {
        recs: Vec::new(),
        last_seq: 0,
        skipped_stale: 0,
        replays: 0,
        replay_frames_dropped: 0,
    });
    let dropped = drops.load(Ordering::Relaxed);
    println!(
        "live policy max_frames={max_frames} max_age_ms={} replays={} replay_frames_dropped={} skipped_stale={}",
        max_age.as_millis(),
        out.replays,
        out.replay_frames_dropped,
        out.skipped_stale
    );
    if out.recs.is_empty() {
        println!(
            "live msgs=0 drops={dropped} last_seq={} (no frames processed; relay up?)",
            out.last_seq
        );
        if strict {
            anyhow::bail!("live produced no samples");
        }
        return Ok(());
    }
    let steady_p99 = report_live(&out.recs, dropped, out.last_seq, skip);
    if strict {
        let p99 =
            steady_p99.ok_or_else(|| anyhow!("live --strict needs more samples than --skip"))?;
        if !gate_ok(p99) {
            anyhow::bail!("steady p99 exceeded 25ms in-process gate");
        }
    }
    Ok(())
}

fn report_live(recs: &[LiveRec], dropped: u64, last_seq: u64, skip: usize) -> Option<u64> {
    let stage = |pick: &dyn Fn(&LiveRec) -> u64, label: &str, rows: &[LiveRec]| {
        let v: Vec<u64> = rows.iter().map(pick).collect();
        println!(
            "live {label} p50_us={} p99_us={} max_us={}",
            percentile_ns(&v, 50.0) / 1000,
            percentile_ns(&v, 99.0) / 1000,
            v.iter().copied().max().unwrap_or(0) / 1000
        );
    };

    let max_payloads = recs.iter().map(|r| r.payloads).max().unwrap_or(0);
    let total_payloads: usize = recs.iter().map(|r| r.payloads).sum();
    println!(
        "live msgs={} drops={dropped} last_seq={last_seq} max_payloads={max_payloads} total_payloads={total_payloads}",
        recs.len()
    );
    stage(&|r| r.total_ns, "total", recs);
    stage(&|r| r.parse_ns, "parse", recs);
    stage(&|r| r.queue_ns, "queue", recs);
    stage(&|r| r.proc_ns, "proc ", recs);
    stage(&|r| r.gap_ns, "gap  ", recs);

    // The relay replays its backlog on connect, so the first messages are not
    // steady state. Report both so a startup burst cannot be mistaken for a
    // standing latency problem, or hidden behind one.
    let steady_p99 = if recs.len() > skip {
        let steady = &recs[skip..];
        let totals: Vec<u64> = steady.iter().map(|r| r.total_ns).collect();
        let p99 = percentile_ns(&totals, 99.0);
        println!(
            "live steady skip={skip} msgs={} p50_us={} p99_us={} max_us={} gate_ok={}",
            steady.len(),
            percentile_ns(&totals, 50.0) / 1000,
            p99 / 1000,
            totals.iter().copied().max().unwrap_or(0) / 1000,
            gate_ok(p99)
        );
        Some(p99)
    } else {
        None
    };

    let mut worst: Vec<&LiveRec> = recs.iter().collect();
    worst.sort_unstable_by_key(|r| std::cmp::Reverse(r.total_ns));
    for r in worst.iter().take(5) {
        println!(
            "worst ord={} seq={} frames={} payloads={} gap_us={} parse_us={} queue_us={} proc_us={} total_us={}",
            r.ordinal,
            r.seq,
            r.frames,
            r.payloads,
            r.gap_ns / 1000,
            r.parse_ns / 1000,
            r.queue_ns / 1000,
            r.proc_ns / 1000,
            r.total_ns / 1000
        );
    }
    steady_p99
}

async fn read_feed(feed: String, tx: SyncSender<LiveMsg>, drops: Arc<AtomicU64>) -> Result<()> {
    let (ws, _) = connect_async(&feed)
        .await
        .map_err(|_| anyhow!("feed connect failed"))?;
    let (mut sink, mut stream) = ws.split();
    let mut ping = tokio::time::interval(Duration::from_secs(20));
    ping.tick().await;
    let mut ordinal = 0usize;
    let mut prev: Option<Instant> = None;
    loop {
        tokio::select! {
            _ = ping.tick() => {
                sink.send(Message::Ping(Vec::new().into())).await.map_err(|_| anyhow!("feed ping failed"))?;
            }
            msg = stream.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        let arrival = Instant::now();
                        let gap_ns = prev
                            .map(|p| arrival.duration_since(p).as_nanos() as u64)
                            .unwrap_or(0);
                        prev = Some(arrival);
                        let frames = parse_feed_frame(text.as_ref());
                        let msg = LiveMsg {
                            arrival,
                            parsed_at: Instant::now(),
                            ordinal,
                            gap_ns,
                            frames,
                        };
                        ordinal += 1;
                        if tx.try_send(msg).is_err() {
                            drops.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => return Err(anyhow!("feed closed")),
                }
            }
        }
    }
}

fn cmd_rtt() -> Result<()> {
    let exec = env::var("MIRROR_EXEC_RPC").unwrap_or_default();
    let sequencer =
        env::var("MIRROR_SEQUENCER_RPC").unwrap_or_else(|_| DEFAULT_SEQUENCER.to_string());
    let client = reqwest::blocking::Client::builder()
        .pool_max_idle_per_host(4)
        .timeout(Duration::from_secs(8))
        .build()
        .map_err(|_| anyhow!("rtt client build failed"))?;
    if !exec.is_empty() {
        probe_named(&client, "exec", &exec)?;
    }
    probe_named(&client, "sequencer", &sequencer)?;
    Ok(())
}

fn probe_named(client: &reqwest::blocking::Client, name: &str, url: &str) -> Result<()> {
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "eth_sendRawTransaction",
        "params": ["0x00"]
    });
    drain_post(client, url, &body)?;
    let mut samples = Vec::new();
    for _ in 0..20 {
        let t0 = Instant::now();
        let res = client.post(url).json(&body).send();
        let dt = t0.elapsed().as_nanos() as u64;
        match res {
            Ok(response) => {
                if response.bytes().is_err() {
                    return Err(anyhow!("rtt probe failed"));
                }
                samples.push(dt);
            }
            Err(_) => return Err(anyhow!("rtt probe failed")),
        }
    }
    let p50 = percentile_ns(&samples, 50.0);
    let p99 = percentile_ns(&samples, 99.0);
    println!(
        "rtt endpoint={name} p50_us={} p99_us={}",
        p50 / 1000,
        p99 / 1000
    );
    Ok(())
}

fn drain_post(
    client: &reqwest::blocking::Client,
    url: &str,
    body: &serde_json::Value,
) -> Result<()> {
    match client.post(url).json(body).send() {
        Ok(response) => {
            response.bytes().map_err(|_| anyhow!("rtt probe failed"))?;
            Ok(())
        }
        Err(_) => Err(anyhow!("rtt probe failed")),
    }
}
