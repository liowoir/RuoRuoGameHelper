// 若若通用遊戲助手：滑鼠暴衝過濾、遊戲中鎖定滑鼠、LOL 客戶端通知（邀請記錄）
#![windows_subsystem = "windows"]

mod admin;
mod autopot;
mod mouse;
mod overlay;
mod procs;
mod takeover;
mod update;

use base64::Engine;
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tungstenite::{client_tls_with_config, Connector, Message};

// ---------- 設定 ----------
#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
struct Config {
    webhook_url: String,
    send_discord: bool,
    write_csv: bool,
    send_party: bool,
    send_friend: bool,
    send_cancel: bool,
    log_members: bool,
    send_members: bool,
    log_chat: bool,
    send_chat: bool,
    log_dm: bool,
    autostart: bool,
    guard_on: bool,
    clip_on: bool,
    max_jump: i64,
    clip_games: Vec<String>,
    // 以系統管理員權限啟動（讓管理員視窗在最前面時，解鎖快捷鍵與 Win 鍵也有效）
    run_as_admin: bool,
    // 只鎖畫面區（不含選單、工具列）的程式，目前只有 vmconnect.exe 支援；預設不開
    inner_area_games: Vec<String>,
    // 鎖定中的解鎖方式：快捷鍵、Win 鍵
    unlock_hk_on: bool,
    unlock_hotkeys: Vec<String>,
    unlock_win_on: bool,
    // 套用範圍：false = 整個電腦，true = 僅限清單中的程式
    guard_list_only: bool,
    chatter_on: bool,
    chatter_btn_on: [bool; 5],
    chatter_btn_ms: [u32; 5],
    chatter_list_only: bool,
    auto_update: bool,
    debug_log: bool,
    // 自動喝水輔助：總開關與各程式的設定
    pot_on: bool,
    pots: Vec<autopot::PotProfile>,
    // 好友動態通知：指定好友上線（開著英雄聯盟）、進組隊房間、列隊、遊戲中
    watch_on: bool,
    watch_friends: Vec<String>,
    watch_online: bool,
    watch_lobby: bool,
    watch_queue: bool,
    watch_game: bool,
    watch_end: bool,
    watch_gap_s: u32,
    send_watch: bool,
    // 要通知哪些 Riot 遊戲（league_of_legends / valorant / bacon）
    watch_games: Vec<String>,
    // POE 輔助的置頂小視窗
    pot_overlay: bool,
    overlay_alpha: u32,
    overlay_bg: u32,
    overlay_bg_none: bool,
    overlay_through: bool,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            webhook_url: String::new(),
            send_discord: true,
            write_csv: true,
            send_party: true,
            send_friend: true,
            send_cancel: false,
            log_members: true,
            send_members: true,
            log_chat: true,
            send_chat: false,
            log_dm: false,
            autostart: true,
            guard_on: true,
            clip_on: true,
            max_jump: 300,
            clip_games: vec!["League of Legends.exe".into()],
            run_as_admin: false,
            inner_area_games: Vec::new(),
            unlock_hk_on: true,
            unlock_hotkeys: vec!["Ctrl+Alt+Q".into()],
            unlock_win_on: true,
            guard_list_only: false,
            chatter_on: true,
            chatter_btn_on: [false, false, true, false, false],
            chatter_btn_ms: [50; 5],
            chatter_list_only: false,
            auto_update: true,
            debug_log: false,
            pot_on: true,
            pots: Vec::new(),
            watch_on: false,
            watch_friends: Vec::new(),
            watch_online: true,
            watch_lobby: true,
            watch_queue: true,
            watch_game: true,
            watch_end: true,
            watch_gap_s: 60,
            send_watch: true,
            watch_games: vec!["league_of_legends".into()],
            pot_overlay: true,
            overlay_alpha: 225,
            overlay_bg: 0x1C1C22,
            overlay_bg_none: false,
            overlay_through: true,
        }
    }
}

fn app_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}
fn config_path() -> PathBuf {
    app_dir().join("config.json")
}
fn load_config() -> Config {
    let mut c: Config = std::fs::read_to_string(config_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    // 拾取間隔預設值由 150 改成 200 毫秒：還停在舊預設值的設定檔一起換新
    for p in &mut c.pots {
        if p.pick_interval_ms == 150 {
            p.pick_interval_ms = 200;
        }
    }
    c
}
fn save_config(c: &Config) {
    if let Ok(s) = serde_json::to_string_pretty(c) {
        let _ = std::fs::write(config_path(), s);
    }
}

// 除錯資料（原始事件）預設不寫入
pub static DEBUG_LOG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// ---------- 共用狀態 ----------
#[derive(Clone, Default)]
struct Record {
    time: String,
    kind: String,  // 組隊邀請 / 好友邀請 / 房間成員 / 聊天
    event: String, // Create / Update / Delete / 加入 / 離開 / 既有
    who: String,
    state: String,
    mode: String,
    id: String,
    text: String, // 聊天內容
}

#[derive(Default)]
struct Shared {
    status: String,
    records: Vec<Record>,
    discord_msg: String,
    friends: Vec<(String, String)>, // 客戶端好友清單：(名稱, 目前狀態)
}

type SharedRef = Arc<Mutex<Shared>>;
type ConfigRef = Arc<Mutex<Config>>;

fn now() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

fn http() -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder()
        .danger_accept_invalid_certs(true)
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap()
}

// ---------- Discord ----------
fn send_discord(url: &str, r: &Record) -> Result<(), String> {
    let color = match r.kind.as_str() {
        "組隊邀請" => 0x5865F2,
        "房間成員" => 0xFEE75C,
        "聊天" => 0x99AAB5,
        "好友狀態" => 0xEB459E,
        _ => 0x57F287,
    };
    let dash = |s: &str| if s.is_empty() { "-".to_string() } else { s.to_string() };
    let (title, who_label) = match r.kind.as_str() {
        "房間成員" => (if r.event == "joined_room" { "有人加入房間".to_string() } else { "有人離開房間".to_string() }, "成員"),
        "聊天" => (format!("聊天 · {}", dash(&r.mode)), "發話者"),
        "好友狀態" => (r.event.clone(), "好友"),
        _ if r.event == "Delete" => (format!("{}（已取消／過期／處理）", r.kind), "邀請者"),
        _ => (format!("收到{}", r.kind), "邀請者"),
    };
    let mut fields = vec![
        serde_json::json!({"name": who_label, "value": if r.who.is_empty() { "（未知）".to_string() } else { r.who.clone() }, "inline": false}),
        serde_json::json!({"name": "時間", "value": r.time, "inline": false}),
    ];
    if r.kind != "聊天" {
        // 模式與狀態同一行
        let parts: Vec<&str> = [r.mode.as_str(), r.state.as_str()].into_iter().filter(|x| !x.is_empty()).collect();
        if !parts.is_empty() {
            fields.push(serde_json::json!({"name": "模式／狀態", "value": parts.join("　·　"), "inline": false}));
        }
    }
    let mut embed = serde_json::json!({"title": title, "color": color, "fields": fields});
    if !r.text.is_empty() {
        embed["description"] = serde_json::Value::String(r.text.chars().take(1800).collect());
    }
    let body = serde_json::json!({"username": "若若通用遊戲助手", "embeds": [embed]});
    let resp = http().post(url).json(&body).send().map_err(|e| e.to_string())?;
    if resp.status().is_success() {
        Ok(())
    } else {
        Err(format!("HTTP {}", resp.status()))
    }
}

fn append_csv(r: &Record) {
    let path = app_dir().join("invites.csv");
    let new = !path.exists();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        if new {
            let _ = f.write_all(&[0xEF, 0xBB, 0xBF]);
            let _ = writeln!(f, "本機時間,類型,事件,對象,狀態,模式,ID,內容");
        }
        let q = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
        let _ = writeln!(
            f,
            "{},{},{},{},{},{},{},{}",
            q(&r.time), q(&r.kind), q(&r.event), q(&r.who), q(&r.state), q(&r.mode), q(&r.id), q(&r.text)
        );
    }
}

// ---------- LCU ----------
struct Lock {
    port: u16,
    pw: String,
}

fn find_lock() -> Option<Lock> {
    // 安裝位置從 Riot 自己的設定檔讀，不掃描程式（原因見 procs.rs）
    let mut dirs: Vec<PathBuf> = Vec::new();
    let data = std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into());
    let yaml = PathBuf::from(data).join(r"Riot Games\Metadata\league_of_legends.live\league_of_legends.live.product_settings.yaml");
    if let Some(d) = std::fs::read_to_string(yaml).ok().and_then(|s| install_path(&s)) {
        dirs.push(d);
    }
    for d in b'C'..=b'Z' {
        dirs.push(PathBuf::from(format!("{}:\\Riot Games\\League of Legends", d as char)));
    }
    for d in dirs {
        if let Ok(s) = std::fs::read_to_string(d.join("lockfile")) {
            let parts: Vec<&str> = s.trim().split(':').collect();
            if parts.len() >= 5 {
                if let Ok(port) = parts[2].parse() {
                    return Some(Lock { port, pw: parts[3].to_string() });
                }
            }
        }
    }
    None
}

fn install_path(yaml: &str) -> Option<PathBuf> {
    let v = yaml.lines().find_map(|l| l.trim().strip_prefix("product_install_full_path:"))?;
    let v = v.trim().trim_matches(['"', '\'']);
    if v.is_empty() { None } else { Some(PathBuf::from(v)) }
}

fn api_get(lock: &Lock, path: &str) -> Option<serde_json::Value> {
    let r = http()
        .get(format!("https://127.0.0.1:{}{}", lock.port, path))
        .basic_auth("riot", Some(&lock.pw))
        .send()
        .ok()?;
    if r.status().is_success() { r.json().ok() } else { None }
}

fn s(v: &serde_json::Value, k: &str) -> String {
    match v.get(k) {
        Some(serde_json::Value::String(x)) => x.clone(),
        Some(serde_json::Value::Null) | None => String::new(),
        Some(x) => x.to_string(),
    }
}

fn resolve_name(lock: &Lock, sid: &str, cache: &mut std::collections::HashMap<String, String>) -> String {
    if sid.is_empty() {
        return String::new();
    }
    if let Some(n) = cache.get(sid) {
        return n.clone();
    }
    let mut name = String::new();
    if let Some(d) = api_get(lock, &format!("/lol-summoner/v1/summoners/{}", sid)) {
        let (g, t) = (s(&d, "gameName"), s(&d, "tagLine"));
        name = if !g.is_empty() && !t.is_empty() { format!("{}#{}", g, t) } else { s(&d, "displayName") };
    }
    if !name.is_empty() {
        cache.insert(sid.to_string(), name.clone());
    }
    name
}

// 全域：房間成員進出的暫存區（用來判斷「一秒內多人進出＝已在房間內」）
struct Pending {
    events: Vec<(Instant, Record)>,
    times: Vec<Instant>,
}
static PENDING: Mutex<Pending> = Mutex::new(Pending { events: Vec::new(), times: Vec::new() });

fn push_member_event(rec: Record) {
    let mut p = PENDING.lock().unwrap();
    let t = Instant::now();
    p.times.push(t);
    p.events.push((t, rec));
}

fn spawn_flusher(shared: SharedRef, cfg: ConfigRef, egui: egui::Context) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(150));
        let mut ready: Vec<Record> = Vec::new();
        {
            let mut p = PENDING.lock().unwrap();
            let now = Instant::now();
            let one = Duration::from_secs(1);
            let times = p.times.clone();
            let mut keep = Vec::new();
            let drained: Vec<(Instant, Record)> = p.events.drain(..).collect();
            for (t, r) in drained {
                if now.duration_since(t) < one {
                    keep.push((t, r));
                    continue;
                }
                let n = times.iter().filter(|x| if **x > t { **x - t <= one } else { t - **x <= one }).count();
                if n < 2 {
                    ready.push(r);
                }
            }
            p.events = keep;
            p.times.retain(|x| now.duration_since(*x) < Duration::from_secs(4));
        }
        for r in ready {
            emit_record(&shared, &cfg, &egui, r);
        }
    });
}

fn emit_record(shared: &SharedRef, cfgr: &ConfigRef, egui: &egui::Context, rec: Record) {
    let cfg = cfgr.lock().unwrap().clone();
    if cfg.write_csv {
        append_csv(&rec);
    }
    {
        let mut sh = shared.lock().unwrap();
        sh.records.insert(0, rec.clone());
        sh.records.truncate(500);
    }
    egui.request_repaint();
    let wanted = match rec.kind.as_str() {
        "組隊邀請" => cfg.send_party,
        "房間成員" => cfg.send_members,
        "聊天" => cfg.send_chat,
        "好友狀態" => cfg.send_watch,
        _ => cfg.send_friend,
    } && (rec.event != "Delete" || cfg.send_cancel)
        && rec.event != "既有(啟動時)";
    if cfg.send_discord && wanted && cfg.webhook_url.starts_with("https://") {
        let (url, shared, egui) = (cfg.webhook_url.clone(), shared.clone(), egui.clone());
        std::thread::spawn(move || {
            let msg = match send_discord(&url, &rec) {
                Ok(_) => format!("Discord 已推送（{}）", rec.time),
                Err(e) => format!("Discord 推送失敗：{}", e),
            };
            shared.lock().unwrap().discord_msg = msg;
            egui.request_repaint();
        });
    }
}

