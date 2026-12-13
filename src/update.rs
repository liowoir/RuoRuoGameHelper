// 自動更新：查 GitHub 最新發布版，核對 SHA-256 後換掉自己再重新啟動。
// 只信任固定的倉庫、只走正常驗證憑證的 HTTPS；遊戲執行中不更新。
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

pub const REPO: &str = "liowoir/RuoRuoGameHelper";
const ASSET: &str = "RuoRuoGameHelper.exe";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub static AUTO: AtomicBool = AtomicBool::new(true);
static BUSY: AtomicBool = AtomicBool::new(false);
static STATUS: Mutex<String> = Mutex::new(String::new());
static GAMES: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn status() -> String {
    STATUS.lock().unwrap().clone()
}

fn set_status(s: impl Into<String>) {
    let s = s.into();
    // 結果留一份在 update.log，方便查有沒有更新成功
    if s != "檢查中…" {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(crate::app_dir().join("update.log")) {
            let _ = std::io::Write::write_all(&mut f, format!("{}  [{}] {}\n", crate::now(), VERSION, s).as_bytes());
        }
    }
    *STATUS.lock().unwrap() = s;
}

pub fn set_games(list: &[String]) {
    *GAMES.lock().unwrap() = list.to_vec();
}

fn gaming() -> bool {
    let games = GAMES.lock().unwrap().clone();
    let Ok(mut sys) = sysinfo::System::new() else { return true };
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    sys.processes().values().any(|p| {
        let n = p.name().to_string_lossy();
        n.eq_ignore_ascii_case("League of Legends.exe") || games.iter().any(|g| n.eq_ignore_ascii_case(g))
    })
}

fn parse_ver(t: &str) -> Option<(u32, u32, u32)> {
    let mut it = t.trim().trim_start_matches('v').split('.').map(|x| x.parse().ok());
    Some((it.next()??, it.next()??, it.next()??))
}

struct Release {
    tag: String,
    url: String,
    sha256: String,
}

fn client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .user_agent(concat!("RuoRuoGameHelper/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(120))
        .https_only(true)
        .build()
        .map_err(|e| e.to_string())
}

// 有比目前新的發布版才回傳
fn newer() -> Result<Option<Release>, String> {
    let r = client()?.get(format!("https://api.github.com/repos/{}/releases/latest", REPO)).send().map_err(|e| e.to_string())?;
    if r.status().as_u16() == 404 {
        return Ok(None);
    }
    if !r.status().is_success() {
        return Err(format!("GitHub HTTP {}", r.status()));
    }
    let v: serde_json::Value = r.json().map_err(|e| e.to_string())?;
    let tag = v["tag_name"].as_str().unwrap_or("").to_string();
    let latest = parse_ver(&tag).ok_or("版本號看不懂")?;
    if Some(latest) <= parse_ver(VERSION) {
        return Ok(None);
    }
    let asset = v["assets"].as_array().and_then(|a| a.iter().find(|x| x["name"].as_str() == Some(ASSET))).ok_or("發布版沒有執行檔")?;
    let url = asset["browser_download_url"].as_str().unwrap_or("").to_string();
    let sha256 = asset["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).ok_or("發布版沒有 SHA-256，不安裝")?.to_string();
    if !url.starts_with(&format!("https://github.com/{}/releases/download/", REPO)) {
        return Err("下載網址不在本專案內".into());
    }
    Ok(Some(Release { tag, url, sha256 }))
}

fn download(rel: &Release, dest: &Path) -> Result<(), String> {
    let r = client()?.get(&rel.url).send().map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("下載失敗 HTTP {}", r.status()));
    }
    let bytes = r.bytes().map_err(|e| e.to_string())?;
    let hex: String = Sha256::digest(&bytes).iter().map(|b| format!("{:02x}", b)).collect();
    if !hex.eq_ignore_ascii_case(&rel.sha256) || !bytes.starts_with(b"MZ") {
        return Err("下載的檔案核對不符，已放棄".into());
    }
    std::fs::write(dest, &bytes).map_err(|e| e.to_string())
}

// 換版不改名、不搬移原本的 exe：直接把新內容寫進同一個檔案，
// 釘選與捷徑認的還是同一個檔。執行中的 exe 寫不進去，所以由下載回來的新版代寫。
const HELPER_EXT: &str = "update.exe";

fn overwrite(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut f = std::fs::OpenOptions::new().write(true).truncate(true).open(target)?;
    std::io::Write::write_all(&mut f, bytes)?;
    f.sync_all()
}

