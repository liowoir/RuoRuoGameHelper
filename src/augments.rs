// 海克斯查詢：國服統計資料（Hexdata、AramHex 公開頁面）+ 本機客戶端的繁體名稱
// 只讀公開網頁、每日最多自動更新一次，並在介面標示來源。
use eframe::egui;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const HEXDATA_URL: &str = "https://hexdata.com.cn/augments";
const ARAMHEX_URL: &str = "https://aramhex.com/data/";
const UA: &str = "RuoRuoGameHelper/1.0 (personal use; refreshes at most once a day)";
const MAX_AGE_SECS: u64 = 24 * 3600;
const MIN_MANUAL_GAP_SECS: u64 = 600;

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Aug {
    pub id: u32,
    pub name_tw: String,
    pub name_cn: String,
    pub rarity: String, // 棱彩 / 金色 / 銀色
    pub winrate: f32,
    pub score: f32,
    pub games: f64,
    pub games_text: String,
    pub heroes: u32,
    pub slug: String,
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Cache {
    pub fetched_at: u64,
    pub patch: String,
    pub date: String,
    pub augs: Vec<Aug>,
}

#[derive(Default)]
pub struct AugState {
    pub cache: Cache,
    pub status: String,
    pub loading: bool,
}

pub type AugRef = Arc<Mutex<AugState>>;

fn cache_path() -> std::path::PathBuf {
    crate::app_dir().join("augments_cache.json")
}

fn epoch() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn unescape(s: &str) -> String {
    s.replace("&amp;", "&").replace("&#39;", "'").replace("&quot;", "\"").replace("&lt;", "<").replace("&gt;", ">").trim().to_string()
}

fn parse_count(t: &str) -> f64 {
    let t = t.trim();
    let num: f64 = t.trim_end_matches(|c: char| !c.is_ascii_digit() && c != '.').replace(',', "").trim().parse().unwrap_or(0.0);
    if t.contains('亿') {
        num * 1e8
    } else if t.contains('万') {
        num * 1e4
    } else {
        num
    }
}

pub fn web_get(url: &str) -> Result<String, String> {
    let client = reqwest::blocking::Client::builder().user_agent(UA).timeout(Duration::from_secs(20)).build().map_err(|e| e.to_string())?;
    let r = client.get(url).send().map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("{} HTTP {}", url, r.status()));
    }
    r.text().map_err(|e| e.to_string())
}

fn load_cache() -> Option<Cache> {
    std::fs::read_to_string(cache_path()).ok().and_then(|s| serde_json::from_str(&s).ok())
}

