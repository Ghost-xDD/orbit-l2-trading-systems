use crate::engine::{DeskStatus, TapeLoad};
use crate::page::Page;
use crate::preset::Preset;

pub fn page_html(page: &Page, desk: &DeskStatus) -> String {
    let mut body = String::new();
    body.push_str("<!doctype html><meta charset=utf-8><title>Echo fire</title>");
    body.push_str("<style>");
    body.push_str(DESK_CSS);
    body.push_str("</style><header>");
    body.push_str("<form method=post class=presets>");
    for preset in Preset::ALL {
        let on = preset == page.preset;
        body.push_str(&format!(
            "<button formaction=/preset/{} aria-pressed={} class={}>${}</button>",
            preset.usd(),
            if on { "true" } else { "false" },
            if on { "on" } else { "off" },
            preset.usd()
        ));
    }
    body.push_str("</form>");
    body.push_str(&format!("<p id=trade>{}</p>", escape(&trade_line(page))));
    body.push_str("<dl id=tape>");
    body.push_str(&format!(
        "<div>Feed <b>{}</b></div>",
        if desk.feed_up { "Connected" } else { "Not connected" }
    ));
    body.push_str(&format!("<div>Head <b>{}</b></div>", head_line(desk.head)));
    body.push_str(&format!("<div>Tape <b>{}</b></div>", escape(load_line(desk.load))));
    body.push_str(&format!("<div>ETH <b>{}</b></div>", escape(&eth_line(desk))));
    body.push_str("</dl>");
    if desk.waiting_on_eth {
        body.push_str("<p id=unscored>A buy is still unscored. The ETH price has not reached its block.</p>");
    }
    body.push_str("</header><main id=board>");
    if let Some(message) = rank_message(page.empty.as_deref(), desk.load, page.cards.is_empty()) {
        body.push_str(&format!("<p id=empty>{}</p>", escape(&message)));
    }
    for card in &page.cards {
        body.push_str("<section>");
        body.push_str(&format!("<h2>{}</h2>", escape(&card.symbol)));
        body.push_str(&format!("<p>{}</p>", escape(&card.echo_line)));
        body.push_str(&format!("<p>{}</p>", escape(&card.markout_line)));
        body.push_str(&format!("<p>{}</p>", escape(&card.detail_line)));
        body.push_str(&format!("<p>{}</p>", escape(&card.state_line)));
        if card.fire {
            body.push_str(&format!(
                "<form method=post action=/fire/{}><button>Fire</button></form>",
                escape(&card.symbol)
            ));
        }
        body.push_str("</section>");
    }
    body.push_str("</main>");
    body.push_str("<script>");
    body.push_str(DESK_JS);
    body.push_str("</script>");
    body
}

pub fn page_json(page: &Page, desk: &DeskStatus) -> String {
    let cards: Vec<_> = page
        .cards
        .iter()
        .map(|card| {
            serde_json::json!({
                "symbol": card.symbol,
                "echo": card.echo_line,
                "markout": card.markout_line,
                "detail": card.detail_line,
                "state": card.state_line,
                "fire": card.fire,
            })
        })
        .collect();
    serde_json::json!({
        "preset": page.preset.usd(),
        "trade": trade_line(page),
        "message": rank_message(page.empty.as_deref(), desk.load, page.cards.is_empty()),
        "load": load_line(desk.load),
        "feed": if desk.feed_up { "Connected" } else { "Not connected" },
        "head": head_line(desk.head),
        "eth": eth_line(desk),
        "unscored": desk.waiting_on_eth,
        "cards": cards,
    })
    .to_string()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Board,
    Document,
    Preset(u64),
    Fire(String),
}

pub fn route(line: &str) -> Route {
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");
    if method == "GET" && path == "/board" {
        return Route::Board;
    }
    if method == "POST" {
        if let Some(usd) = path.strip_prefix("/preset/") {
            let usd = match usd {
                "300" => 300,
                "1200" => 1200,
                _ => 600,
            };
            return Route::Preset(usd);
        }
        if let Some(symbol) = path.strip_prefix("/fire/") {
            if !symbol.is_empty() {
                return Route::Fire(symbol.to_string());
            }
        }
    }
    Route::Document
}

fn trade_line(page: &Page) -> String {
    if let Some(strip) = &page.strip {
        return strip.clone();
    }
    if let Some(card) = page.cards.iter().find(|card| card.state_line == "Checking") {
        return format!("Checking {}", card.symbol);
    }
    "Flat".into()
}