fn quiet_phase(p: &str) -> bool {
    matches!(p, "GameStart" | "InProgress" | "Reconnect" | "WaitingForStats" | "PreEndOfGame" | "EndOfGame")
}

struct Ctx {
    lock: Lock,
    shared: SharedRef,
    cfg: ConfigRef,
    egui: egui::Context,
    seen: std::collections::HashSet<String>,
    names: std::collections::HashMap<String, String>,
    members: std::collections::HashMap<String, String>, // puuid -> 名稱
    self_puuid: String,
    self_sid: String,
    conv_type: std::collections::HashMap<String, String>,
    phase: String,
    chat_buf: Vec<String>, // 遊戲中聊天，遊戲結束後彙整
    friend_state: std::collections::HashMap<String, u8>,
    friend_init: bool,
    unknown_status: std::collections::HashSet<String>,
}

fn conn_log(msg: &str) {
    // 連線狀態記錄；連續相同訊息只寫一次，避免客戶端沒開時洗版
    static LAST: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
    let mut last = LAST.lock().unwrap();
    if *last == msg {
        return;
    }
    *last = msg.to_string();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(app_dir().join("connection.log")) {
        let _ = writeln!(f, "{}  {}", now(), msg);
    }
}

fn raw_log(uri: &str, etype: &str, data: &serde_json::Value) {
    if !DEBUG_LOG.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(app_dir().join("raw_events.jsonl")) {
        let _ = writeln!(f, "{}", serde_json::json!({"t": now(), "uri": uri, "type": etype, "data": data}));
    }
}

fn member_name(m: &serde_json::Value) -> String {
    let (g, t) = (s(m, "gameName"), s(m, "tagLine"));
    if !g.is_empty() && !t.is_empty() {
        format!("{}#{}", g, t)
    } else if !s(m, "summonerName").is_empty() {
        s(m, "summonerName")
    } else {
        g
    }
}

impl Ctx {
    fn lobby_update(&mut self, data: &serde_json::Value, silent: bool) {
        let mut now_members = std::collections::HashMap::new();
        if let Some(serde_json::Value::Array(a)) = data.get("members") {
            for m in a {
                let puuid = s(m, "puuid");
                if puuid.is_empty() {
                    continue;
                }
                let mut name = member_name(m);
                if name.is_empty() {
                    name = resolve_name(&self.lock, &s(m, "summonerId"), &mut self.names);
                }
                now_members.insert(puuid, name);
            }
        }
        let joined: Vec<(String, String)> = now_members.iter().filter(|(k, _)| !self.members.contains_key(*k)).map(|(k, v)| (k.clone(), v.clone())).collect();
        let left: Vec<(String, String)> = self.members.iter().filter(|(k, _)| !now_members.contains_key(*k)).map(|(k, v)| (k.clone(), v.clone())).collect();
        // 自己剛進房（或第一次看到房間）：房裡原本的人視為「已在房間內」，不記錄
        let me = self.self_puuid.clone();
        let self_just_joined = me.is_empty() || !self.members.contains_key(&me);
        self.members = now_members;
        if silent || self_just_joined || quiet_phase(&self.phase) || self.phase == "ChampSelect" {
            return;
        }
        for (p, n) in joined {
            if p != me {
                push_member_event(Record { time: now(), kind: "房間成員".into(), event: "joined_room".into(), who: n, id: p, ..Default::default() });
            }
        }
        for (p, n) in left {
            if p != me {
                push_member_event(Record { time: now(), kind: "房間成員".into(), event: "left_room".into(), who: n, id: p, ..Default::default() });
            }
        }
    }

    fn chat_message(&mut self, uri: &str, data: &serde_json::Value) {
        // /lol-chat/v1/conversations/{convId}/messages/{msgId}
        let rest = uri.trim_start_matches("/lol-chat/v1/conversations/");
        let conv = rest.split('/').next().unwrap_or("").to_string();
        if conv.is_empty() || !data.is_object() {
            return;
        }
        if data.get("isHistorical").and_then(|v| v.as_bool()).unwrap_or(false) {
            return;
        }
        let body = s(data, "body");
        let mtype = s(data, "type");
        // 系統訊息（加入/退出聊天室等）與慶祝訊息不記錄
        if body.is_empty() || mtype == "celebration" || mtype == "system" || s(data, "fromSummonerId").is_empty() && s(data, "fromId").is_empty() {
            return;
        }
        let key = format!("chat-{}-{}", conv, s(data, "id"));
        if !self.seen.insert(key) {
            return;
        }
        let ctype = match self.conv_type.get(&conv) {
            Some(t) => t.clone(),
            None => {
                let t = api_get(&self.lock, &format!("/lol-chat/v1/conversations/{}", conv)).map(|c| s(&c, "type")).unwrap_or_default();
                self.conv_type.insert(conv.clone(), t.clone());
                t
            }
        };
        let cfg = self.cfg.lock().unwrap().clone();
        if !cfg.log_chat || (ctype == "chat" && !cfg.log_dm) || ctype == "postGame" {
            return;
        }
        let sid = s(data, "fromSummonerId");
        if !sid.is_empty() && sid == self.self_sid {
            return; // 自己的訊息不記錄
        }
        if quiet_phase(&self.phase) && self.phase != "InProgress" {
            return; // 結算階段不記錄
        }
        let mut who = if sid.is_empty() { s(data, "fromId") } else { resolve_name(&self.lock, &sid, &mut self.names) };
        if sid.is_empty() || who.is_empty() || body == "joined_room" || body == "left_room" {
            return; // 系統訊息（無發話召喚師）不記錄
        }
        if self.phase == "InProgress" {
            self.chat_buf.push(format!("[{}] {}: {}", chrono::Local::now().format("%H:%M:%S"), who, body));
            return;
        }
        let label = match ctype.as_str() {
            "championSelect" => "選角聊天",
            "postGame" => "賽後聊天",
            "customGame" => "房間聊天",
            "chat" => "私訊/房間",
            "" => "未知",
            o => o,
        };
        self.emit(Record { time: now(), kind: "聊天".into(), event: label.into(), who, mode: label.into(), id: s(data, "id"), text: body, ..Default::default() });
    }

    fn emit(&mut self, rec: Record) {
        emit_record(&self.shared, &self.cfg, &self.egui, rec);
    }

    fn handle(&mut self, uri: &str, etype: &str, data: &serde_json::Value, snapshot: bool) {
        // 客戶端常以「整份清單（陣列）」推送邀請，逐筆拆開處理
        if let serde_json::Value::Array(items) = data {
            if uri == "/lol-lobby/v2/received-invitations" || uri == "/lol-chat/v1/friend-requests" {
                for d in items {
                    self.handle(uri, etype, d, snapshot);
                }
                return;
            }
        }
        let ev = if snapshot { "既有(啟動時)".to_string() } else { etype.to_string() };
        if uri == "/lol-gameflow/v1/gameflow-phase" {
            let newp = data.as_str().unwrap_or("").to_string();
            let old = std::mem::replace(&mut self.phase, newp.clone());
            if old == "InProgress" && newp != "InProgress" && !self.chat_buf.is_empty() {
                let lines = std::mem::take(&mut self.chat_buf);
                self.emit(Record { time: now(), kind: "聊天".into(), event: "遊戲中聊天彙整".into(), who: format!("共 {} 則", lines.len()), mode: "遊戲中聊天彙整".into(), text: lines.join("\n"), ..Default::default() });
            }
            if newp == "InProgress" {
                self.chat_buf.clear();
            }
        } else if uri == "/lol-lobby/v2/lobby" {
            if !self.cfg.lock().unwrap().log_members {
                return;
            }
            if etype == "Delete" || !data.is_object() {
                self.members.clear();
            } else {
                self.lobby_update(data, snapshot);
            }
        } else if uri.starts_with("/lol-chat/v1/conversations/") && uri.contains("/messages") {
            self.chat_message(uri, data);
        } else if uri.starts_with("/lol-lobby/v2/received-invitations") {
            if !data.is_object() {
                if etype == "Delete" {
                    let id = uri.rsplit('/').next().unwrap_or("").to_string();
                    let key = format!("party-del-{}", id);
                    if self.seen.insert(key) {
                        self.emit(Record { time: now(), kind: "組隊邀請".into(), event: "Delete".into(), who: String::new(), state: "已移除".into(), mode: String::new(), id, ..Default::default() });
                    }
                }
                return;
            }
            let id = s(data, "invitationId");
            let state = s(data, "state");
            if !self.seen.insert(format!("party-{}-{}", id, state)) {
                return;
            }
            let sid = s(data, "fromSummonerId");
            let mut who = s(data, "fromSummonerName");
            if who.is_empty() {
                who = resolve_name(&self.lock, &sid, &mut self.names);
            }
            let mode = data
                .get("gameConfig")
                .map(|c| {
                    let m = s(c, "gameMode");
                    if m.is_empty() { s(c, "queueId") } else { m }
                })
                .unwrap_or_default();
            self.emit(Record { time: now(), kind: "組隊邀請".into(), event: ev, who, state, mode, id, ..Default::default() });
        } else if uri.starts_with("/lol-chat/v1/friend-requests") {
            if !data.is_object() {
                return;
            }
            let dir = s(data, "direction");
            if !dir.is_empty() && dir != "in" {
                return;
            }
            let id = s(data, "id");
            let key = format!("friend-{}-{}", id, s(data, "name"));
            if !self.seen.insert(key) {
                return;
            }
            let (mut who, tag) = (s(data, "gameName"), s(data, "gameTag"));
            if who.is_empty() {
                who = s(data, "name");
            }
            if !tag.is_empty() {
                who = format!("{}#{}", who, tag);
            }
            self.emit(Record { time: now(), kind: "好友邀請".into(), event: ev, who, state: "待處理".into(), mode: String::new(), id, ..Default::default() });
        }
    }

    // 好友動態（備援）：Riot Client 的資料讀不到時，改用 LOL 客戶端的好友清單
    fn friend_poll(&mut self) {
        if RIOT_OK.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let Some(serde_json::Value::Array(list)) = api_get(&self.lock, "/lol-chat/v1/friends") else { return };
        let mut items: Vec<(String, String, u8)> = Vec::new();
        for f in &list {
            let (g, t) = (s(f, "gameName"), s(f, "gameTag"));
            let name = if !g.is_empty() && !t.is_empty() { format!("{}#{}", g, t) } else if !g.is_empty() { g } else { s(f, "name") };
            if name.is_empty() {
                continue;
            }
            let avail = s(f, "availability");
            let gs = f.get("lol").map(|l| s(l, "gameStatus")).unwrap_or_default();
            let in_lol = s(f, "product") == "league_of_legends" && avail != "offline" && avail != "mobile" && !avail.is_empty();
            let cat = if in_lol { lol_cat(&gs, &mut self.unknown_status) } else { 0 };
            items.push(("league_of_legends".to_string(), name, cat));
        }
        let shown = items.iter().map(|(_, n, c)| (n.clone(), CAT_LABELS[*c as usize].to_string())).collect();
        watch_apply(&self.shared, &self.cfg, &self.egui, &items, shown);
    }

    fn snapshot(&mut self) {
        if let Some(me) = api_get(&self.lock, "/lol-summoner/v1/current-summoner") {
            self.self_puuid = s(&me, "puuid");
            self.self_sid = s(&me, "summonerId");
        }
        if let Some(serde_json::Value::String(ph)) = api_get(&self.lock, "/lol-gameflow/v1/gameflow-phase") {
            self.phase = ph;
        }
        if let Some(lobby) = api_get(&self.lock, "/lol-lobby/v2/lobby") {
            if lobby.is_object() {
                self.lobby_update(&lobby, true);
            }
        }
        let inv = api_get(&self.lock, "/lol-lobby/v2/received-invitations");
        if let Some(serde_json::Value::Array(a)) = inv {
            for d in a {
                self.handle("/lol-lobby/v2/received-invitations", "Create", &d, true);
            }
        }
        let fr = api_get(&self.lock, "/lol-chat/v1/friend-requests");
        if let Some(serde_json::Value::Array(a)) = fr {
            for d in a {
                self.handle("/lol-chat/v1/friend-requests", "Create", &d, true);
            }
        }
    }
}

