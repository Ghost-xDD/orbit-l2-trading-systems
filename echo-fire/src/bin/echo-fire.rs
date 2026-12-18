use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

use alloy::primitives::Address;
use echo_fire::engine::Engine;
use echo_fire::engine::TapeLoad;
use echo_fire::html::{page_html, page_json, route, Route};
use echo_fire::live;
use echo_fire::page::Bag;
use echo_fire::preset::Preset;
use mirror::send::{eth_call_body, DualPath};
use mirror::types::EncodeCtx;
use mirror::wallets::load_pool_from_env;

fn main() {
    let bind = std::env::var("ECHO_BIND").unwrap_or_else(|_| "127.0.0.1:8787".into());
    if std::env::var("ECHO_LIVE").ok().as_deref() == Some("1") {
        run_live(&bind);
    }
    let mut engine = Engine::new(Vec::new(), 0.0);
    if let Ok(token) = std::env::var("MIRROR_DIRECT_TOKEN") {
        match Engine::direct_feed_url(&token) {
            Ok(url) => {
                if url.contains("/ultra/") {
                    eprintln!("refusing ultra feed");
                    std::process::exit(1);
                }
                eprintln!("direct feed configured");
            }
            Err(()) => {
                eprintln!("invalid direct feed token");
                std::process::exit(1);
            }
        }
    }
    let listener = TcpListener::bind(&bind).unwrap_or_else(|err| {
        eprintln!("bind failed: {err}");
        std::process::exit(1);
    });
    eprintln!("echo-fire listening on {bind}");
    for mut stream in listener.incoming().flatten() {
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]);
        let line = req.lines().next().unwrap_or("");
        match route(line) {
            Route::Preset(usd) => {
                engine.preset = preset_of(usd);
            }
            Route::Fire(symbol) => {
                let _ = engine.fire_request(&symbol);
            }
            Route::Board => {
                let body = page_json(&engine.page(), &engine.desk_status());
                write_body(&mut stream, "application/json", &body);
                continue;
            }
            Route::Document => {}
        }
        let html = page_html(&engine.page(), &engine.desk_status());
        write_body(&mut stream, "text/html; charset=utf-8", &html);
    }
}

struct Live {
    engine: Engine,
    nonce: u64,
    armed_at: Option<u64>,
}

fn run_live(bind: &str) -> ! {
    let token = std::env::var("MIRROR_DIRECT_TOKEN").unwrap_or_else(|_| {
        eprintln!("direct token missing");
        std::process::exit(1);
    });
    let url = match Engine::direct_feed_url(&token) {
        Ok(url) if !url.contains("/ultra/") => url,
        _ => {
            eprintln!("refusing feed");
            std::process::exit(1);
        }
    };
    let dual = Arc::new(DualPath::from_env().unwrap_or_else(|| {
        eprintln!("exec rpc missing");
        std::process::exit(1);
    }));
    let (pool, signers) = load_pool_from_env().unwrap_or_else(|| {
        eprintln!("wallet missing");
        std::process::exit(1);
    });
    let (wallet, signer) = signers.into_iter().next().unwrap_or_else(|| {
        eprintln!("wallet missing");
        std::process::exit(1);
    });
    let swapper = pool.pair(0).map(|(_, swapper)| swapper).unwrap_or_else(|| {
        eprintln!("swapper missing");
        std::process::exit(1);
    });
    let ctx = EncodeCtx {
        swapper,
        recipient: wallet,
    };
    let signer = Arc::new(signer);
    let live = Arc::new(Mutex::new(Live {
        engine: Engine::desk(),
        nonce: pool.nonce(0),
        armed_at: None,
    }));
    let warm_live = Arc::clone(&live);
    let warm_dual = Arc::clone(&dual);
    thread::spawn(move || warm_tape(&warm_dual, &warm_live));
    let (price_tx, price_rx) = std::sync::mpsc::sync_channel(1);
    let price_live = Arc::clone(&live);
    let price_dual = Arc::clone(&dual);
    thread::spawn(move || watch_weth_price(price_rx, price_live, price_dual));
    let feed = Arc::clone(&live);
    let feed_dual = Arc::clone(&dual);
    let feed_signer = Arc::clone(&signer);
    let feed_ctx = ctx;
    thread::spawn(move || read_feed(url, feed, feed_dual, feed_signer, feed_ctx, wallet, swapper, price_tx));
    eprintln!("echo-fire live on {bind}");
    serve(bind, &live, &dual, &signer, ctx, wallet);
}