fn fetch_all(old: &Cache) -> Result<Cache, String> {
    let hex = web_get(HEXDATA_URL)?;
    let aram = web_get(ARAMHEX_URL)?;
    let mut map: HashMap<u32, Aug> = HashMap::new();

    // Hexdata：名稱、編號、綜合評分、勝率
    let re_hex = Regex::new(r#"<tr><td><a href="/augment/(\d+)-([^"]+)">([^<]+)</a></td><td>综合评分 ([\d.]+) · 胜率 ([\d.]+)%</td>"#).unwrap();
    for c in re_hex.captures_iter(&hex) {
        let id: u32 = c[1].parse().unwrap_or(0);
        let e = map.entry(id).or_default();
        e.id = id;
        e.slug = c[2].to_string();
        e.name_cn = unescape(&c[3]);
        e.score = c[4].parse().unwrap_or(0.0);
        e.winrate = c[5].parse().unwrap_or(0.0);
    }
    if map.is_empty() {
        return Err("Hexdata 頁面格式已變動，解析不到資料".into());
    }

    // AramHex：稀有度、局數、英雄數（依 h2 分段）
    let re_sec = Regex::new(r"<h2>(棱彩|金色|银色)海克斯").unwrap();
    let re_row = Regex::new(r#"<tr><td><a href="/data/augment/(\d+)/">([^<]+)</a></td><td>\d+</td><td>([\d.]+)%</td><td>([^<]+)</td><td>(\d+)</td></tr>"#).unwrap();
    let marks: Vec<(usize, &str)> = re_sec.captures_iter(&aram).map(|c| (c.get(0).unwrap().start(), c.get(1).unwrap().as_str())).collect();
    for (i, (start, rar)) in marks.iter().enumerate() {
        let end = marks.get(i + 1).map(|m| m.0).unwrap_or(aram.len());
        let rarity = match *rar {
            "银色" => "銀色",
            r => r,
        };
        for c in re_row.captures_iter(&aram[*start..end]) {
            let id: u32 = c[1].parse().unwrap_or(0);
            let e = map.entry(id).or_default();
            e.id = id;
            if e.name_cn.is_empty() {
                e.name_cn = unescape(&c[2]);
            }
            if e.winrate == 0.0 {
                e.winrate = c[3].parse().unwrap_or(0.0);
            }
            e.games = parse_count(&c[4]);
            e.games_text = c[4].trim().replace(' ', "");
            e.heroes = c[5].parse().unwrap_or(0);
            e.rarity = rarity.to_string();
        }
    }

    // 繁體名稱：本機客戶端（需客戶端開著），否則沿用舊快取
    let old_names: HashMap<u32, String> = old.augs.iter().map(|a| (a.id, a.name_tw.clone())).collect();
    let mut tw: HashMap<u32, String> = HashMap::new();
    if let Some(lock) = crate::find_lock() {
        if let Some(serde_json::Value::Array(a)) = crate::api_get(&lock, "/lol-game-data/assets/v1/cherry-augments.json") {
            for x in a {
                if let (Some(id), Some(n)) = (x.get("id").and_then(|v| v.as_u64()), x.get("nameTRA").and_then(|v| v.as_str())) {
                    tw.insert(id as u32, n.to_string());
                }
            }
        }
    }
    let mut augs: Vec<Aug> = map.into_values().collect();
    for a in augs.iter_mut() {
        a.name_tw = tw.get(&a.id).cloned().or_else(|| old_names.get(&a.id).cloned()).unwrap_or_default();
    }
    augs.sort_by(|a, b| b.winrate.partial_cmp(&a.winrate).unwrap_or(std::cmp::Ordering::Equal));

    let patch = Regex::new(r"Patch (\d+\.\d+)").unwrap().captures(&hex).map(|c| c[1].to_string()).unwrap_or_default();
    let date = Regex::new(r"数据日期[^0-9]{0,6}(\d{4}-\d{2}-\d{2})").unwrap().captures(&hex).map(|c| c[1].to_string()).unwrap_or_default();
    Ok(Cache { fetched_at: epoch(), patch, date, augs })
}

pub fn spawn_refresh(state: AugRef, egui: egui::Context, force: bool) {
    {
        let mut s = state.lock().unwrap();
        if s.loading {
            return;
        }
        if force && epoch().saturating_sub(s.cache.fetched_at) < MIN_MANUAL_GAP_SECS {
            s.status = "剛更新過，請稍後再試（最短間隔 10 分鐘，避免打擾來源網站）".into();
            return;
        }
        s.loading = true;
    }
    std::thread::spawn(move || {
        let old = state.lock().unwrap().cache.clone();
        let res = fetch_all(&old);
        let mut s = state.lock().unwrap();
        match res {
            Ok(c) => {
                if let Ok(txt) = serde_json::to_string(&c) {
                    let _ = std::fs::write(cache_path(), txt);
                }
                s.status = format!("已更新 {} 個海克斯", c.augs.len());
                s.cache = c;
            }
            Err(e) => s.status = format!("更新失敗：{}（使用舊資料）", e),
        }
        s.loading = false;
        egui.request_repaint();
    });
}

pub fn init(egui: &egui::Context) -> AugRef {
    let state: AugRef = Arc::new(Mutex::new(AugState::default()));
    let mut need = true;
    if let Some(c) = load_cache() {
        need = epoch().saturating_sub(c.fetched_at) > MAX_AGE_SECS;
        state.lock().unwrap().cache = c;
    }
    if need {
        spawn_refresh(state.clone(), egui.clone(), false);
    }
    state
}

#[derive(PartialEq, Clone, Copy)]
pub enum SortBy {
    Winrate,
    Score,
    Games,
}

pub struct AugUi {
    pub query: String,
    pub rarity: usize, // 0 全部 1 棱彩 2 金色 3 銀色
    pub sort: SortBy,
}

impl Default for AugUi {
    fn default() -> Self {
        Self { query: String::new(), rarity: 0, sort: SortBy::Winrate }
    }
}

pub fn show(ui: &mut egui::Ui, st: &AugRef, u: &mut AugUi) {
    let (cache, status, loading) = {
        let s = st.lock().unwrap();
        (s.cache.clone(), s.status.clone(), s.loading)
    };
    ui.horizontal(|ui| {
        ui.label("搜尋（繁／簡體名稱或編號）");
        ui.add(egui::TextEdit::singleline(&mut u.query).desired_width(220.0));
        egui::ComboBox::from_id_salt("rar").selected_text(["全部稀有度", "棱彩", "金色", "銀色"][u.rarity]).show_ui(ui, |ui| {
            for (i, n) in ["全部稀有度", "棱彩", "金色", "銀色"].iter().enumerate() {
                ui.selectable_value(&mut u.rarity, i, *n);
            }
        });
        egui::ComboBox::from_id_salt("sort")
            .selected_text(match u.sort {
                SortBy::Winrate => "依勝率",
                SortBy::Score => "依綜合評分",
                SortBy::Games => "依局數",
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut u.sort, SortBy::Winrate, "依勝率");
                ui.selectable_value(&mut u.sort, SortBy::Score, "依綜合評分");
                ui.selectable_value(&mut u.sort, SortBy::Games, "依局數");
            });
        if ui.add_enabled(!loading, egui::Button::new(if loading { "更新中…" } else { "立即更新" })).clicked() {
            spawn_refresh(st.clone(), ui.ctx().clone(), true);
        }
    });
    if !status.is_empty() {
        ui.small(status);
    }
    let q = u.query.trim().to_lowercase();
    let want = ["", "棱彩", "金色", "銀色"][u.rarity];
    let mut rows: Vec<&Aug> = cache
        .augs
        .iter()
        .filter(|a| want.is_empty() || a.rarity == want)
        .filter(|a| q.is_empty() || a.name_tw.to_lowercase().contains(&q) || a.name_cn.to_lowercase().contains(&q) || a.id.to_string() == q)
        .collect();
    rows.sort_by(|a, b| {
        let (x, y) = match u.sort {
            SortBy::Winrate => (a.winrate as f64, b.winrate as f64),
            SortBy::Score => (a.score as f64, b.score as f64),
            SortBy::Games => (a.games, b.games),
        };
        y.partial_cmp(&x).unwrap_or(std::cmp::Ordering::Equal)
    });
    ui.separator();
    let footer_h = 44.0;
    egui::ScrollArea::vertical().max_height(ui.available_height() - footer_h).auto_shrink([false, false]).show(ui, |ui| {
        egui::Grid::new("aug").striped(true).num_columns(8).spacing([14.0, 5.0]).show(ui, |ui| {
            for h in ["名稱（台服）", "簡體名稱", "稀有度", "勝率", "評分", "局數", "英雄數", "詳細"] {
                ui.strong(h);
            }
            ui.end_row();
            for a in rows {
                ui.label(if a.name_tw.is_empty() { "（客戶端未開，無繁體名）" } else { &a.name_tw });
                ui.label(&a.name_cn);
                ui.label(&a.rarity);
                ui.label(format!("{:.1}%", a.winrate));
                ui.label(if a.score > 0.0 { format!("{:.1}", a.score) } else { "-".into() });
                ui.label(&a.games_text);
                ui.label(if a.heroes > 0 { a.heroes.to_string() } else { "-".into() });
                if !a.slug.is_empty() {
                    ui.hyperlink_to("Hexdata", format!("https://hexdata.com.cn/augment/{}-{}", a.id, a.slug));
                } else {
                    ui.label("-");
                }
                ui.end_row();
            }
        });
    });
    ui.separator();
    let updated = if cache.fetched_at > 0 {
        chrono::DateTime::from_timestamp(cache.fetched_at as i64, 0)
            .map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_default()
    } else {
        "尚未取得".into()
    };
    ui.small(format!(
        "資料來源：Hexdata（hexdata.com.cn）、AramHex（aramhex.com）；英雄別數據 github.com/czgreat/aramhex-data（CC BY-NC 4.0）｜國服 Patch {}｜資料日期 {}｜本機更新 {}｜國服數據僅供參考，與台服不同",
        if cache.patch.is_empty() { "?" } else { &cache.patch },
        if cache.date.is_empty() { "?" } else { &cache.date },
        updated
    ));
}