// ---------- 好友動態（Riot Client 與 LOL 客戶端共用） ----------
const CAT_LABELS: [&str; 6] = ["離線", "在線", "組隊房間", "列隊等待中", "選角", "遊戲中"];
static RIOT_OK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static LAST_NOTE: Mutex<Option<std::collections::HashMap<String, std::time::Instant>>> = Mutex::new(None);
static WATCH: Mutex<Option<(std::collections::HashMap<String, u8>, bool)>> = Mutex::new(None);

fn game_label(g: &str) -> &str {
    match g {
        "league_of_legends" => "英雄聯盟",
        "valorant" => "特戰英豪",
        "bacon" => "符文戰爭",
        x => x,
    }
}

// LOL 的 gameStatus 對應到狀態（0 離線、1 在線、2 組隊房間、3 列隊、4 選角、5 遊戲中）
fn lol_cat(gs: &str, unknown: &mut std::collections::HashSet<String>) -> u8 {
    match gs {
        "" | "outOfGame" => 1,
        "inQueue" => 3,
        "championSelect" => 4,
        "inGame" | "spectating" => 5,
        x if x.starts_with("hosting") || x == "inTeamBuilder" || x == "teamSelect" => 2,
        x => {
            if unknown.insert(x.to_string()) {
                conn_log(&format!("好友出現沒看過的 gameStatus：{}（先當作在線）", x));
            }
            1
        }
    }
}

// Riot Client 的 private 欄位：Base64 的 JSON（LOL 的是「字串裡面再包一層 JSON」）
fn decode_private(p: &str) -> serde_json::Value {
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(p.trim()) else { return serde_json::Value::Null };
    let Ok(mut v) = serde_json::from_slice::<serde_json::Value>(&bytes) else { return serde_json::Value::Null };
    for _ in 0..2 {
        if let serde_json::Value::String(t) = &v {
            match serde_json::from_str(t) {
                Ok(n) => v = n,
                Err(_) => break,
            }
        }
    }
    v
}

fn presence_cat(p: &serde_json::Value, unknown: &mut std::collections::HashSet<String>) -> Option<(String, u8)> {
    let game = s(p, "product");
    if !matches!(game.as_str(), "league_of_legends" | "valorant" | "bacon") {
        return None;
    }
    let st = s(p, "state");
    if !matches!(st.as_str(), "chat" | "away" | "dnd") {
        return Some((game, 0));
    }
    let priv_ = decode_private(&s(p, "private"));
    let cat = match game.as_str() {
        "league_of_legends" => lol_cat(&s(&priv_, "gameStatus"), unknown),
        "valorant" => match s(&priv_, "sessionLoopState").as_str() {
            "INGAME" => 5,
            "PREGAME" => 4,
            _ => {
                if s(&priv_, "partyState") == "MATCHMAKING" {
                    3
                } else if s(&priv_, "partySize").parse::<u32>().unwrap_or(1) >= 2 {
                    2
                } else {
                    1
                }
            }
        },
        _ => 1,
    };
    Some((game, cat))
}

// 比對狀態變化，指定好友符合條件就送出通知
fn watch_apply(shared: &SharedRef, cfgr: &ConfigRef, egui: &egui::Context, items: &[(String, String, u8)], shown: Vec<(String, String)>) {
    let cfg = cfgr.lock().unwrap().clone();
    let watch: Vec<String> = cfg.watch_friends.iter().map(|x| x.trim().to_lowercase()).collect();
    let mut recs: Vec<Record> = Vec::new();
    {
        let mut g = WATCH.lock().unwrap();
        let (map, init) = g.get_or_insert_with(Default::default);
        let mut now_keys = std::collections::HashSet::new();
        for (game, name, cat) in items {
            let lname = name.to_lowercase();
            let key = format!("{}|{}", game, lname);
            now_keys.insert(key.clone());
            let old = map.insert(key, *cat).unwrap_or(0);
            if !*init || !cfg.watch_on || *cat == old || !watch.contains(&lname) || !cfg.watch_games.iter().any(|x| x == game) {
                continue;
            }
            // 結束遊戲：從選角／遊戲中回到別的狀態（含離線）
            let ended = (old == 4 || old == 5) && *cat < 4;
            if ended && cfg.watch_end {
                let text = format!("{}：{}", game_label(game), if *cat == 0 { "結束遊戲並離線" } else { "結束遊戲" });
                recs.push(Record { time: now(), kind: "好友狀態".into(), event: text, who: name.clone(), mode: CAT_LABELS[*cat as usize].into(), ..Default::default() });
                continue;
            }
            let specific = match cat {
                2 => cfg.watch_lobby,
                3 => cfg.watch_queue,
                4 | 5 => cfg.watch_game,
                _ => false,
            };
            let act = match cat {
                2 => "進入組隊房間",
                3 => "開始列隊等待",
                4 => "進入選角",
                _ => "開始遊戲",
            };
            let text = if *cat >= 2 && specific {
                format!("{}：{}{}", game_label(game), if old == 0 { "上線並" } else { "" }, act)
            } else if old == 0 && *cat > 0 && cfg.watch_online {
                format!("{}：上線", game_label(game))
            } else {
                continue;
            };
            recs.push(Record { time: now(), kind: "好友狀態".into(), event: text, who: name.clone(), mode: CAT_LABELS[*cat as usize].into(), ..Default::default() });
        }
        // 同一個好友在間隔秒數內不重複通知
        let gap = Duration::from_secs(cfg.watch_gap_s as u64);
        let mut ln = LAST_NOTE.lock().unwrap();
        let ln = ln.get_or_insert_with(Default::default);
        recs.retain(|r| {
            let k = r.who.to_lowercase();
            if ln.get(&k).map(|t| t.elapsed() < gap).unwrap_or(false) {
                return false;
            }
            ln.insert(k, std::time::Instant::now());
            true
        });
        for (k, v) in map.iter_mut() {
            if !now_keys.contains(k) {
                *v = 0; // 這次沒出現在清單裡＝已離線
            }
        }
        *init = true;
    }
    let mut shown = shown;
    shown.sort();
    shared.lock().unwrap().friends = shown;
    for r in recs {
        emit_record(shared, cfgr, egui, r);
    }
}

fn riot_lock() -> Option<Lock> {
    let p = PathBuf::from(std::env::var("LOCALAPPDATA").ok()?).join("Riot Games").join("Riot Client").join("Config").join("lockfile");
    let t = std::fs::read_to_string(p).ok()?;
    let parts: Vec<&str> = t.trim().split(':').collect();
    if parts.len() < 5 {
        return None;
    }
    Some(Lock { port: parts[2].parse().ok()?, pw: parts[3].to_string() })
}

// 讀 Riot Client 的好友與動態（只讀本機檔案與本機連線，不碰任何遊戲程式）
fn riot_worker(shared: SharedRef, cfg: ConfigRef, egui: egui::Context) {
    use std::sync::atomic::Ordering::Relaxed;
    let mut unknown = std::collections::HashSet::new();
    loop {
        std::thread::sleep(Duration::from_secs(4));
        let Some(lock) = riot_lock() else {
            RIOT_OK.store(false, Relaxed);
            continue;
        };
        let pres = api_get(&lock, "/chat/v4/presences");
        let Some(serde_json::Value::Array(pres)) = pres.as_ref().and_then(|v| v.get("presences")).cloned() else {
            if RIOT_OK.swap(false, Relaxed) {
                conn_log("Riot Client 好友資料讀取失敗，改用 LOL 客戶端");
            }
            continue;
        };
        if !RIOT_OK.swap(true, Relaxed) {
            conn_log("Riot Client 好友資料連線成功");
        }
        let name_of = |f: &serde_json::Value| {
            let (g, t) = (s(f, "game_name"), s(f, "game_tag"));
            if !g.is_empty() && !t.is_empty() { format!("{}#{}", g, t) } else { s(f, "name") }
        };
        let mut items: Vec<(String, String, u8)> = Vec::new();
        let mut desc: std::collections::BTreeMap<String, Vec<String>> = Default::default();
        for f in api_get(&lock, "/chat/v4/friends").as_ref().and_then(|v| v.get("friends")).and_then(|v| v.as_array()).cloned().unwrap_or_default() {
            let n = name_of(&f);
            if !n.is_empty() {
                desc.entry(n).or_default();
            }
        }
        for p in &pres {
            let n = name_of(p);
            if n.is_empty() {
                continue;
            }
            if let Some((game, cat)) = presence_cat(p, &mut unknown) {
                if cat > 0 {
                    desc.entry(n.clone()).or_default().push(format!("{}：{}", game_label(&game), CAT_LABELS[cat as usize]));
                }
                items.push((game, n, cat));
            }
        }
        let shown = desc.into_iter().map(|(n, v)| (n, if v.is_empty() { "離線／未在玩".to_string() } else { v.join("、") })).collect();
        watch_apply(&shared, &cfg, &egui, &items, shown);
    }
}

fn set_status(shared: &SharedRef, egui: &egui::Context, msg: &str) {
    shared.lock().unwrap().status = msg.to_string();
    egui.request_repaint();
}

fn connect_ws(lock: &Lock) -> Result<tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<std::net::TcpStream>>, String> {
    use tungstenite::client::IntoClientRequest;
    let stream = std::net::TcpStream::connect(("127.0.0.1", lock.port)).map_err(|e| e.to_string())?;
    // 讀取逾時：沒有事件時也會定期醒來輪詢邀請，避免推播漏掉
    let _ = stream.set_read_timeout(Some(Duration::from_secs(4)));
    let tls = native_tls::TlsConnector::builder()
        .danger_accept_invalid_certs(true)
        .danger_accept_invalid_hostnames(true)
        .build()
        .map_err(|e| e.to_string())?;
    let mut req = format!("wss://127.0.0.1:{}/", lock.port).into_client_request().map_err(|e| e.to_string())?;
    let token = base64::engine::general_purpose::STANDARD.encode(format!("riot:{}", lock.pw));
    req.headers_mut().insert("Authorization", format!("Basic {}", token).parse().unwrap());
    req.headers_mut().insert("Sec-WebSocket-Protocol", "wamp".parse().unwrap());
    let (ws, _) = client_tls_with_config(req, stream, None, Some(Connector::NativeTls(tls))).map_err(|e| e.to_string())?;
    Ok(ws)
}

