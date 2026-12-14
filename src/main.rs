// 若若通用遊戲助手：滑鼠暴衝過濾、遊戲中鎖定滑鼠、LOL 邀請記錄與海克斯資料
#![windows_subsystem = "windows"]

mod augments;
mod overlay;
mod mouse;
mod champ;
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
    overlay_enabled: bool,
    overlay_dy: f32,
    guard_on: bool,
    clip_on: bool,
    max_jump: i64,
    clip_games: Vec<String>,
    // 套用範圍：false = 整個電腦，true = 僅限清單中的程式
    guard_list_only: bool,
    chatter_on: bool,
    chatter_ms: u32,
    chatter_list_only: bool,
    auto_update: bool,
    debug_log: bool,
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
            overlay_enabled: false,
            overlay_dy: 0.16,
            guard_on: true,
            clip_on: true,
            max_jump: 300,
            clip_games: vec!["League of Legends.exe".into()],
            guard_list_only: false,
            chatter_on: true,
            chatter_ms: 50,
            chatter_list_only: false,
            auto_update: true,
            debug_log: false,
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
    std::fs::read_to_string(config_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}
fn save_config(c: &Config) {
    if let Ok(s) = serde_json::to_string_pretty(c) {
        let _ = std::fs::write(config_path(), s);
    }
}

