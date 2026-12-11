// 目前角色的海克斯勝率：局內 Live Client API 認出自己的英雄，勝率取自 AramHex 的公開資料倉庫
// github.com/czgreat/aramhex-data（CC BY-NC 4.0，該倉庫指定給程式讀取用）。整包每天最多更新一次，存在 hero_cache\。
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const MAX_AGE_SECS: u64 = 24 * 3600;
const REPO: &str = "https://raw.githubusercontent.com/czgreat/aramhex-data/main";
const RETRY: Duration = Duration::from_secs(60);

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct HeroAug {
    pub winrate: f32,
    pub games: u64,
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Hero {
    pub alias: String, // 例如 Yasuo
    pub name: String,  // 客戶端顯示的名稱
    pub augs: HashMap<u32, HeroAug>,
}

static CURRENT: Mutex<Option<Hero>> = Mutex::new(None);
static BUSY: AtomicBool = AtomicBool::new(false);
static FAILS: AtomicU32 = AtomicU32::new(0);
static LAST_TRY: Mutex<Option<Instant>> = Mutex::new(None);

fn epoch() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn current() -> Option<Hero> {
    CURRENT.lock().unwrap().clone()
}

// 離開遊戲時清掉，下一場重新認角色
pub fn reset() {
    *CURRENT.lock().unwrap() = None;
    *LAST_TRY.lock().unwrap() = None;
    FAILS.store(0, Ordering::Relaxed);
}

// 遊戲中反覆呼叫；還沒認到角色時每 5 秒試一次（抓網頁失敗則 60 秒後再試）
pub fn tick() {
    if CURRENT.lock().unwrap().is_some() || BUSY.load(Ordering::Relaxed) {
        return;
    }
    {
        let mut last = LAST_TRY.lock().unwrap();
        if last.map(|t| t.elapsed() < Duration::from_secs(5)).unwrap_or(false) {
            return;
        }
        *last = Some(Instant::now());
    }
    BUSY.store(true, Ordering::Relaxed);
    std::thread::spawn(|| {
        let found = detect();
        if found.is_none() && FAILS.fetch_add(1, Ordering::Relaxed) == 5 {
            // 只記有沒有回應，不寫玩家名稱
            crate::overlay::dlog(&format!("一直認不到角色：activeplayer {}、playerlist {}", live("activeplayer").is_some(), live("playerlist").is_some()));
        }
        if let Some((alias, name)) = found {
            match load(&alias, &name) {
                Ok(h) => {
                    crate::overlay::dlog(&format!("目前角色 {}（{}），{} 個海克斯有資料", h.name, h.alias, h.augs.len()));
                    *CURRENT.lock().unwrap() = Some(h);
                }
                Err(e) => {
                    crate::overlay::dlog(&format!("角色 {} 資料取得失敗：{}", alias, e));
                    *LAST_TRY.lock().unwrap() = Some(Instant::now() + RETRY);
                }
            }
        }
        BUSY.store(false, Ordering::Relaxed);
    });
}

fn live(path: &str) -> Option<serde_json::Value> {
    let r = crate::http().get(format!("https://127.0.0.1:2999/liveclientdata/{}", path)).send().ok()?;
    if !r.status().is_success() {
        return None;
    }
    r.json().ok()
}

fn detect() -> Option<(String, String)> {
    let me = live("activeplayer")?;
    let list = live("playerlist")?;
    let pick = |p: &serde_json::Value, k: &str| p.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let player = list.as_array()?.iter().find(|p| {
        ["riotId", "summonerName"].iter().any(|k| {
            let mine = pick(&me, k);
            !mine.is_empty() && pick(p, k) == mine
        })
    })?;
    let raw = pick(player, "rawChampionName");
    let alias = raw.rsplit('_').next().unwrap_or("").to_string();
    if alias.is_empty() || !alias.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    Some((alias, pick(player, "championName")))
}

// hero_augments.json：{英雄ID: {海克斯ID: {games, wins, win_rate, low_sample}}}；樣本少的不採用
fn parse(json: &str, hero_id: u32) -> HashMap<u32, HeroAug> {
    let all: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    let Some(rows) = all.get(hero_id.to_string()).and_then(|v| v.as_object()) else { return HashMap::new() };
    rows.iter()
        .filter(|(_, v)| v.get("low_sample").and_then(|x| x.as_bool()) != Some(true))
        .filter_map(|(k, v)| Some((k.parse().ok()?, HeroAug { winrate: (v.get("win_rate")?.as_f64()? * 100.0) as f32, games: v.get("games")?.as_u64()? })))
        .collect()
}

pub fn games_text(n: u64) -> String {
    if n >= 10_000 {
        format!("{:.1}萬", n as f64 / 10_000.0)
    } else {
        n.to_string()
    }
}

// 客戶端的英雄清單：alias（不分大小寫）→ (數字ID, 台服名稱)；清單存檔，客戶端查不到時用舊的
fn hero_id(alias: &str, dir: &std::path::Path) -> Option<(u32, String)> {
    let path = dir.join("champion-summary.json");
    let live = crate::find_lock().and_then(|l| crate::api_get(&l, "/lol-game-data/assets/v1/champion-summary.json"));
    let list = match live {
        Some(v) if v.is_array() => {
            let _ = std::fs::write(&path, v.to_string());
            v
        }
        _ => serde_json::from_str(&std::fs::read_to_string(&path).ok()?).ok()?,
    };
    list.as_array()?.iter().find_map(|c| {
        if !c.get("alias")?.as_str()?.eq_ignore_ascii_case(alias) {
            return None;
        }
        Some((c.get("id")?.as_u64()? as u32, c.get("name")?.as_str()?.to_string()))
    })
}

// 最新常規版本的 hero_augments.json；超過一天才重抓，抓不到就沿用舊檔
fn dataset(dir: &std::path::Path) -> Result<String, String> {
    let path = dir.join("hero_augments.json");
    let stamp = dir.join("checked_at.txt");
    let checked: u64 = std::fs::read_to_string(&stamp).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    let old = std::fs::read_to_string(&path).ok();
    if let Some(o) = &old {
        if epoch().saturating_sub(checked) < MAX_AGE_SECS {
            return Ok(o.clone());
        }
    }
    let fresh = (|| {
        let latest: serde_json::Value = serde_json::from_str(&crate::augments::web_get(&format!("{}/latest.json", REPO))?).map_err(|e| e.to_string())?;
        let sub = latest.get("path").and_then(|v| v.as_str()).ok_or("latest.json 沒有 path")?;
        crate::augments::web_get(&format!("{}/{}/hero_augments.json", REPO, sub))
    })();
    match fresh {
        Ok(t) => {
            let _ = std::fs::write(&path, &t);
            let _ = std::fs::write(&stamp, epoch().to_string());
            Ok(t)
        }
        Err(e) => old.ok_or(e),
    }
}

pub fn load(alias: &str, name: &str) -> Result<Hero, String> {
    let dir = crate::app_dir().join("hero_cache");
    let _ = std::fs::create_dir_all(&dir);
    let (id, client_name) = hero_id(alias, &dir).ok_or("查不到英雄編號（客戶端未開？）")?;
    let augs = parse(&dataset(&dir)?, id);
    if augs.is_empty() {
        return Err("資料裡沒有這個英雄".into());
    }
    let name = if name.is_empty() { client_name } else { name.to_string() };
    Ok(Hero { alias: alias.to_string(), name, augs })
}

#[derive(PartialEq, Debug, Clone, Copy)]
pub enum Rank {
    Best,
    Middle,
    Worst,
    NoData,
}

// 在這次三選一裡相對排序：最高綠、最低紅、其餘白；全部相同或只有一個有資料就不分
pub fn rank(rates: &[Option<f32>]) -> Vec<Rank> {
    let have: Vec<f32> = rates.iter().flatten().copied().collect();
    let max = have.iter().copied().fold(f32::MIN, f32::max);
    let min = have.iter().copied().fold(f32::MAX, f32::min);
    rates
        .iter()
        .map(|r| match r {
            None => Rank::NoData,
            Some(_) if have.len() < 2 || max == min => Rank::Middle,
            Some(v) if *v == max => Rank::Best,
            Some(v) if *v == min => Rank::Worst,
            Some(_) => Rank::Middle,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_relative() {
        use Rank::*;
        assert_eq!(rank(&[Some(55.0), Some(50.0), Some(52.0)]), vec![Best, Worst, Middle]);
        assert_eq!(rank(&[Some(50.0), None, Some(52.0)]), vec![Worst, NoData, Best]);
        assert_eq!(rank(&[Some(50.0), Some(50.0)]), vec![Middle, Middle]);
        assert_eq!(rank(&[None, Some(50.0)]), vec![NoData, Middle]);
    }

    #[test]
    fn parses_hero_rows() {
        let j = r#"{"157":{"1325":{"games":1,"wins":1,"win_rate":1.0,"low_sample":true},"3048":{"games":393000,"wins":280000,"win_rate":0.714,"low_sample":false}}}"#;
        let m = parse(j, 157);
        assert_eq!(m.len(), 1);
        assert!((m[&3048].winrate - 71.4).abs() < 0.01);
        assert_eq!(games_text(m[&3048].games), "39.3萬");
        assert!(parse(j, 1).is_empty());
    }
}