fn worker(shared: SharedRef, cfg: ConfigRef, egui: egui::Context) {
    loop {
        let Some(lock) = find_lock() else {
            conn_log("等待 LOL 客戶端啟動");
            set_status(&shared, &egui, "等待 LOL 客戶端啟動…");
            std::thread::sleep(Duration::from_secs(5));
            continue;
        };
        match connect_ws(&lock) {
            Ok(mut ws) => {
                let _ = ws.send(Message::Text("[5, \"OnJsonApiEvent\"]".into()));
                set_status(&shared, &egui, &format!("已連上客戶端（port {}），監聽中", lock.port));
                let mut cx = Ctx { lock, shared: shared.clone(), cfg: cfg.clone(), egui: egui.clone(), seen: Default::default(), names: Default::default(), members: Default::default(), self_puuid: String::new(), self_sid: String::new(), conv_type: Default::default(), phase: String::new(), chat_buf: Vec::new(), friend_state: Default::default(), friend_init: false, unknown_status: Default::default() };
                conn_log(&format!("已連上客戶端 port {}", cx.lock.port));
                cx.snapshot();
                let mut last_poll = std::time::Instant::now();
                let mut polls_found = 0u32;
                let why;
                loop {
                    if last_poll.elapsed() >= Duration::from_secs(4) {
                        last_poll = std::time::Instant::now();
                        // 階段推播也可能漏掉（通知過濾與遊戲中聊天彙整靠它判斷階段），一併校正
                        if let Some(ph) = api_get(&cx.lock, "/lol-gameflow/v1/gameflow-phase") {
                            if ph.as_str().is_some_and(|p| p != cx.phase) {
                                raw_log("/lol-gameflow/v1/gameflow-phase", "Poll", &ph);
                                cx.handle("/lol-gameflow/v1/gameflow-phase", "Poll", &ph, false);
                            }
                        }
                        cx.friend_poll();
                        if let Some(serde_json::Value::Array(a)) = api_get(&cx.lock, "/lol-lobby/v2/received-invitations") {
                            for d in a {
                                let key = format!("party-{}-{}", s(&d, "invitationId"), s(&d, "state"));
                                if !cx.seen.contains(&key) {
                                    polls_found += 1;
                                    conn_log(&format!("輪詢補抓到邀請（推播沒送到）第 {} 筆", polls_found));
                                    raw_log("/lol-lobby/v2/received-invitations", "Poll", &d);
                                    cx.handle("/lol-lobby/v2/received-invitations", "Poll", &d, false);
                                }
                            }
                        }
                    }
                    match ws.read() {
                        Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
                        Ok(Message::Text(t)) => {
                            if let Ok(serde_json::Value::Array(arr)) = serde_json::from_str::<serde_json::Value>(t.as_str()) {
                                if let Some(ev) = arr.get(2) {
                                    let uri = s(ev, "uri");
                                    let et = s(ev, "eventType");
                                    let chat = uri.starts_with("/lol-chat/v1/conversations/") && uri.contains("/messages");
                                    if uri.starts_with("/lol-lobby/v2/received-invitations") || uri.starts_with("/lol-chat/v1/friend-requests") || uri == "/lol-lobby/v2/lobby" || uri == "/lol-gameflow/v1/gameflow-phase" || chat {
                                        let data = ev.get("data").cloned().unwrap_or(serde_json::Value::Null);
                                        if !chat {
                                            raw_log(&uri, &et, &data); // 聊天內容不寫原始檔（可能含私訊）
                                        }
                                        cx.handle(&uri, &et, &data, false);
                                    }
                                }
                            }
                        }
                        Ok(_) => {}
                        Err(e) => {
                            why = e.to_string();
                            break;
                        }
                    }
                }
                conn_log(&format!("連線中斷：{}", why));
                set_status(&shared, &egui, "連線中斷，重試中…");
            }
            Err(e) => {
                conn_log(&format!("連線失敗：{}", e));
                set_status(&shared, &egui, &format!("連線失敗：{}，5 秒後重試", e));
            }
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

// ---------- 介面 ----------
struct App {
    shared: SharedRef,
    cfg: ConfigRef,
    edit: Config,
    _tray: Option<tray_icon::TrayIcon>, // 需持有，否則系統匣圖示會消失
    tab: usize,
    hide_pending: Option<Instant>,
    last_pos: Option<WinPos>,
    pos_dirty_since: Option<Instant>,
    clip_add: String,
    running_exes: Vec<String>,
    lol_tab: usize,
    admin_msg: String,
    pot_add: String,
    // 正在抓點的位置：(設定檔索引, 場景點索引；None = 新增場景點，Some(usize::MAX) = 量條點 D)
    pot_cap: Option<(usize, Option<usize>)>,
    pot_rec: Option<usize>, // 正在錄輸出按鍵的設定檔
    pot_msg: String,
    watch_add: String,
    pot_frame: Option<usize>, // 正在顯示範圍框的設定檔
}

const AUTOSTART_NAME: &str = "RuoRuoGameHelper";

// ---------- 視窗位置記憶 ----------
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq)]
struct WinPos {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

fn window_path() -> PathBuf {
    app_dir().join("window.json")
}

// 位置必須落在目前的螢幕範圍內（避免螢幕拔掉後視窗跑到看不到的地方）
fn pos_is_visible(p: &WinPos) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN};
    unsafe {
        let (vx, vy) = (GetSystemMetrics(SM_XVIRTUALSCREEN) as f32, GetSystemMetrics(SM_YVIRTUALSCREEN) as f32);
        let (vw, vh) = (GetSystemMetrics(SM_CXVIRTUALSCREEN) as f32, GetSystemMetrics(SM_CYVIRTUALSCREEN) as f32);
        p.w >= 300.0 && p.h >= 200.0 && p.x + 100.0 > vx && p.y >= vy - 5.0 && p.x < vx + vw - 100.0 && p.y < vy + vh - 60.0
    }
}

fn load_win_pos() -> Option<WinPos> {
    let p: WinPos = serde_json::from_str(&std::fs::read_to_string(window_path()).ok()?).ok()?;
    if pos_is_visible(&p) { Some(p) } else { None }
}

fn save_win_pos(p: &WinPos) {
    if let Ok(s) = serde_json::to_string(p) {
        let _ = std::fs::write(window_path(), s);
    }
}

// 開機自動執行：寫入目前使用者的 Run 登錄項目（附 --tray，開機時直接縮在系統匣）
fn set_autostart(on: bool) {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    if let Ok((k, _)) = hkcu.create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run") {
        let _ = k.delete_value("LolInviteLog"); // 舊名稱
        if on {
            if let Ok(exe) = std::env::current_exe() {
                let _ = k.set_value(AUTOSTART_NAME, &format!("\"{}\" --tray", exe.display()));
            }
        } else {
            let _ = k.delete_value(AUTOSTART_NAME);
        }
    }
}

// 用 Win32 直接顯示視窗（視窗隱藏時 egui 不一定會跑畫面更新）
fn show_main_window() {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW};
    unsafe {
        if let Ok(h) = FindWindowW(PCWSTR::null(), &HSTRING::from(APP_TITLE)) {
            if let Some(p) = load_win_pos() {
                use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER};
                let _ = SetWindowPos(h, None, p.x as i32, p.y as i32, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
            let _ = ShowWindow(h, SW_SHOW);
            let _ = ShowWindow(h, SW_RESTORE);
            let _ = SetForegroundWindow(h);
        }
    }
}

// 縮小時直接收進系統匣（不佔工作列）；LOL 遊戲視窗被縮小時，開著的主視窗也一起收起來
fn spawn_minimize_to_tray() {
    use windows::core::{w, HSTRING, PCWSTR};
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, IsIconic, IsWindowVisible, ShowWindow, SW_HIDE};
    std::thread::spawn(|| {
        let mut game_was_min = false;
        loop {
            std::thread::sleep(Duration::from_millis(200));
            unsafe {
                let game_min = FindWindowW(w!("RiotWindowClass"), PCWSTR::null()).map(|g| IsIconic(g).as_bool()).unwrap_or(false);
                let just_minimized = game_min && !game_was_min;
                game_was_min = game_min;
                if let Ok(h) = FindWindowW(PCWSTR::null(), &HSTRING::from(APP_TITLE)) {
                    if IsWindowVisible(h).as_bool() && (IsIconic(h).as_bool() || just_minimized) {
                        let _ = ShowWindow(h, SW_HIDE);
                    }
                }
            }
        }
    });
}

pub fn main_window_visible() -> bool {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, IsWindowVisible};
    unsafe { FindWindowW(PCWSTR::null(), &HSTRING::from(APP_TITLE)).map(|h| IsWindowVisible(h).as_bool()).unwrap_or(false) }
}

fn hide_main_window() {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, ShowWindow, SW_HIDE};
    unsafe {
        if let Ok(h) = FindWindowW(PCWSTR::null(), &HSTRING::from(APP_TITLE)) {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
}

fn build_tray(ctx: &egui::Context) -> Option<tray_icon::TrayIcon> {
    use tray_icon::menu::{Menu, MenuEvent, MenuItem};
    use tray_icon::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).ok()?;
    let icon = tray_icon::Icon::from_rgba(icon.rgba, icon.width, icon.height).ok()?;
    let menu = Menu::new();
    let show = MenuItem::with_id("show", "開啟視窗", true, None);
    let quit = MenuItem::with_id("quit", "結束", true, None);
    menu.append(&show).ok()?;
    menu.append(&quit).ok()?;
    let c1 = ctx.clone();
    MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
        if e.id.0 == "show" {
            show_main_window();
            c1.request_repaint();
        } else if e.id.0 == "quit" {
            mouse::release_clip();
            std::process::exit(0);
        }
    }));
    let c2 = ctx.clone();
    TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
        if let TrayIconEvent::DoubleClick { button: MouseButton::Left, .. } = e {
            show_main_window();
            c2.request_repaint();
        }
        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
            show_main_window();
            c2.request_repaint();
        }
    }));
    TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip("若若通用遊戲助手（執行中）")
        .with_icon(icon)
        .build()
        .ok()
}

fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    for p in ["C:\\Windows\\Fonts\\msjh.ttc", "C:\\Windows\\Fonts\\msjh.ttf", "C:\\Windows\\Fonts\\mingliu.ttc"] {
        if let Ok(bytes) = std::fs::read(p) {
            fonts.font_data.insert("cjk".into(), Arc::new(egui::FontData::from_owned(bytes)));
            fonts.families.get_mut(&egui::FontFamily::Proportional).unwrap().insert(0, "cjk".into());
            fonts.families.get_mut(&egui::FontFamily::Monospace).unwrap().push("cjk".into());
            break;
        }
    }
    ctx.set_fonts(fonts);
}

fn swatch(ui: &mut egui::Ui, rgb: u32) {
    ui.colored_label(egui::Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8), "■■");
}

// 一個取色點：座標、記下的顏色、目前顏色與是否吻合；回傳 (有修改, 要重抓, 要移除)
fn pt_row(ui: &mut egui::Ui, name: &str, pt: &mut autopot::Pt, cur: Option<u32>, ok: Option<bool>, removable: bool, def_tol: u32) -> (bool, bool, bool) {
    let (mut ch, mut recap, mut rm) = (false, false, false);
    ui.horizontal(|ui| {
        ui.label(name);
        ch |= ui.add(egui::DragValue::new(&mut pt.x).prefix("X ")).changed();
        ch |= ui.add(egui::DragValue::new(&mut pt.y).prefix("Y ")).changed();
        let mut c3 = [(pt.rgb >> 16) as u8, (pt.rgb >> 8) as u8, pt.rgb as u8];
        if ui.color_edit_button_srgb(&mut c3).changed() {
            pt.rgb = ((c3[0] as u32) << 16) | ((c3[1] as u32) << 8) | c3[2] as u32;
            ch = true;
        }
        ui.label(format!("#{:06X}", pt.rgb));
        let mut t = pt.tol.unwrap_or(def_tol);
        if ui.add(egui::DragValue::new(&mut t).range(0..=255).prefix("誤差 ")).on_hover_text("這個點自己的顏色誤差（各色差的最大值）；沒改過就跟隨下方的預設").changed() {
            pt.tol = Some(t);
            ch = true;
        }
        if pt.tol.is_some() && ui.small_button("預設").on_hover_text("改回跟隨預設誤差").clicked() {
            pt.tol = None;
            ch = true;
        }
        if let Some(c) = cur {
            ui.label("現在");
            swatch(ui, c);
            ui.label(format!("#{:06X}", c));
        }
        match ok {
            Some(true) => {
                ui.colored_label(egui::Color32::from_rgb(90, 200, 120), "✓");
            }
            Some(false) => {
                ui.colored_label(egui::Color32::from_rgb(230, 90, 90), "✗");
            }
            None => {}
        }
        recap = ui.small_button("重抓").clicked();
        if removable {
            rm = ui.small_button("移除").clicked();
        }
    });
    (ch, recap, rm)
}

// 套用範圍的兩個選項
fn scope_row(ui: &mut egui::Ui, list_only: &mut bool, list_empty: bool) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label("套用範圍：");
        changed |= ui.radio_value(list_only, false, "整個電腦").changed();
        changed |= ui.radio_value(list_only, true, "僅限滑鼠鎖定清單內的程式（在最前面時）").changed();
    });
    if *list_only && list_empty {
        ui.colored_label(egui::Color32::from_rgb(230, 170, 60), "清單是空的，目前不會作用。");
    }
    changed
}