// 除錯資料（原始事件、遊戲畫面截圖）預設不寫入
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
        _ => 0x57F287,
    };
    let dash = |s: &str| if s.is_empty() { "-".to_string() } else { s.to_string() };
    let (title, who_label) = match r.kind.as_str() {
        "房間成員" => (if r.event == "joined_room" { "有人加入房間".to_string() } else { "有人離開房間".to_string() }, "成員"),
        "聊天" => (format!("聊天 · {}", dash(&r.mode)), "發話者"),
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
    let Ok(mut sys) = sysinfo::System::new() else { return None };
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    let mut dirs: Vec<PathBuf> = Vec::new();
    for p in sys.processes().values() {
        if p.name().to_string_lossy().eq_ignore_ascii_case("LeagueClientUx.exe") {
            if let Some(exe) = p.exe() {
                if let Some(d) = exe.parent() {
                    dirs.push(d.to_path_buf());
                }
            }
        }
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
            overlay::IN_GAME.store(newp == "InProgress", std::sync::atomic::Ordering::Relaxed);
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

    fn snapshot(&mut self) {
        if let Some(me) = api_get(&self.lock, "/lol-summoner/v1/current-summoner") {
            self.self_puuid = s(&me, "puuid");
            self.self_sid = s(&me, "summonerId");
        }
        if let Some(serde_json::Value::String(ph)) = api_get(&self.lock, "/lol-gameflow/v1/gameflow-phase") {
            overlay::IN_GAME.store(ph == "InProgress", std::sync::atomic::Ordering::Relaxed);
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
                let mut cx = Ctx { lock, shared: shared.clone(), cfg: cfg.clone(), egui: egui.clone(), seen: Default::default(), names: Default::default(), members: Default::default(), self_puuid: String::new(), self_sid: String::new(), conv_type: Default::default(), phase: String::new(), chat_buf: Vec::new() };
                conn_log(&format!("已連上客戶端 port {}", cx.lock.port));
                cx.snapshot();
                let mut last_poll = std::time::Instant::now();
                let mut polls_found = 0u32;
                let why;
                loop {
                    if last_poll.elapsed() >= Duration::from_secs(4) {
                        last_poll = std::time::Instant::now();
                        // 階段推播也可能漏掉（疊加層靠它判斷是否在遊戲中），一併校正
                        if let Some(ph) = api_get(&cx.lock, "/lol-gameflow/v1/gameflow-phase") {
                            if ph.as_str().is_some_and(|p| p != cx.phase) {
                                raw_log("/lol-gameflow/v1/gameflow-phase", "Poll", &ph);
                                cx.handle("/lol-gameflow/v1/gameflow-phase", "Poll", &ph, false);
                            }
                        }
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
    aug: augments::AugRef,
    aug_ui: augments::AugUi,
    hide_pending: Option<Instant>,
    ov_enabled: Arc<std::sync::atomic::AtomicBool>,
    ov_dy: Arc<Mutex<f32>>,
    last_pos: Option<WinPos>,
    pos_dirty_since: Option<Instant>,
    clip_add: String,
    running_exes: Vec<String>,
    lol_tab: usize,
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
    mouse::GUARD_LIST_ONLY.store(c.guard_list_only, Relaxed);
    mouse::CHATTER_ON.store(c.chatter_on, Relaxed);
    mouse::CHATTER_MS.store(c.chatter_ms.clamp(10, 200), Relaxed);
    mouse::CHATTER_LIST_ONLY.store(c.chatter_list_only, Relaxed);
    update::set_games(&c.clip_games);
    update::AUTO.store(c.auto_update, Relaxed);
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
            std::thread::spawn(move || worker(sh, c, e));
        }
        set_autostart(cfg.autostart);
        let tray = build_tray(&cc.egui_ctx);
        if tray.is_some() {
            spawn_minimize_to_tray(); // 沒有系統匣圖示時不收，避免視窗叫不回來
        }
        let aug = augments::init(&cc.egui_ctx);
        let ov_enabled = Arc::new(std::sync::atomic::AtomicBool::new(cfg.overlay_enabled));
        let ov_dy = Arc::new(Mutex::new(cfg.overlay_dy));
        overlay::spawn(aug.clone(), ov_enabled.clone(), ov_dy.clone());
        apply_mouse_cfg(&cfg);
        mouse::spawn();
        update::spawn_auto();
        let hide_pending = if tray.is_some() && std::env::args().any(|a| a == "--tray") { Some(Instant::now()) } else { None };
        Self { shared, cfg: cfg_ref, edit: cfg, _tray: tray, hide_pending, tab: 0, aug, aug_ui: Default::default(), ov_enabled, ov_dy, last_pos: None, pos_dirty_since: None, clip_add: String::new(), running_exes: Vec::new(), lol_tab: 0 }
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
        ui.horizontal(|ui| {
            ui.label("間隔門檻（毫秒）");
            changed |= ui.add(egui::Slider::new(&mut self.edit.chatter_ms, 10..=150)).changed();
        });
        ui.small("預設 50。還是會連點就調高；故意快速連按被吃掉就調低。左、右、中鍵與側鍵都適用。按住拖曳中途彈跳仍會讓拖曳中斷。");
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
        } else {
            ui.label("狀態：未鎖定");
        }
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
        self.ov_enabled.store(self.edit.overlay_enabled, std::sync::atomic::Ordering::Relaxed);
        *self.ov_dy.lock().unwrap() = self.edit.overlay_dy;
        set_autostart(self.edit.autostart);
        save_config(&self.edit);
        *self.cfg.lock().unwrap() = self.edit.clone();
    }

    fn draw(&mut self, ui: &mut egui::Ui) {
        ui.heading("若若通用遊戲助手");
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.tab, 0, "滑鼠");
            ui.selectable_value(&mut self.tab, 1, "LOL");
            ui.selectable_value(&mut self.tab, 2, "設定");
        });
        ui.separator();
        match self.tab {
            0 => {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| self.mouse_tab(ui));
            }
            1 => self.lol_page(ui),
            _ => self.general_tab(ui),
        }
    }

    fn general_tab(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        changed |= ui.checkbox(&mut self.edit.autostart, "開機自動執行（縮在系統匣）").changed();
        ui.small("按縮小或視窗右上角 X 只會收到系統匣；要完全結束請在系統匣圖示按右鍵 →「結束」。");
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
        changed |= ui.checkbox(&mut self.edit.debug_log, "記錄除錯資料（原始事件、遊戲畫面截圖；只在回報問題時開啟）").changed();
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
            ui.selectable_value(&mut self.lol_tab, 1, "海克斯查詢（國服）");
            ui.selectable_value(&mut self.lol_tab, 2, "LOL 設定");
        });
        ui.separator();
        match self.lol_tab {
            0 => {
                if !dmsg.is_empty() {
                    ui.label(dmsg);
                }
                self.invite_list(ui, &records);
            }
            1 => augments::show(ui, &self.aug, &mut self.aug_ui),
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
            changed |= ui.checkbox(&mut self.edit.overlay_enabled, "遊戲內三選一海克斯疊加（讀取螢幕畫面，使用風險自負）").changed();
            ui.horizontal(|ui| {
                ui.label("覆蓋層位置：卡片名稱上方");
                changed |= ui.add(egui::Slider::new(&mut self.edit.overlay_dy, 0.0..=0.5).fixed_decimals(2)).changed();
                ui.label("（螢幕高度比例）");
            });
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
    if let Some(alias) = std::env::args().skip_while(|a| a != "--champ-selftest").nth(1) {
        let out = match champ::load(&alias, "") {
            Ok(h) => format!("{}：{} 個海克斯有資料；1058={:?}\n", h.alias, h.augs.len(), h.augs.get(&1058).map(|x| (x.winrate, x.games))),
            Err(e) => format!("失敗：{}\n", e),
        };
        let _ = std::fs::create_dir_all(app_dir().join("overlay_debug"));
        let _ = std::fs::write(app_dir().join("overlay_debug").join("champ_selftest.txt"), out);
        return Ok(());
    }
    if std::env::args().any(|a| a == "--ocr-selftest") {
        let c: augments::Cache = std::fs::read_to_string(app_dir().join("augments_cache.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        overlay::selftest(&c);
        return Ok(());
    }
    let start_hidden = std::env::args().any(|a| a == "--tray");
    // 自動更新的後半段，不能走下面的接手流程
    let mut args = std::env::args_os().skip_while(|a| a != "--finish-update").skip(1);
    if let Some(target) = args.next() {
        update::finish_update(std::path::Path::new(&target), start_hidden);
        return Ok(());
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
    fn old_config_applies_to_whole_computer() {
        let c: Config = serde_json::from_str("{}").unwrap();
        assert!(!c.guard_list_only && !c.chatter_list_only && c.chatter_on);
        assert_eq!(c.chatter_ms, 50);
    }
}