fn wait_head(dual: &DualPath) -> Option<u64> {
    for _ in 0..8 {
        if let (Some(head), _) = dual.poll_heads() {
            return Some(head);
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    None
}

fn tape_path() -> String {
    std::env::var("ECHO_TAPE").unwrap_or_else(|_| "echo-tape.json".into())
}

fn warm_tape(dual: &DualPath, live: &Mutex<Live>) {
    dual.warm();
    mark_load(live, TapeLoad::Running);
    let Some(head) = wait_head(dual) else {
        mark_load(live, TapeLoad::Failed);
        eprintln!("warmup head missing");
        std::process::exit(1);
    };
    let path = tape_path();
    let saved = std::fs::read_to_string(&path).ok();
    let mark = saved.as_deref().and_then(|text| {
        let mut probe = Engine::desk();
        probe.load_tape_json(text)
    });
    let job = live::warm_job(mark.as_ref(), head);
    if !job.cold {
        if let Some(text) = &saved {
            if let Ok(mut guard) = live.lock() {
                let _ = guard.engine.load_tape_json(text);
            }
        }
    }
    if job.from > job.to {
        if let Ok(mut guard) = live.lock() {
            guard.engine.catch_up(head);
            store_tape(&path, &guard.engine.tape_json());
            guard.engine.note_load(TapeLoad::Finished);
        }
        return;
    }
    let mut ids = Vec::new();
    if !job.cold {
        if let Ok(guard) = live.lock() {
            ids = guard.engine.tape_mark().pools;
        }
    }
    let reg_from = if job.cold { 0 } else { job.from.min(head) };
    let Some(registered) = dual.exec_rpc(&live::registered_query(reg_from, head)) else {
        eprintln!("warmup incomplete; tape not advanced");
        mark_load(live, TapeLoad::Failed);
        return;
    };
    for id in live::registered_ids(&registered) {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    if ids.is_empty() {
        if let Ok(mut guard) = live.lock() {
            guard.engine.catch_up(head);
            store_tape(&path, &guard.engine.tape_json());
            guard.engine.note_load(TapeLoad::Finished);
        }
        return;
    }
    let mut swap_bodies = Vec::new();
    let mut rows = Vec::new();
    let mut from = job.from;
    let mut complete = true;
    while from <= job.to {
        let to = (from + 1_999).min(job.to);
        for id_chunk in ids.chunks(80) {
            match dual.exec_rpc(&live::swap_log_query_pools(from, to, id_chunk)) {
                Some(body) => {
                    rows.extend(live::warm_rows(&body));
                    swap_bodies.push(body);
                }
                None => {
                    complete = false;
                    break;
                }
            }
        }
        if !complete {
            break;
        }
        from = to.saturating_add(1);
    }
    if !complete {
        eprintln!("warmup incomplete; tape not advanced");
        mark_load(live, TapeLoad::Failed);
        return;
    }
    let unknown: Vec<[u8; 32]> = {
        let known = live.lock().ok();
        live::pool_ids(&rows)
            .into_iter()
            .filter(|id| known.as_ref().map(|guard| !guard.engine.has_pool(id)).unwrap_or(true))
            .collect()
    };
    for ids in unknown.chunks(80) {
        if let Some(body) = dual.exec_rpc(&live::init_query(ids)) {
            if let Ok(mut guard) = live.lock() {
                guard.engine.warm(&body, &std::collections::HashMap::new());
            }
        }
    }
    let mut hashes = Vec::new();
    if let Ok(guard) = live.lock() {
        for row in &rows {
            let Some(id) = row.log.topics.get(1) else {
                continue;
            };
            if guard.engine.has_pool(id) && !hashes.contains(&row.tx) {
                hashes.push(row.tx);
            }
        }
    }
    let mut senders = std::collections::HashMap::new();
    for chunk in hashes.chunks(100) {
        if let Some(body) = dual.exec_rpc(&live::txs_query(chunk)) {
            senders.extend(live::senders_in_txs(&body));
        }
    }
    if let Some(body) = dual.exec_rpc(&live::weth_price_query(job.from, head)) {
        if let Ok(mut guard) = live.lock() {
            guard.engine.apply_weth_swaps(&body, head);
        }
    }
    if let Ok(mut guard) = live.lock() {
        for body in &swap_bodies {
            guard.engine.warm(body, &senders);
        }
        for row in &rows {
            if let Some(id) = row.log.topics.get(1) {
                if let Some(sqrt) = echo_fire::money::sqrt_price_x96(&row.log.data) {
                    guard.engine.note_sqrt(*id, sqrt);
                }
            }
        }
        guard.engine.catch_up(head);
        let ids = guard.engine.tape_mark().pools;
        drop(guard);
        for chunk in ids.chunks(80) {
            if let Some(body) = dual.exec_rpc(&live::modify_query(chunk)) {
                if let Ok(mut guard) = live.lock() {
                    guard.engine.apply_modify_logs(&body);
                }
            }
        }
        if let Ok(mut guard) = live.lock() {
            store_tape(&path, &guard.engine.tape_json());
            guard.engine.note_load(TapeLoad::Finished);
        }
    }
}

fn mark_load(live: &Mutex<Live>, load: TapeLoad) {
    if let Ok(mut guard) = live.lock() {
        guard.engine.note_load(load);
    }
}

fn preset_of(usd: u64) -> Preset {
    match usd {
        300 => Preset::Usd300,
        1200 => Preset::Usd1200,
        _ => Preset::Usd600,
    }
}

fn store_tape(path: &str, body: &str) {
    let tmp = format!("{path}.tmp");
    if std::fs::write(&tmp, body).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

fn watch_weth_price(
    rx: std::sync::mpsc::Receiver<u64>,
    live: Arc<Mutex<Live>>,
    dual: Arc<DualPath>,
) {
    let mut through = live.lock().map(|guard| guard.engine.head()).unwrap_or(0);
    while let Ok(mut head) = rx.recv() {
        while let Ok(newer) = rx.try_recv() {
            head = newer;
        }
        if head <= through {
            continue;
        }
        let Some(body) = dual.exec_rpc(&live::weth_price_query(through.saturating_add(1), head)) else {
            continue;
        };
        if let Ok(mut guard) = live.lock() {
            guard.engine.apply_weth_swaps(&body, head);
            through = head;
        }
    }
}

fn read_feed(
    url: String,
    live: Arc<Mutex<Live>>,
    dual: Arc<DualPath>,
    signer: Arc<alloy::signers::local::PrivateKeySigner>,
    ctx: EncodeCtx,
    wallet: Address,
    swapper: Address,
    prices: std::sync::mpsc::SyncSender<u64>,
) {
    let mut socket = match tungstenite::connect(&url) {
        Ok((socket, _)) => {
            if let Ok(mut guard) = live.lock() {
                guard.engine.note_feed(true);
            }
            socket
        }
        Err(_) => {
            if let Ok(mut guard) = live.lock() {
                guard.engine.note_feed(false);
            }
            eprintln!("direct connect failed");
            return;
        }
    };
    loop {
        let msg = match socket.read() {
            Ok(msg) => msg,
            Err(_) => {
                if let Ok(mut guard) = live.lock() {
                    guard.engine.note_feed(false);
                }
                eprintln!("direct feed closed");
                return;
            }
        };
        let tungstenite::Message::Text(text) = msg else {
            continue;
        };
        let Ok(mut guard) = live.lock() else {
            continue;
        };
        guard.engine.ingest_frames(&text);
        let _ = prices.try_send(guard.engine.head());
        let our = wallet.to_string();
        if matches!(guard.engine.bag, Bag::Checking { .. }) {
            if guard
                .engine
                .swaps_traded_by(&our)
                .is_some_and(|block| guard.armed_at.is_some_and(|at| block >= at))
            {
                if let Some(block) = guard.engine.swaps_traded_by(&our) {
                    guard.engine.buy_landed(block);
                }
            } else if guard
                .armed_at
                .is_some_and(|at| guard.engine.head().saturating_sub(at) > 8)
            {
                guard.engine.buy_missed();
                guard.armed_at = None;
            }
        }
        if !matches!(live::sell_step(&guard.engine.bag, guard.engine.head()), live::SellStep::Submit) {
            continue;
        }
        let (Bag::Open { symbol, .. } | Bag::Retrying { symbol }) = guard.engine.bag.clone() else {
            continue;
        };
        let Some(token) = guard.engine.token_of(&symbol) else {
            continue;
        };
        let Some(amount) = dual.balance_of(Address::from(token), swapper) else {
            continue;
        };
        if amount.is_zero() {
            continue;
        }
        let nonce = guard.nonce;
        let Ok(raw) = guard.engine.signed_sell(&symbol, amount, &ctx, signer.as_ref(), nonce) else {
            continue;
        };
        guard.nonce = nonce.saturating_add(1);
        drop(guard);
        let posted = dual.post_raw(&raw);
        if !posted.sequencer_ok && !posted.exec_ok {
            if let Ok(mut guard) = live.lock() {
                guard.engine.sell_missed();
            }
        }
    }
}

fn serve(
    bind: &str,
    live: &Arc<Mutex<Live>>,
    dual: &DualPath,
    signer: &alloy::signers::local::PrivateKeySigner,
    ctx: EncodeCtx,
    wallet: Address,
) -> ! {
    let listener = TcpListener::bind(bind).unwrap_or_else(|err| {
        eprintln!("bind failed: {err}");
        std::process::exit(1);
    });
    for mut stream in listener.incoming().flatten() {
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]);
        let line = req.lines().next().unwrap_or("");
        let Ok(mut guard) = live.lock() else {
            continue;
        };
        match route(line) {
            Route::Preset(usd) => {
                guard.engine.preset = preset_of(usd);
            }
            Route::Board => {
                let body = page_json(&guard.engine.page(), &guard.engine.desk_status());
                drop(guard);
                write_body(&mut stream, "application/json", &body);
                continue;
            }
            Route::Fire(symbol) => {
            let usd = guard.engine.preset.usd();
            let before = guard.engine.last_block(&symbol);
            let round = guard.engine.roundtrip(&symbol, usd, &ctx);
            let nonce = guard.nonce;
            drop(guard);
            let call_body = match round {
                Ok(call) => dual
                    .exec_rpc(&eth_call_body(wallet, call.to, &call.calldata))
                    .unwrap_or_default(),
                Err(()) => String::new(),
            };
            let Ok(mut guard) = live.lock() else {
                continue;
            };
            let quiet = guard.engine.last_block(&symbol) != before;
            let raw = guard
                .engine
                .signed_buy(&symbol, usd, &ctx, &call_body, quiet, signer, nonce)
                .ok();
            if raw.is_some() {
                guard.nonce = nonce.saturating_add(1);
                guard.armed_at = Some(guard.engine.head());
                let _ = guard.engine.click(&symbol, true, false);
            }
            let html = page_html(&guard.engine.page(), &guard.engine.desk_status());
            drop(guard);
            if let Some(raw) = raw {
                let _ = dual.post_raw(&raw);
            }
            write_body(&mut stream, "text/html; charset=utf-8", &html);
            continue;
            }
            Route::Document => {}
        }
        let html = page_html(&guard.engine.page(), &guard.engine.desk_status());
        write_body(&mut stream, "text/html; charset=utf-8", &html);
    }
    std::process::exit(0);
}

fn write_body(stream: &mut impl Write, content_type: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(resp.as_bytes());
}