fn apply_mouse_cfg(c: &Config) {
    use std::sync::atomic::Ordering::Relaxed;
    mouse::GUARD_ON.store(c.guard_on, Relaxed);
    mouse::CLIP_ON.store(c.clip_on, Relaxed);
    mouse::MAX_JUMP.store(c.max_jump.clamp(150, 2000), Relaxed);
    mouse::set_clip_games(&c.clip_games);
    mouse::set_inner_games(&c.inner_area_games);
    mouse::UNLOCK_HK_ON.store(c.unlock_hk_on, Relaxed);
    mouse::UNLOCK_WIN_ON.store(c.unlock_win_on, Relaxed);
    mouse::set_unlock_hotkeys(&c.unlock_hotkeys);
    mouse::GUARD_LIST_ONLY.store(c.guard_list_only, Relaxed);
    mouse::CHATTER_ON.store(c.chatter_on, Relaxed);
    for i in 0..5 {
        mouse::CHATTER_BTN_ON[i].store(c.chatter_btn_on[i], Relaxed);
        mouse::CHATTER_BTN_MS[i].store(c.chatter_btn_ms[i].clamp(10, 200), Relaxed);
    }
    mouse::CHATTER_LIST_ONLY.store(c.chatter_list_only, Relaxed);
    update::set_games(&c.clip_games);
    update::AUTO.store(c.auto_update, Relaxed);
    autopot::MASTER_ON.store(c.pot_on, Relaxed);
    overlay::ON.store(c.pot_overlay, Relaxed);
    overlay::ALPHA.store(c.overlay_alpha.clamp(30, 255), Relaxed);
    overlay::BG.store(c.overlay_bg & 0xFFFFFF, Relaxed);
    overlay::BG_NONE.store(c.overlay_bg_none, Relaxed);
    overlay::THROUGH.store(c.overlay_through, Relaxed);
    autopot::set_profiles(&c.pots);
    DEBUG_LOG.store(c.debug_log, Relaxed);
    if !c.clip_on {
        mouse::release_clip();
    }
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_fonts(&cc.egui_ctx);
        let cfg = load_config();
        let shared: SharedRef = Arc::new(Mutex::new(Shared { status: "啟動中…".into(), ..Default::default() }));
        let cfg_ref: ConfigRef = Arc::new(Mutex::new(cfg.clone()));
        {
            let (sh, c, e) = (shared.clone(), cfg_ref.clone(), cc.egui_ctx.clone());
            spawn_flusher(sh.clone(), c.clone(), e.clone());
            let (sh2, c2, e2) = (sh.clone(), c.clone(), e.clone());
            std::thread::spawn(move || riot_worker(sh2, c2, e2));
            std::thread::spawn(move || worker(sh, c, e));
        }
        set_autostart(cfg.autostart);
        let tray = build_tray(&cc.egui_ctx);
        if tray.is_some() {
            spawn_minimize_to_tray(); // 沒有系統匣圖示時不收，避免視窗叫不回來
        }
        apply_mouse_cfg(&cfg);
        mouse::spawn();
        autopot::spawn();
        overlay::spawn();
        update::spawn_auto();
        let hide_pending = if tray.is_some() && std::env::args().any(|a| a == "--tray") { Some(Instant::now()) } else { None };
        Self { shared, cfg: cfg_ref, edit: cfg, _tray: tray, hide_pending, tab: 0, last_pos: None, pos_dirty_since: None, clip_add: String::new(), running_exes: Vec::new(), lol_tab: 0, admin_msg: String::new(), pot_add: String::new(), pot_cap: None, pot_rec: None, pot_msg: String::new(), watch_add: String::new(), pot_frame: None }
    }

    fn mouse_tab(&mut self, ui: &mut egui::Ui) {
        use std::sync::atomic::Ordering::Relaxed;
        let mut changed = false;
        ui.heading("滑鼠暴衝過濾");
        changed |= ui.checkbox(&mut self.edit.guard_on, "啟用（實體滑鼠單筆移動過大時直接丟掉，游標不會亂跳）").changed();
        ui.horizontal(|ui| {
            ui.label("門檻（像素）");
            changed |= ui.add(egui::Slider::new(&mut self.edit.max_jump, 150..=1000)).changed();
        });
        ui.small("預設 300。正常快速甩動約 200 左右；若快速甩動被吃掉，把門檻調高。遠端桌面等程式注入的移動不會被擋。");
        changed |= scope_row(ui, &mut self.edit.guard_list_only, self.edit.clip_games.is_empty());
        ui.label(format!(
            "本次執行已擋下 {} 次暴衝（共 {} 筆移動）",
            mouse::EPISODES.load(Relaxed),
            mouse::BLOCKED.load(Relaxed)
        ));
        ui.separator();
        ui.heading("防止連點");
        changed |= ui.checkbox(&mut self.edit.chatter_on, "啟用（按鍵放開後極短時間內又按下，當成滑鼠彈跳丟掉）").changed();
        for i in 0..5 {
            ui.horizontal(|ui| {
                changed |= ui.checkbox(&mut self.edit.chatter_btn_on[i], mouse::BUTTON_NAMES[i]).changed();
                ui.add_enabled_ui(self.edit.chatter_btn_on[i], |ui| {
                    ui.label("間隔門檻（毫秒）");
                    changed |= ui.add(egui::Slider::new(&mut self.edit.chatter_btn_ms[i], 10..=150)).changed();
                });
            });
        }
        ui.small("每顆按鍵各自設定，預設只有中鍵啟用（50 毫秒），其他按鍵一律正常。還是會連點就調高；故意快速連按被吃掉就調低。按住拖曳中途彈跳仍會讓拖曳中斷。");
        changed |= scope_row(ui, &mut self.edit.chatter_list_only, self.edit.clip_games.is_empty());
        ui.label(format!("本次執行已擋下 {} 次連點", mouse::CHATTER_BLOCKED.load(Relaxed)));
        if ui.button("開啟記錄資料夾").clicked() {
            let _ = std::process::Command::new("explorer.exe").arg(app_dir().join("mouse_guard")).spawn();
        }
        ui.separator();
        ui.heading("遊戲中鎖定滑鼠");
        changed |= ui.checkbox(&mut self.edit.clip_on, "下列遊戲的視窗在最前面時，滑鼠只能在遊戲畫面內移動").changed();
        ui.small("切到其他視窗（Alt+Tab）或縮小遊戲時會自動放開；關掉遊戲也會放開。");
        if mouse::CLIPPING.load(Relaxed) {
            let t = mouse::CLIP_TARGET.lock().map(|t| t.clone()).unwrap_or_default();
            ui.colored_label(egui::Color32::from_rgb(90, 200, 120), format!("狀態：鎖定中（{}）", t));
        } else if mouse::unlocked() {
            ui.colored_label(egui::Color32::from_rgb(230, 190, 80), "狀態：已手動解鎖（切到其他視窗再切回來才會重新鎖定）");
        } else {
            ui.label("狀態：未鎖定");
        }
        ui.add_space(4.0);
        let elevated = admin::is_elevated();
        if ui
            .checkbox(&mut self.edit.run_as_admin, "以系統管理員權限啟動（最前面是管理員視窗時，例如 Hyper-V 連線，解鎖按鍵才收得到）")
            .changed()
        {
            changed = true;
            save_config(&self.edit);
            if self.edit.run_as_admin {
                if elevated {
                    std::thread::spawn(|| {
                        let _ = admin::install_tasks();
                    });
                    self.admin_msg = "已是管理員權限，工作已更新。".into();
                } else if admin::launch_installer() {
                    self.admin_msg = "正在以管理員權限重新啟動…".into();
                } else {
                    self.edit.run_as_admin = false;
                    save_config(&self.edit);
                    self.admin_msg = "已取消，維持一般權限。".into();
                }
            } else if elevated {
                mouse::release_clip();
                admin::relaunch_normal(true);
                std::process::exit(0);
            } else {
                self.admin_msg = "下次啟動起使用一般權限。".into();
            }
        }
        ui.small(format!(
            "目前執行權限：{}。開機自動執行也會自動用管理員權限啟動，不會再跳確認。{}",
            if elevated { "系統管理員" } else { "一般" },
            if self.admin_msg.is_empty() { String::new() } else { format!("（{}）", self.admin_msg) }
        ));
        ui.add_space(4.0);
        ui.label("解除鎖定的方式（解鎖後，切到其他視窗再切回遊戲才會重新鎖定）：");
        changed |= ui.checkbox(&mut self.edit.unlock_win_on, "按下 Win 鍵就解鎖（讀的是實體按鍵，遊戲有沒有擋掉 Win 鍵都一樣）").changed();
        changed |= ui.checkbox(&mut self.edit.unlock_hk_on, "按下快捷鍵解鎖").changed();
        if self.edit.unlock_hk_on {
            // 錄到的組合鍵
            if let Some(s) = mouse::take_recorded() {
                if !self.edit.unlock_hotkeys.iter().any(|h| h.eq_ignore_ascii_case(&s)) {
                    self.edit.unlock_hotkeys.push(s);
                    changed = true;
                }
            }
            let recording = mouse::RECORDING.load(Relaxed);
            let mut remove_hk = None;
            for (i, h) in self.edit.unlock_hotkeys.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.add_space(24.0);
                    if ui.small_button("移除").clicked() {
                        remove_hk = Some(i);
                    }
                    ui.label(h);
                });
            }
            if let Some(i) = remove_hk {
                self.edit.unlock_hotkeys.remove(i);
                changed = true;
            }
            ui.horizontal(|ui| {
                ui.add_space(24.0);
                if recording {
                    ui.colored_label(egui::Color32::from_rgb(230, 190, 80), "請按下要新增的組合鍵…");
                    if ui.button("取消").clicked() {
                        mouse::RECORDING.store(false, Relaxed);
                    }
                } else if ui.button("＋ 錄製新的快捷鍵").clicked() {
                    mouse::RECORDING.store(true, Relaxed);
                }
                if ui.small_button("還原預設").clicked() {
                    self.edit.unlock_hotkeys = vec!["Ctrl+Alt+Q".into()];
                    changed = true;
                }
            });
            if recording {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
            }
            ui.small("按鍵在任何視窗都有效（全域）。一般按鍵要搭配 Ctrl／Alt／Shift；F1–F12、Pause、ScrollLock 可以單獨使用。");
        }
        ui.small(format!("緊急解鎖：{}（固定，不受上面任何設定影響，無法關閉）", mouse::EMERGENCY_TEXT));
        ui.add_space(6.0);
        ui.label("程式清單（滑鼠鎖定與上面的「僅限清單內的程式」共用）：");
        let mut remove = None;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            if self.edit.clip_games.is_empty() {
                ui.weak("（清單是空的）");
            }
            for (i, g) in self.edit.clip_games.iter().enumerate() {
                ui.horizontal(|ui| {
                    if ui.small_button("移除").clicked() {
                        remove = Some(i);
                    }
                    ui.label(g);
                    if g.eq_ignore_ascii_case("League of Legends.exe") {
                        ui.weak("（LOL 遊戲本體）");
                    }
                    if g.eq_ignore_ascii_case("vmconnect.exe") {
                        let key = "vmconnect.exe".to_string();
                        let mut on = self.edit.inner_area_games.contains(&key);
                        if ui.checkbox(&mut on, "只鎖畫面區（排除選單／工具列）").on_hover_text("開啟後滑鼠碰不到上方選單與工具列；請先確認解鎖按鍵有效再開").changed() {
                            self.edit.inner_area_games.retain(|x| x != &key);
                            if on {
                                self.edit.inner_area_games.push(key);
                            }
                            changed = true;
                        }
                    }
                });
            }
        });
        if let Some(i) = remove {
            self.edit.clip_games.remove(i);
            changed = true;
        }
        let mut add: Option<String> = None;
        ui.horizontal(|ui| {
            ui.label("從執行中的程式挑選：");
            egui::ComboBox::from_id_salt("clip_pick")
                .selected_text("選擇程式…")
                .width(240.0)
                .show_ui(ui, |ui| {
                    if self.running_exes.is_empty() {
                        ui.weak("（按右邊「重新整理」）");
                    }
                    for e in &self.running_exes {
                        if ui.selectable_label(false, e).clicked() {
                            add = Some(e.clone());
                        }
                    }
                });
            if ui.button("重新整理").clicked() {
                self.running_exes = mouse::running_exes();
            }
        });
        ui.horizontal(|ui| {
            ui.label("或直接輸入執行檔名稱：");
            let r = ui.add(egui::TextEdit::singleline(&mut self.clip_add).hint_text("例如 game.exe").desired_width(200.0));
            if (ui.button("加入").clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))) && !self.clip_add.trim().is_empty() {
                let mut n = self.clip_add.trim().trim_matches('"').to_string();
                n = n.rsplit(['\\', '/']).next().unwrap_or("").to_string();
                if !n.to_lowercase().ends_with(".exe") {
                    n.push_str(".exe");
                }
                add = Some(n);
                self.clip_add.clear();
            }
        });
        if let Some(n) = add {
            if !self.edit.clip_games.iter().any(|g| g.eq_ignore_ascii_case(&n)) {
                self.edit.clip_games.push(n);
                changed = true;
            }
        }
        ui.small("先把遊戲開起來，再按「重新整理」就能從清單挑。名稱看的是執行檔，例如 LOL 遊戲本體是 League of Legends.exe（不是客戶端）。");
        if self.running_exes.is_empty() {
            self.running_exes = mouse::running_exes();
        }
        if changed {
            self.apply();
        }
        ui.ctx().request_repaint_after(Duration::from_secs(1));
    }

    fn assist_tab(&mut self, ui: &mut egui::Ui) {
        use std::sync::atomic::Ordering::Relaxed;
        let mut changed = false;
        ui.heading("POE 自動喝藥輔助（生命低時自動按藥劑鍵）");
        changed |= ui.checkbox(&mut self.edit.pot_on, "啟用（總開關）").changed();
        changed |= ui.checkbox(&mut self.edit.pot_overlay, "顯示置頂小視窗（偵測狀態、近 60 秒喝藥次數、拾取次數；觸發時會閃色）").changed();
        if self.edit.pot_overlay {
            ui.horizontal(|ui| {
                ui.add_space(24.0);
                changed |= ui.checkbox(&mut self.edit.overlay_through, "點擊穿透").on_hover_text("開啟時滑鼠會直接穿過小視窗點到遊戲；要移動小視窗，在遊戲前台時按住 Shift 就能拖曳").changed();
                changed |= ui.checkbox(&mut self.edit.overlay_bg_none, "背景完全透明（只顯示文字）").changed();
            });
            ui.horizontal(|ui| {
                ui.add_space(24.0);
                ui.label("不透明度");
                changed |= ui.add(egui::Slider::new(&mut self.edit.overlay_alpha, 30..=255)).changed();
                if !self.edit.overlay_bg_none {
                    ui.label("背景色");
                    let mut c3 = [(self.edit.overlay_bg >> 16) as u8, (self.edit.overlay_bg >> 8) as u8, self.edit.overlay_bg as u8];
                    if ui.color_edit_button_srgb(&mut c3).changed() {
                        self.edit.overlay_bg = ((c3[0] as u32) << 16) | ((c3[1] as u32) << 8) | c3[2] as u32;
                        changed = true;
                    }
                }
            });
        }
        ui.small("針對 Path of Exile（流亡黯道）編寫：血球／血條掉到某個位置，顏色變了就自動按生命藥劑鍵。每個程式各自一組設定，只在該遊戲視窗位於最前面（前台）時才會偵測與按鍵，切到別的視窗就完全暫停。先抓「場景確認點」（A、B、C…，例如戰鬥中才會出現的介面顏色），全部吻合才會看「量條點 D」；D 點顏色和滿血時記下的不同，就自動按下指定的鍵。");
        ui.small("只讀螢幕上的像素，不碰遊戲程式。獨佔全螢幕的遊戲可能讀不到顏色，請改用「無邊框視窗」。");

        // 收抓點結果
        if let Some((exe, x, y, rgb)) = autopot::take_capture() {
            if let Some((pi, slot)) = self.pot_cap.take() {
                if let Some(p) = self.edit.pots.get_mut(pi) {
                    {
                        let _ = exe;
                        let pt = autopot::Pt { x, y, rgb, tol: None };
                        match slot {
                            None => p.scene.push(pt),
                            Some(usize::MAX) => p.hp = Some(pt),
                            Some(x) if x == usize::MAX - 2 => p.mp = Some(pt),
                            Some(x) if x == usize::MAX - 1 => p.pick_colors.push(autopot::Pt { x: 0, y: 0, rgb, tol: None }),
                            Some(k) => {
                                if let Some(s) = p.scene.get_mut(k) {
                                    *s = pt;
                                }
                            }
                        }
                        self.pot_msg = format!("已記下 ({}, {}) 顏色 #{:06X}", x, y, rgb);
                        changed = true;
                    }
                }
            }
        }
        if self.pot_cap.is_some() && !autopot::CAPTURE_ARM.load(Relaxed) {
            self.pot_cap = None;
        }
        if let Some(vk) = autopot::take_recorded() {
            if let Some(pi) = self.pot_rec.take() {
                let (is_mp, pi) = if pi >= 100000 { (true, pi - 100000) } else { (false, pi) };
                if let Some(p) = self.edit.pots.get_mut(pi) {
                    if is_mp {
                        p.mp_key_vk = vk;
                    } else {
                        p.key_vk = vk;
                    }
                    changed = true;
                }
            }
        }
        if self.pot_rec.is_some() && !autopot::RECORD_ARM.load(Relaxed) {
            self.pot_rec = None;
        }

        // 範圍框：拖曳或拉完後的新值寫回設定檔；框開著時持續把設定值同步給框
        if let Some((w, h, dx, dy)) = overlay::take_frame_result() {
            if let Some(p) = self.pot_frame.and_then(|i| self.edit.pots.get_mut(i)) {
                (p.pick_w, p.pick_h, p.pick_dx, p.pick_dy) = (w, h, dx, dy);
                changed = true;
            }
        }
        match self.pot_frame.and_then(|i| self.edit.pots.get(i)) {
            Some(p) => {
                overlay::set_frame(Some(overlay::FrameReq { exe: p.exe.to_lowercase(), w: p.pick_w, h: p.pick_h, dx: p.pick_dx, dy: p.pick_dy }));
                ui.ctx().request_repaint_after(Duration::from_millis(150));
            }
            None => {
                self.pot_frame = None;
                overlay::set_frame(None);
            }
        }

        // 抓點中的提示
        if self.pot_cap.is_some() {
            ui.separator();
            ui.colored_label(egui::Color32::from_rgb(230, 190, 80), "抓點中：把滑鼠移到遊戲畫面上要抓的位置，按 F8（遊戲不用在最前面，但視窗要看得到、不能縮小）。");
            if let Ok(l) = autopot::LIVE.lock() {
                if let Some((exe, x, y, rgb)) = l.as_ref() {
                    ui.horizontal(|ui| {
                        ui.label(format!("{}  游標在 ({}, {})", exe, x, y));
                        swatch(ui, *rgb);
                        ui.label(format!("#{:06X}", rgb));
                    });
                }
            }
            if ui.button("取消抓點").clicked() {
                autopot::CAPTURE_ARM.store(false, Relaxed);
                self.pot_cap = None;
            }
            ui.ctx().request_repaint_after(Duration::from_millis(80));
        }
        if self.pot_rec.is_some() {
            ui.colored_label(egui::Color32::from_rgb(230, 190, 80), "請按下要輸出的按鍵…");
            if ui.button("取消錄製").clicked() {
                autopot::RECORD_ARM.store(false, Relaxed);
                self.pot_rec = None;
            }
            ui.ctx().request_repaint_after(Duration::from_millis(80));
        }
        if !self.pot_msg.is_empty() {
            ui.label(&self.pot_msg);
        }
        ui.separator();

        // 新增設定檔
        let mut add: Option<String> = None;
        ui.horizontal_wrapped(|ui| {
            ui.label("Path of Exile 快速新增：");
            let known = ["PathOfExileSteam.exe", "PathOfExile.exe", "PathOfExile_x64.exe", "PathOfExile_x64Steam.exe", "PathOfExile_KG.exe", "PathOfExile_x64_KG.exe"];
            let running: Vec<&str> = known.iter().copied().filter(|k| self.running_exes.iter().any(|r| r.eq_ignore_ascii_case(k))).collect();
            if running.is_empty() {
                if ui.button("新增 PathOfExileSteam.exe").clicked() {
                    add = Some("PathOfExileSteam.exe".into());
                }
                ui.weak("（沒偵測到執行中的 POE；Steam 版以外請用下方手動輸入）");
            }
            for k in running {
                if ui.button(format!("新增 {}（執行中）", k)).clicked() {
                    add = Some(k.to_string());
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("新增程式：");
            egui::ComboBox::from_id_salt("pot_pick").selected_text("從執行中的程式挑選…").width(240.0).show_ui(ui, |ui| {
                for e in &self.running_exes {
                    if ui.selectable_label(false, e).clicked() {
                        add = Some(e.clone());
                    }
                }
            });
            if ui.button("重新整理").clicked() {
                self.running_exes = mouse::running_exes();
            }
        });
        ui.horizontal(|ui| {
            ui.label("或輸入執行檔名稱：");
            let r = ui.add(egui::TextEdit::singleline(&mut self.pot_add).hint_text("例如 game.exe").desired_width(200.0));
            if (ui.button("加入").clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))) && !self.pot_add.trim().is_empty() {
                let mut n = self.pot_add.trim().trim_matches('"').rsplit(['\\', '/']).next().unwrap_or("").to_string();
                if !n.to_lowercase().ends_with(".exe") {
                    n.push_str(".exe");
                }
                add = Some(n);
                self.pot_add.clear();
            }
        });
        if let Some(n) = add {
            if !self.edit.pots.iter().any(|p| p.exe.eq_ignore_ascii_case(&n)) {
                self.edit.pots.push(autopot::PotProfile { exe: n, ..Default::default() });
                changed = true;
            }
        }
        if self.running_exes.is_empty() {
            self.running_exes = mouse::running_exes();
        }

        let status = autopot::STATUS.lock().map(|s| s.clone()).unwrap_or_default();
        let mut remove_prof: Option<usize> = None;
        for i in 0..self.edit.pots.len() {
            let st = status.get(i).cloned().unwrap_or_default();
            let title = format!("{}{}", self.edit.pots[i].exe, if self.edit.pots[i].enabled { "" } else { "（已停用）" });
            egui::CollapsingHeader::new(title).id_salt(("pot", i)).default_open(true).show(ui, |ui| {
                let p = &mut self.edit.pots[i];
                ui.horizontal(|ui| {
                    changed |= ui.checkbox(&mut p.enabled, "啟用這個程式").changed();
                    if ui.small_button("刪除這組設定").clicked() {
                        remove_prof = Some(i);
                    }
                });
                if !p.enabled {
                    return;
                }
                ui.weak(if st.active { "狀態：程式在最前面，偵測中" } else { "狀態：程式不在最前面，暫停偵測" });
                ui.label("場景確認點（全部吻合才會往下判斷）：");
                let def_tol = p.tol;
                let mut rm_scene = None;
                let mut recap: Option<Option<usize>> = None;
                for k in 0..p.scene.len() {
                    let name = ((b'A' + (k as u8).min(24)) as char).to_string();
                    let cur = st.scene.get(k).copied().flatten().filter(|_| st.active);
                    let ok = if st.active { st.scene_ok.get(k).copied() } else { None };
                    let (c, rc, rm) = pt_row(ui, &name, &mut p.scene[k], cur, ok, true, def_tol);
                    changed |= c;
                    if rc {
                        recap = Some(Some(k));
                    }
                    if rm {
                        rm_scene = Some(k);
                    }
                }
                if let Some(k) = rm_scene {
                    p.scene.remove(k);
                    changed = true;
                }
                if p.scene.is_empty() {
                    ui.colored_label(egui::Color32::from_rgb(230, 170, 60), "還沒有場景點：不做場景確認，只看量條點。");
                }
                if ui.button("＋ 新增場景點（按了之後去遊戲裡按 F8）").clicked() {
                    recap = Some(None);
                }
                ui.add_space(4.0);
                ui.label("量條點 D（記下滿血時的顏色，之後顏色不同就代表血量掉了）：");
                match &mut p.hp {
                    Some(hp) => {
                        let cur = st.hp_now.filter(|_| st.active);
                        let ok = if st.active && cur.is_some() { Some(!st.hp_low) } else { None };
                        let (c, rc, _) = pt_row(ui, "D", hp, cur, ok, false, def_tol);
                        changed |= c;
                        if rc {
                            recap = Some(Some(usize::MAX));
                        }
                        ui.small("D 旁的 ✓ = 顏色相同（血量足夠），✗ = 顏色不同（會觸發）。");
                    }
                    None => {
                        if ui.button("抓取量條點 D（按了之後去遊戲裡按 F8）").clicked() {
                            recap = Some(Some(usize::MAX));
                        }
                    }
                }
                if let Some(slot) = recap {
                    self.pot_cap = Some((i, slot));
                    *autopot::CAPTURE_EXE.lock().unwrap() = p.exe.clone();
                    self.pot_msg.clear();
                    autopot::CAPTURE_ARM.store(true, Relaxed);
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label("顏色誤差");
                    changed |= ui.add(egui::Slider::new(&mut p.tol, 0..=60)).changed();
                });
                ui.horizontal(|ui| {
                    ui.label("偵測間隔（毫秒）");
                    changed |= ui.add(egui::Slider::new(&mut p.poll_ms, 30..=1000)).changed();
                    ui.label("喝水間隔（毫秒）");
                    changed |= ui.add(egui::Slider::new(&mut p.cooldown_ms, 200..=20000)).changed();
                });
                ui.small("條件要連續成立兩次偵測才會動作；兩次自動喝水之間至少隔「喝水間隔」這麼久（預設 1500 毫秒）。");
                ui.add_space(4.0);
                egui::CollapsingHeader::new("自動拾取（腳邊指定顏色的物品）").id_salt(("pick", i)).default_open(p.pick_on).show(ui, |ui| {
                    changed |= ui.checkbox(&mut p.pick_on, "啟用自動拾取").changed();
                    ui.small("在角色腳邊的範圍內找指定顏色的物品標籤，把滑鼠移過去點一下。上面的「場景確認點」沒通過（開著背包、選單、對話…）就不會動作；也要有在操作鍵盤滑鼠（超過閒置秒數沒動就停）。會動到你的滑鼠游標。");
                    ui.horizontal(|ui| {
                        changed |= ui.radio_value(&mut p.pick_mode, 0, "按住觸發鍵時").changed();
                        changed |= ui.radio_value(&mut p.pick_mode, 1, "有在操作時持續").changed();
                    });
                    if p.pick_mode == 0 {
                        ui.horizontal(|ui| {
                            ui.label("觸發鍵");
                            for (v, n) in [(4u32, "滑鼠中鍵"), (5, "滑鼠側鍵1"), (6, "滑鼠側鍵2")] {
                                changed |= ui.radio_value(&mut p.pick_btn, v, n).changed();
                            }
                        });
                    }
                    ui.label("物品標籤顏色（可加多個）：");
                    let mut rm = None;
                    for (k, c) in p.pick_colors.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            let mut c3 = [(c.rgb >> 16) as u8, (c.rgb >> 8) as u8, c.rgb as u8];
                            if ui.color_edit_button_srgb(&mut c3).changed() {
                                c.rgb = ((c3[0] as u32) << 16) | ((c3[1] as u32) << 8) | c3[2] as u32;
                                changed = true;
                            }
                            ui.label(format!("#{:06X}", c.rgb));
                            let mut t = c.tol.unwrap_or(def_tol);
                            if ui.add(egui::DragValue::new(&mut t).range(0..=255).prefix("誤差 ")).changed() {
                                c.tol = Some(t);
                                changed = true;
                            }
                            if ui.small_button("移除").clicked() {
                                rm = Some(k);
                            }
                        });
                    }
                    if let Some(k) = rm {
                        p.pick_colors.remove(k);
                        changed = true;
                    }
                    if ui.button("＋ 抓取物品顏色（把滑鼠放在地上物品標籤上按 F8）").clicked() {
                        recap = Some(Some(usize::MAX - 1));
                    }
                    let framing = self.pot_frame == Some(i);
                    ui.horizontal(|ui| {
                        if ui.button(if framing { "完成（關閉範圍框）" } else { "顯示範圍框（直接在遊戲畫面上拖曳調整）" }).clicked() {
                            self.pot_frame = if framing { None } else { Some(i) };
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("寬");
                        changed |= ui.add(egui::DragValue::new(&mut p.pick_w).range(64..=3000)).changed();
                        ui.label("高");
                        changed |= ui.add(egui::DragValue::new(&mut p.pick_h).range(64..=3000)).changed();
                        ui.label("中心偏移 X");
                        changed |= ui.add(egui::DragValue::new(&mut p.pick_dx).range(-1500..=1500)).changed();
                        ui.label("Y");
                        changed |= ui.add(egui::DragValue::new(&mut p.pick_dy).range(-1500..=1500)).changed();
                    });
                    ui.small("範圍框的十字是中心，拾取時優先挑離十字最近的物品；框要先開著遊戲才看得到（遊戲視窗不能縮小）。");
                    ui.horizontal(|ui| {
                        ui.label("至少同色像素");
                        changed |= ui.add(egui::Slider::new(&mut p.pick_min, 1..=200)).changed();
                    });
                    ui.horizontal(|ui| {
                        ui.label("拾取間隔（毫秒）");
                        changed |= ui.add(egui::Slider::new(&mut p.pick_interval_ms, 60..=1500)).changed();
                        ui.label("閒置秒數");
                        changed |= ui.add(egui::Slider::new(&mut p.pick_idle_s, 1..=120)).changed();
                    });
                    changed |= ui.checkbox(&mut p.pick_restore, "點完把滑鼠移回原位").changed();
                });
                egui::CollapsingHeader::new("自動魔力藥水").id_salt(("mp", i)).default_open(p.mp_on).show(ui, |ui| {
                    changed |= ui.checkbox(&mut p.mp_on, "啟用自動魔力藥水").changed();
                    ui.small("和生命藥水一樣：場景確認點（A、B、C…）全部吻合，而且魔力球上的偵測點 E 顏色和滿魔時不同，就按魔力藥水鍵。");
                    match &mut p.mp {
                        Some(mp) => {
                            let cur = st.mp_now.filter(|_| st.active);
                            let ok = if st.active && cur.is_some() { Some(!st.mp_low) } else { None };
                            let (c, rc, _) = pt_row(ui, "E", mp, cur, ok, false, def_tol);
                            changed |= c;
                            if rc {
                                recap = Some(Some(usize::MAX - 2));
                            }
                        }
                        None => {
                            if ui.button("抓取魔力偵測點 E（記下滿魔時的顏色，按了之後去遊戲裡按 F8）").clicked() {
                                recap = Some(Some(usize::MAX - 2));
                            }
                        }
                    }
                    ui.horizontal(|ui| {
                        ui.label("喝魔力間隔（毫秒）");
                        changed |= ui.add(egui::Slider::new(&mut p.mp_cooldown_ms, 200..=20000)).changed();
                        ui.label("按住時間（毫秒）");
                        changed |= ui.add(egui::Slider::new(&mut p.mp_hold_ms, 20..=500)).changed();
                    });
                    ui.horizontal(|ui| {
                        ui.label("輸出：");
                        changed |= ui.radio_value(&mut p.mp_use_pad, false, "鍵盤按鍵").changed();
                        changed |= ui.radio_value(&mut p.mp_use_pad, true, "虛擬手把按鈕").changed();
                        if p.mp_use_pad {
                            egui::ComboBox::from_id_salt(("mppad", i)).selected_text(p.mp_pad_btn.clone()).show_ui(ui, |ui| {
                                for (n, _) in autopot::PAD_BUTTONS {
                                    if ui.selectable_value(&mut p.mp_pad_btn, n.to_string(), n).changed() {
                                        changed = true;
                                    }
                                }
                            });
                        } else {
                            ui.label(format!("按鍵：{}", autopot::key_label(p.mp_key_vk)));
                            if ui.button("錄製按鍵").clicked() {
                                autopot::RECORD_ARM.store(true, Relaxed);
                                self.pot_rec = Some(i + 100000);
                            }
                        }
                        if ui.button("測試（3 秒後）").clicked() {
                            let pc = p.clone();
                            std::thread::spawn(move || {
                                std::thread::sleep(Duration::from_secs(3));
                                let r = autopot::fire_mp(&pc);
                                autopot::set_msg(&match r {
                                    Ok(_) => "魔力藥水測試輸出完成".to_string(),
                                    Err(e) => format!("魔力藥水測試輸出失敗（{}）", e),
                                });
                            });
                        }
                    });
                });
                // 拾取顏色的抓點要求（上面第一次處理抓點的位置在這之前，所以這裡再處理一次）
                if let Some(slot) = recap.take() {
                    self.pot_cap = Some((i, slot));
                    *autopot::CAPTURE_EXE.lock().unwrap() = p.exe.clone();
                    self.pot_msg.clear();
                    autopot::CAPTURE_ARM.store(true, Relaxed);
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label("輸出：");
                    changed |= ui.radio_value(&mut p.use_pad, false, "鍵盤按鍵").changed();
                    changed |= ui.radio_value(&mut p.use_pad, true, "虛擬手把按鈕").changed();
                });
                if p.use_pad {
                    ui.horizontal(|ui| {
                        ui.label("按鈕");
                        egui::ComboBox::from_id_salt(("pad", i)).selected_text(p.pad_btn.clone()).show_ui(ui, |ui| {
                            for (n, _) in autopot::PAD_BUTTONS {
                                if ui.selectable_value(&mut p.pad_btn, n.to_string(), n).changed() {
                                    changed = true;
                                }
                            }
                        });
                    });
                    ui.small("虛擬手把是 Xbox 360 手把，要先安裝 ViGEmBus 驅動；第一次輸出時才會建立，遊戲可能因此切換成手把操作介面。");
                } else {
                    ui.horizontal(|ui| {
                        ui.label(format!("按鍵：{}", autopot::key_label(p.key_vk)));
                        if ui.button("錄製按鍵").clicked() {
                            autopot::RECORD_ARM.store(true, Relaxed);
                            self.pot_rec = Some(i);
                        }
                    });
                }
                ui.horizontal(|ui| {
                    ui.label("按住時間（毫秒）");
                    changed |= ui.add(egui::Slider::new(&mut p.hold_ms, 20..=500)).changed();
                    if ui.button("測試輸出（3 秒後）").clicked() {
                        let pc = p.clone();
                        std::thread::spawn(move || {
                            std::thread::sleep(Duration::from_secs(3));
                            let r = autopot::fire(&pc);
                            autopot::set_msg(&match r {
                                Ok(_) => "測試輸出完成".to_string(),
                                Err(e) => format!("測試輸出失敗（{}）", e),
                            });
                        });
                    }
                });
            });
        }
        if let Some(i) = remove_prof {
            self.edit.pots.remove(i);
            changed = true;
        }
        ui.separator();
        ui.label(format!("本次執行已自動輸出：生命藥水 {} 次、魔力藥水 {} 次", autopot::FIRED.load(Relaxed), autopot::MP_FIRED.load(Relaxed)));
        if let Ok(m) = autopot::LAST_MSG.lock() {
            if !m.is_empty() {
                ui.label(m.as_str());
            }
        }
        if changed {
            self.apply();
        }
        ui.ctx().request_repaint_after(Duration::from_millis(500));
    }

    fn track_window_pos(&mut self, ctx: &egui::Context) {
        if self.hide_pending.is_some() {
            return; // 啟動時的暫時位置不記錄
        }
        let (outer, inner) = ctx.input(|i| (i.viewport().outer_rect, i.viewport().inner_rect));
        if let (Some(o), Some(i)) = (outer, inner) {
            let cur = WinPos { x: o.min.x, y: o.min.y, w: i.width(), h: i.height() };
            if cur.x < -10000.0 || cur.y < -10000.0 {
                return; // 最小化或藏在螢幕外
            }
            if self.last_pos != Some(cur) {
                self.last_pos = Some(cur);
                self.pos_dirty_since = Some(Instant::now());
            }
        }
        if let Some(t0) = self.pos_dirty_since {
            if t0.elapsed() > Duration::from_millis(800) {
                if let Some(p) = self.last_pos {
                    save_win_pos(&p);
                }
                self.pos_dirty_since = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(300));
            }
        }
    }

    fn apply(&mut self) {
        apply_mouse_cfg(&self.edit);
        set_autostart(self.edit.autostart);
        save_config(&self.edit);
        *self.cfg.lock().unwrap() = self.edit.clone();
    }

    fn draw(&mut self, ui: &mut egui::Ui) {
        ui.heading("若若通用遊戲助手");
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.tab, 0, "滑鼠");
            ui.selectable_value(&mut self.tab, 1, "POE 輔助");
            ui.selectable_value(&mut self.tab, 2, "LOL");
            ui.selectable_value(&mut self.tab, 3, "設定");
        });
        ui.separator();
        match self.tab {
            0 => {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| self.mouse_tab(ui));
            }
            1 => {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| self.assist_tab(ui));
            }
            2 => self.lol_page(ui),
            _ => self.general_tab(ui),
        }
    }

    fn general_tab(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        changed |= ui.checkbox(&mut self.edit.autostart, "開機自動執行（縮在系統匣）").changed();
        ui.small("按縮小或視窗右上角 X 只會收到系統匣；要完全結束請在系統匣圖示按右鍵 →「結束」。");
        ui.separator();
        if ui.button("重新啟動助手").on_hover_text("關掉目前的助手並自動重開（設定為管理員權限時會維持管理員）").clicked() {
            save_config(&self.edit);
            mouse::release_clip();
            admin::restart_self(self.edit.run_as_admin);
            std::process::exit(0);
        }
        ui.separator();
        ui.heading("更新");
        ui.label(format!("目前版本 {}", update::VERSION));
        changed |= ui.checkbox(&mut self.edit.auto_update, "自動更新（從 GitHub 下載新版，遊戲中不更新）").changed();
        ui.horizontal(|ui| {
            if ui.button("立即檢查更新").clicked() {
                update::check_now();
            }
            ui.hyperlink_to("專案網頁", format!("https://github.com/{}", update::REPO));
        });
        let st = update::status();
        if !st.is_empty() {
            ui.label(st);
        }
        ui.separator();
        changed |= ui.checkbox(&mut self.edit.debug_log, "記錄除錯資料（客戶端原始事件；只在回報問題時開啟）").changed();
        if changed {
            self.apply();
        }
        ui.ctx().request_repaint_after(Duration::from_secs(1));
    }

    fn lol_page(&mut self, ui: &mut egui::Ui) {
        let (status, records, dmsg) = {
            let sh = self.shared.lock().unwrap();
            (sh.status.clone(), sh.records.clone(), sh.discord_msg.clone())
        };
        ui.label(format!("狀態：{}", status));
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.lol_tab, 0, "邀請記錄");
            ui.selectable_value(&mut self.lol_tab, 1, "通知設定");
        });
        ui.separator();
        match self.lol_tab {
            0 => {
                if !dmsg.is_empty() {
                    ui.label(dmsg);
                }
                self.invite_list(ui, &records);
            }
            _ => self.lol_settings(ui, &dmsg),
        }
    }

    fn lol_settings(&mut self, ui: &mut egui::Ui, dmsg: &str) {
        let mut changed = false;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("Webhook 網址");
                changed |= ui
                    .add(egui::TextEdit::singleline(&mut self.edit.webhook_url).password(true).desired_width(380.0))
                    .changed();
                if ui.button("測試推送").clicked() {
                    let url = self.edit.webhook_url.clone();
                    let shared = self.shared.clone();
                    std::thread::spawn(move || {
                        let r = Record { time: now(), kind: "組隊邀請".into(), event: "測試".into(), who: "（測試訊息）".into(), state: "-".into(), mode: "-".into(), id: String::new(), ..Default::default() };
                        let msg = match send_discord(&url, &r) {
                            Ok(_) => "測試推送成功".to_string(),
                            Err(e) => format!("測試推送失敗：{}", e),
                        };
                        shared.lock().unwrap().discord_msg = msg;
                    });
                }
            });
            changed |= ui.checkbox(&mut self.edit.send_discord, "啟用 Discord 推送").changed();
            ui.horizontal(|ui| {
                changed |= ui.checkbox(&mut self.edit.send_party, "組隊邀請").changed();
                changed |= ui.checkbox(&mut self.edit.send_friend, "好友邀請").changed();
                changed |= ui.checkbox(&mut self.edit.send_cancel, "取消／過期也推送").changed();
            });
            ui.horizontal(|ui| {
                changed |= ui.checkbox(&mut self.edit.log_members, "記錄房間成員進出").changed();
                changed |= ui.checkbox(&mut self.edit.send_members, "進出推送 Discord").changed();
            });
            ui.horizontal(|ui| {
                changed |= ui.checkbox(&mut self.edit.log_chat, "記錄聊天（選角／賽後／房間）").changed();
                changed |= ui.checkbox(&mut self.edit.send_chat, "聊天推送 Discord").changed();
                changed |= ui.checkbox(&mut self.edit.log_dm, "也記錄好友私訊").changed();
            });
            ui.small("注意：遊戲進行中的對話在遊戲程式內部，客戶端 API 拿不到，無法記錄。");
            changed |= ui.checkbox(&mut self.edit.write_csv, "同時寫入本機 invites.csv").changed();
            ui.separator();
            ui.heading("好友動態通知");
            changed |= ui.checkbox(&mut self.edit.watch_on, "啟用（指定好友在勾選的遊戲裡，狀態有變化就通知）").changed();
            ui.horizontal(|ui| {
                changed |= ui.checkbox(&mut self.edit.watch_online, "上線").changed();
                changed |= ui.checkbox(&mut self.edit.watch_lobby, "進組隊房間").changed();
                changed |= ui.checkbox(&mut self.edit.watch_queue, "列隊等待").changed();
                changed |= ui.checkbox(&mut self.edit.watch_game, "選角／遊戲中").changed();
                changed |= ui.checkbox(&mut self.edit.watch_end, "結束遊戲").changed();
                changed |= ui.checkbox(&mut self.edit.send_watch, "推送 Discord").changed();
            });
            ui.horizontal(|ui| {
                ui.label("同一個好友通知間隔（秒）");
                changed |= ui.add(egui::Slider::new(&mut self.edit.watch_gap_s, 0..=600)).changed();
                ui.small("間隔內的變化不會再通知（預設 60 秒）");
            });
            ui.horizontal(|ui| {
                ui.label("遊戲：");
                for (id, label) in [("league_of_legends", "英雄聯盟"), ("valorant", "特戰英豪"), ("bacon", "符文戰爭")] {
                    let mut on = self.edit.watch_games.iter().any(|g| g == id);
                    if ui.checkbox(&mut on, label).changed() {
                        self.edit.watch_games.retain(|g| g != id);
                        if on {
                            self.edit.watch_games.push(id.to_string());
                        }
                        changed = true;
                    }
                }
            });
            let mut rm_friend = None;
            for (i, n) in self.edit.watch_friends.iter().enumerate() {
                ui.horizontal(|ui| {
                    if ui.small_button("移除").clicked() {
                        rm_friend = Some(i);
                    }
                    ui.label(n);
                });
            }
            if let Some(i) = rm_friend {
                self.edit.watch_friends.remove(i);
                changed = true;
            }
            let friends = self.shared.lock().unwrap().friends.clone();
            let mut add_friend: Option<String> = None;
            ui.horizontal(|ui| {
                ui.label("加入好友：");
                egui::ComboBox::from_id_salt("watch_pick").selected_text("從好友清單挑選…").width(260.0).show_ui(ui, |ui| {
                    if friends.is_empty() {
                        ui.weak("（客戶端沒開，或還沒讀到好友）");
                    }
                    for (n, st) in &friends {
                        if ui.selectable_label(false, format!("{}　［{}］", n, st)).clicked() {
                            add_friend = Some(n.clone());
                        }
                    }
                });
                let r = ui.add(egui::TextEdit::singleline(&mut self.watch_add).hint_text("或輸入 名稱#代碼").desired_width(160.0));
                if (ui.button("加入").clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))) && !self.watch_add.trim().is_empty() {
                    add_friend = Some(self.watch_add.trim().to_string());
                    self.watch_add.clear();
                }
            });
            if let Some(n) = add_friend {
                if !self.edit.watch_friends.iter().any(|x| x.eq_ignore_ascii_case(&n)) {
                    self.edit.watch_friends.push(n);
                    changed = true;
                }
            }
            ui.small("資料優先從 Riot Client 讀（LOL 客戶端沒開也能通知），Riot Client 讀不到時改用 LOL 客戶端（只有英雄聯盟）。只通知上面勾選的遊戲；手機上線算離線。特戰英豪與符文戰爭的狀態對應還沒實際驗證過。組隊房間以外的隊員（不是房主）客戶端可能只顯示在客戶端，抓不到進房。啟動助手當下已經在線的好友不會補通知。");
            if !dmsg.is_empty() {
                ui.label(dmsg);
            }
            ui.small("Webhook 網址等同密碼，只存在程式旁的 config.json，請勿分享。");
        });
        if changed {
            self.apply();
        }
    }

    fn invite_list(&mut self, ui: &mut egui::Ui, records: &[Record]) {
        ui.label(format!("邀請紀錄（{} 筆，最新在上）", records.len()));
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            egui::Grid::new("rec").striped(true).num_columns(5).spacing([14.0, 6.0]).show(ui, |ui| {
                for h in ["時間", "類型", "對象", "事件／狀態", "內容／模式"] {
                    ui.strong(h);
                }
                ui.end_row();
                for r in records {
                    ui.label(&r.time);
                    ui.label(&r.kind);
                    ui.label(if r.who.is_empty() { "—" } else { &r.who });
                    ui.label(format!("{} {}", r.event, r.state));
                    ui.label(if r.text.is_empty() { &r.mode } else { &r.text });
                    ui.end_row();
                }
            });
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.track_window_pos(&ctx);
        if let Some(t0) = self.hide_pending {
            // eframe 會在首幀後才顯示視窗，所以等視窗出現後再隱藏
            if t0.elapsed() > Duration::from_millis(1200) {
                self.hide_pending = None;
                hide_main_window();
            } else {
                ctx.request_repaint_after(Duration::from_millis(200));
            }
        }
        if ctx.input(|i| i.viewport().close_requested()) && self._tray.is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            hide_main_window();
        }
        self.draw(ui);
    }
}