// 寫失敗就把備份內容寫回去
fn install(src: &Path, target: &Path, wait: Duration) -> Result<(), String> {
    let new = std::fs::read(src).map_err(|e| e.to_string())?;
    let backup = std::fs::read(target).map_err(|e| e.to_string())?;
    std::fs::write(target.with_extension("old"), &backup).map_err(|e| e.to_string())?;
    let until = std::time::Instant::now() + wait;
    loop {
        match overwrite(target, &new) {
            Ok(()) => return Ok(()),
            // 舊程式還沒結束，檔案仍被佔用
            Err(_) if std::time::Instant::now() < until => std::thread::sleep(Duration::from_millis(300)),
            Err(e) => {
                if std::fs::read(target).is_ok_and(|now| now != backup) {
                    let _ = overwrite(target, &backup);
                }
                return Err(e.to_string());
            }
        }
    }
}

// --finish-update <原本的 exe> [--tray]：由新版的暫存檔執行
pub fn finish_update(target: &Path, tray: bool) {
    let r = std::env::current_exe().map_err(|e| e.to_string()).and_then(|me| install(&me, target, Duration::from_secs(60)));
    if let Err(e) = r {
        set_status(format!("更新失敗：{}", e));
    }
    let mut cmd = std::process::Command::new(target);
    if tray {
        cmd.arg("--tray");
    }
    let _ = cmd.spawn();
}

// 代寫的那一份可能還沒結束，刪不掉就過一下再試
pub fn cleanup_old() {
    let Ok(exe) = std::env::current_exe() else { return };
    std::thread::spawn(move || {
        for _ in 0..20 {
            let left = ["old", "new", HELPER_EXT].iter().filter(|x| {
                let p = exe.with_extension(x);
                let _ = std::fs::remove_file(&p);
                p.exists()
            });
            if left.count() == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
}

// 回傳 true 代表要稍後再試（遊戲中）
fn run_once() -> bool {
    set_status("檢查中…");
    let rel = match newer() {
        Ok(Some(r)) => r,
        Ok(None) => {
            set_status(format!("已是最新版（{}）", VERSION));
            return false;
        }
        Err(e) => {
            set_status(format!("檢查失敗：{}", e));
            return false;
        }
    };
    if gaming() {
        set_status(format!("有新版 {}，遊戲關閉後自動更新", rel.tag));
        return true;
    }
    set_status(format!("下載 {} 中…", rel.tag));
    let result = std::env::current_exe().map_err(|e| e.to_string()).and_then(|exe| {
        let new = exe.with_extension(HELPER_EXT);
        download(&rel, &new)?;
        if gaming() {
            return Err("遊戲剛啟動，稍後再換版".into());
        }
        let mut cmd = std::process::Command::new(&new);
        cmd.arg("--finish-update").arg(&exe);
        if !crate::main_window_visible() {
            cmd.arg("--tray");
        }
        cmd.spawn().map(|_| ()).map_err(|e| e.to_string())
    });
    match result {
        Ok(()) => {
            // 自己先結束，新版暫存檔才寫得進原本的檔案
            set_status(format!("換成 {}，重新啟動中…", rel.tag));
            crate::mouse::release_clip();
            std::process::exit(0);
        }
        Err(e) => set_status(format!("更新失敗：{}", e)),
    }
    false
}

pub fn check_now() {
    if BUSY.swap(true, Ordering::Relaxed) {
        return;
    }
    std::thread::spawn(|| {
        run_once();
        BUSY.store(false, Ordering::Relaxed);
    });
}

// 啟動 30 秒後檢查一次，之後每 6 小時；遇到遊戲中就 5 分鐘後再試
pub fn spawn_auto() {
    std::thread::spawn(|| {
        let mut wait = Duration::from_secs(30);
        loop {
            std::thread::sleep(wait);
            wait = Duration::from_secs(6 * 3600);
            if AUTO.load(Ordering::Relaxed) && !BUSY.swap(true, Ordering::Relaxed) {
                if run_once() {
                    wait = Duration::from_secs(300);
                }
                BUSY.store(false, Ordering::Relaxed);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(parse_ver("v1.0.10") > parse_ver("1.0.9"));
        assert_eq!(parse_ver("latest"), None);
    }

    #[test]
    fn installs_into_same_file() {
        let d = std::env::temp_dir().join(format!("rrgh_swap_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (cur, new, link) = (d.join("a.exe"), d.join("a.update.exe"), d.join("link"));
        std::fs::write(&cur, "old version").unwrap();
        std::fs::write(&new, "new").unwrap();
        std::fs::hard_link(&cur, &link).unwrap();
        install(&new, &cur, Duration::ZERO).unwrap();
        // 硬連結看得到新內容，代表寫的是同一個檔案
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(d.join("a.old")).unwrap(), "old version");
        // 沒有新檔時要保留原檔
        std::fs::remove_file(&new).unwrap();
        assert!(install(&new, &cur, Duration::ZERO).is_err());
        assert_eq!(std::fs::read_to_string(&cur).unwrap(), "new");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rc_version_matches_cargo() {
        assert!(include_str!("../app.rc").contains(&format!("\"{}.0\"", VERSION)));
    }
}