fn rank_message(empty: Option<&str>, load: TapeLoad, no_cards: bool) -> Option<String> {
    match load {
        TapeLoad::Running if no_cards => Some("The six-hour load is still running.".into()),
        TapeLoad::Failed if no_cards => Some("The tape was not updated.".into()),
        TapeLoad::Finished => empty.map(str::to_string),
        _ => None,
    }
}

fn load_line(load: TapeLoad) -> &'static str {
    match load {
        TapeLoad::Running => "The six-hour load is still running.",
        TapeLoad::Finished => "Six-hour load finished.",
        TapeLoad::Failed => "The tape was not updated.",
    }
}

fn head_line(head: u64) -> String {
    if head == 0 {
        "no head yet".into()
    } else {
        head.to_string()
    }
}

fn eth_line(desk: &DeskStatus) -> String {
    match (&desk.eth_usd, desk.eth_block) {
        (Some(usd), Some(block)) => format!("{usd} · block {block}"),
        (Some(usd), None) => usd.clone(),
        _ => "ETH price not in".into(),
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

const DESK_CSS: &str = "body{margin:0;background:#101208;color:#efe7d2;font:20px/1.35 ui-sans-serif,system-ui,sans-serif}header{display:grid;gap:12px;padding:16px 20px;border-bottom:1px solid #2a2e22;position:sticky;top:0;background:#101208}.presets{display:flex;gap:8px}.presets button{font:inherit;padding:10px 18px;border:1px solid #3c4230;background:#181b12;color:inherit;border-radius:6px;cursor:pointer}.presets button.on{background:#e6f27a;color:#14160c;border-color:#e6f27a;font-weight:700}#trade{margin:0;font-size:22px;min-height:1.3em}#tape{display:flex;flex-wrap:wrap;gap:8px 28px;margin:0}#tape div{color:#c9c2ae}#tape b{color:#efe7d2;font-weight:650}#unscored{margin:0;color:#e6b15c}main{padding:8px 20px 32px}section{display:grid;grid-template-columns:minmax(7rem,10rem) 1fr auto;gap:2px 16px;padding:14px 0;border-bottom:1px solid #2a2e22;align-items:center}h2{margin:0;font-size:28px;grid-row:1/span 4}section p{margin:0}section form{grid-column:3;grid-row:1/span 4}button{font:inherit;background:#e6f27a;color:#14160c;border:0;padding:10px 18px;border-radius:6px;font-weight:700;cursor:pointer}#empty{color:#c9c2ae}";

const DESK_JS: &str = r##"let last="";
async function tick(){
  let res;
  try{res=await fetch("/board")}catch(e){return}
  if(!res.ok)return;
  const text=await res.text();
  if(text===last)return;
  last=text;
  const d=JSON.parse(text);
  document.querySelectorAll(".presets button").forEach(b=>{
    const on=b.textContent==="$"+d.preset;
    b.classList.toggle("on",on);
    b.setAttribute("aria-pressed",on?"true":"false");
  });
  document.getElementById("trade").textContent=d.trade||"";
  const bits=document.querySelectorAll("#tape b");
  if(bits.length>=4){
    bits[0].textContent=d.feed;
    bits[1].textContent=d.head;
    bits[2].textContent=d.load;
    bits[3].textContent=d.eth;
  }
  let note=document.getElementById("unscored");
  if(d.unscored){
    if(!note){
      note=document.createElement("p");
      note.id="unscored";
      note.textContent="A buy is still unscored. The ETH price has not reached its block.";
      document.querySelector("header").appendChild(note);
    }
  }else if(note){note.remove()}
  const board=document.getElementById("board");
  board.replaceChildren();
  if(d.message){
    const p=document.createElement("p");
    p.id="empty";
    p.textContent=d.message;
    board.appendChild(p);
  }
  for(const c of d.cards){
    const s=document.createElement("section");
    const h=document.createElement("h2");
    h.textContent=c.symbol;
    s.appendChild(h);
    for(const line of [c.echo,c.markout,c.detail,c.state]){
      const p=document.createElement("p");
      p.textContent=line;
      s.appendChild(p);
    }
    if(c.fire){
      const f=document.createElement("form");
      f.method="post";
      f.action="/fire/"+c.symbol;
      const b=document.createElement("button");
      b.textContent="Fire";
      f.appendChild(b);
      s.appendChild(f);
    }
    board.appendChild(s);
  }
}
setInterval(tick,1000);
tick();
"##;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::{render, Bag, CardView};
    use crate::score::Card;

    #[test]
    fn ready_card_has_a_fire_button_and_the_echo_line() {
        let card = Card {
            pool: "p".into(),
            symbol: "ZPK".into(),
            followed: 8,
            prints: 10,
            markout: 0.124,
            liquidity_usd: 18_000.0,
            wait_blocks: 0,
        };
        let page = render(Preset::Usd600, &[card], Bag::Flat);
        let html = page_html(&page, &crate::engine::DeskStatus::settled());
        assert!(html.contains("8/10 followed"));
        assert!(html.contains("+12%"));
        assert!(html.contains("Ready"));
        assert!(html.contains("action=/fire/ZPK"));
        assert!(html.contains("No pool").eq(&false) || page.empty.is_none());
        let _ = CardView {
            symbol: "ZPK".into(),
            echo_line: page.cards[0].echo_line.clone(),
            markout_line: page.cards[0].markout_line.clone(),
            detail_line: page.cards[0].detail_line.clone(),
            state_line: page.cards[0].state_line.clone(),
            fire: true,
        };
    }

    fn sample(symbol: &str, wait: u64) -> Card {
        Card {
            pool: symbol.into(),
            symbol: symbol.into(),
            followed: 8,
            prints: 10,
            markout: 0.124,
            liquidity_usd: 18_000.0,
            wait_blocks: wait,
        }
    }

    #[test]
    fn a_waiting_card_has_no_fire_and_the_armed_preset_has_no_star() {
        let page = render(Preset::Usd600, &[sample("ZPK", 0), sample("AAA", 14)], Bag::Flat);
        let html = page_html(&page, &crate::engine::DeskStatus::settled());
        assert!(html.contains("action=/fire/ZPK"));
        assert!(!html.contains("action=/fire/AAA"));
        assert!(html.contains("Wait 14 blocks"));
        assert!(html.contains("formaction=/preset/300"));
        assert!(html.contains("formaction=/preset/600"));
        assert!(html.contains("formaction=/preset/1200"));
        assert!(html.contains("formaction=/preset/600 aria-pressed=true"));
        assert!(!html.contains('*'));
        assert!(html.contains("fetch(\"/board\")"));
    }

    #[test]
    fn checking_open_and_retry_hide_every_fire_button() {
        let cards = [sample("ZPK", 0), sample("AAA", 0)];
        let checking = page_html(
            &render(Preset::Usd600, &cards, Bag::Checking { symbol: "ZPK".into() }),
            &crate::engine::DeskStatus::settled(),
        );
        assert!(!checking.contains("action=/fire/"));
        assert!(!checking.contains("sell at block"));
        assert!(checking.contains("Checking"));
        let open = page_html(
            &render(
                Preset::Usd600,
                &cards,
                Bag::Open { symbol: "ZPK".into(), sell_at: 71275249 },
            ),
            &crate::engine::DeskStatus::settled(),
        );
        assert!(!open.contains("action=/fire/"));
        assert!(open.contains("In ZPK · sell at block 71275249"));
        let retry = page_html(
            &render(Preset::Usd600, &cards, Bag::Retrying { symbol: "ZPK".into() }),
            &crate::engine::DeskStatus::settled(),
        );
        assert!(!retry.contains("action=/fire/"));
        assert!(retry.contains("Selling ZPK · retrying"));
    }

    #[test]
    fn a_running_load_does_not_use_the_empty_sentence() {
        let page = render(Preset::Usd600, &[], Bag::Flat);
        let running = page_html(&page, &crate::engine::DeskStatus::running());
        assert!(!running.contains("No pool has 5 quiet prints at this size."));
        assert!(running.contains("The six-hour load is still running."));
        let failed = page_html(&page, &crate::engine::DeskStatus::failed());
        assert!(!failed.contains("No pool has 5 quiet prints at this size."));
        assert!(failed.contains("The tape was not updated."));
        let done = page_html(&page, &crate::engine::DeskStatus::settled());
        assert!(done.contains("No pool has 5 quiet prints at this size."));
    }

    #[test]
    fn the_board_read_is_json_and_a_get_cannot_fire() {
        let page = render(Preset::Usd300, &[sample("ZPK", 0)], Bag::Flat);
        let body = page_json(&page, &crate::engine::DeskStatus::settled());
        assert!(body.contains("\"fire\":true"));
        assert!(!body.contains("action=/fire/"));
        assert_eq!(route("GET /board HTTP/1.1"), Route::Board);
        assert_eq!(route("POST /preset/300 HTTP/1.1"), Route::Preset(300));
        assert_eq!(route("POST /fire/ZPK HTTP/1.1"), Route::Fire("ZPK".into()));
        assert_eq!(route("GET /fire/ZPK HTTP/1.1"), Route::Document);
    }
}