const APP_ID: &str = "RuoRuo.GameHelper";
const APP_TITLE: &str = "若若通用遊戲助手";

// 設定獨立的 AppUserModelID，工作列不會跟其他程式歸為同一組
fn set_app_user_model_id() {
    use windows::core::HSTRING;
    unsafe {
        let _ = windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(APP_ID));
    }
}

// eframe 在第一幀後一定會把視窗設成可見（可能順便搶走焦點）。
// 縮在系統匣啟動時，用背景執行緒每 2ms 盯著：視窗一出現就立刻藏起來，
// 若前景被換掉就還給原本的視窗（例如 LOL 遊戲），並把結果寫進 focus_guard.log 供檢查。
fn guard_focus_on_hidden_start() {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetForegroundWindow, IsWindowVisible, SetForegroundWindow, ShowWindow, SW_HIDE};
    let prev = unsafe { GetForegroundWindow() }.0 as isize;
    std::thread::spawn(move || {
        let t0 = Instant::now();
        let mut hid = 0u32;
        let mut restored = 0u32;
        while t0.elapsed() < Duration::from_secs(8) {
            unsafe {
                if let Ok(h) = FindWindowW(PCWSTR::null(), &HSTRING::from(APP_TITLE)) {
                    if IsWindowVisible(h).as_bool() {
                        let _ = ShowWindow(h, SW_HIDE);
                        hid += 1;
                    }
                    let fg = GetForegroundWindow();
                    if fg == h && prev != 0 {
                        let _ = SetForegroundWindow(windows::Win32::Foundation::HWND(prev as *mut _));
                        restored += 1;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(app_dir().join("focus_guard.log")) {
            let _ = writeln!(f, "{} 系統匣啟動：隱藏視窗 {} 次，還回焦點 {} 次", now(), hid, restored);
        }
    });
}

fn main() -> eframe::Result {
    std::panic::set_hook(Box::new(|info| {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(app_dir().join("crash.log")) {
            let _ = writeln!(f, "{}  [{}] {}", now(), std::thread::current().name().unwrap_or("?"), info);
        }
    }));
    let start_hidden = std::env::args().any(|a| a == "--tray");
    // 自動更新的後半段，不能走下面的接手流程
    let mut args = std::env::args_os().skip_while(|a| a != "--finish-update").skip(1);
    if let Some(target) = args.next() {
        update::finish_update(std::path::Path::new(&target), start_hidden);
        return Ok(());
    }
    // 管理員模式：提升後的自己負責建立工作並啟動管理員版本
    if std::env::args().any(|a| a == "--install-admin-task") {
        let ok = admin::install_tasks();
        if let Err(e) = &ok {
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(app_dir().join("crash.log")) {
                let _ = writeln!(f, "{}  管理員工作建立失敗：{}", now(), e);
            }
        } else {
            admin::run_task(false);
        }
        return Ok(());
    }
    let want_admin = load_config().run_as_admin;
    let elevated = admin::is_elevated();
    if want_admin && !elevated && admin::run_task(start_hidden) {
        return Ok(()); // 已轉交給管理員版本
    }
    if !want_admin && elevated && !std::env::args().any(|a| a == "--no-deelevate") {
        admin::relaunch_normal(start_hidden); // 設定是一般權限，卻被提升執行：降回一般權限
        return Ok(());
    }
    if want_admin && elevated {
        std::thread::spawn(|| {
            let _ = admin::install_tasks(); // 每次啟動順便更新工作內容（程式搬位置、更新後路徑仍正確）
        });
    }
    takeover::take_over(); // 關掉原本執行中的程式再接手
    update::cleanup_old();
    set_app_user_model_id();
    if start_hidden {
        guard_focus_on_hidden_start();
    }
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).expect("icon");
    let saved = load_win_pos();
    let mut vb = egui::ViewportBuilder::default();
    vb = match saved {
        Some(p) => vb.with_inner_size([p.w, p.h]),
        None => vb.with_inner_size([940.0, 620.0]),
    };
    if start_hidden {
        // 縮在系統匣啟動：先放到螢幕外且不啟用，避免任何閃現或搶走焦點（遊戲中尤其重要）
        vb = vb.with_position([-32000.0, -32000.0]).with_active(false);
    } else if let Some(p) = saved {
        vb = vb.with_position([p.x, p.y]);
    }
    let opts = eframe::NativeOptions {
        viewport: vb
            .with_title(APP_TITLE)
            .with_app_id(APP_ID)
            .with_visible(!start_hidden)
            .with_icon(icon),
        ..Default::default()
    };
    // 視窗狀態檔以 APP_ID 區分，不會與其他 eframe 程式共用
    eframe::run_native(APP_ID, opts, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_lol_install_path() {
        let y = "a: 1\nproduct_install_full_path: \"F:/Riot Games/League of Legends\"\nb: 2";
        assert_eq!(install_path(y), Some(PathBuf::from("F:/Riot Games/League of Legends")));
        assert_eq!(install_path("a: 1"), None);
    }

    #[test]
    fn config_with_removed_fields_keeps_webhook() {
        let c: Config = serde_json::from_str(r#"{"webhook_url":"https://example.invalid/hook","overlay_enabled":true,"overlay_dy":0.16}"#).unwrap();
        assert_eq!(c.webhook_url, "https://example.invalid/hook");
    }

    #[test]
    fn riot_presence_mapping() {
        let mut u = Default::default();
        let lol = serde_json::json!({"product":"league_of_legends","state":"away","private":"IntcImdhbWVTdGF0dXNcIjogXCJob3N0aW5nX0tJV0lcIn0i"});
        assert_eq!(presence_cat(&lol, &mut u), Some(("league_of_legends".to_string(), 2)));
        let val = serde_json::json!({"product":"valorant","state":"chat","private":"eyJzZXNzaW9uTG9vcFN0YXRlIjogIklOR0FNRSJ9"});
        assert_eq!(presence_cat(&val, &mut u), Some(("valorant".to_string(), 5)));
        let mob = serde_json::json!({"product":"league_of_legends","state":"mobile","private":null});
        assert_eq!(presence_cat(&mob, &mut u), Some(("league_of_legends".to_string(), 0)));
        assert_eq!(presence_cat(&serde_json::json!({"product":"riot_client","state":"chat"}), &mut u), None);
    }

    #[test]
    fn old_config_applies_to_whole_computer() {
        let c: Config = serde_json::from_str("{}").unwrap();
        assert!(!c.guard_list_only && !c.chatter_list_only && c.chatter_on);
        assert_eq!(c.chatter_btn_on, [false, false, true, false, false]);
        assert_eq!(c.chatter_btn_ms, [50; 5]);
    }
}
