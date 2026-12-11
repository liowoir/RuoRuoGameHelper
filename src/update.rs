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

// 執行中的 exe 不能覆蓋但可以改名：現行 → .old，.new → 現行；失敗就還原
fn swap(cur: &Path, new: &Path) -> Result<(), String> {
    let old = cur.with_extension("old");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(cur, &old).map_err(|e| e.to_string())?;
    if let Err(e) = std::fs::rename(new, cur) {
        let _ = std::fs::rename(&old, cur);
        return Err(e.to_string());
    }
    Ok(())
}

pub fn cleanup_old() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(exe.with_extension("old"));
        let _ = std::fs::remove_file(exe.with_extension("new"));
    }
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
        let new = exe.with_extension("new");
        download(&rel, &new)?;
        if gaming() {
            return Err("遊戲剛啟動，稍後再換版".into());
        }
        swap(&exe, &new)?;
        // 新程式啟動後會通知這一份結束
        let mut cmd = std::process::Command::new(&exe);
        if !crate::main_window_visible() {
            cmd.arg("--tray");
        }
        cmd.spawn().map(|_| ()).map_err(|e| e.to_string())
    });
    match result {
        Ok(()) => set_status(format!("已換成 {}，重新啟動中…", rel.tag)),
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
    fn swaps_files() {
        let d = std::env::temp_dir().join(format!("rrgh_swap_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (cur, new) = (d.join("a.exe"), d.join("a.new"));
        std::fs::write(&cur, "old").unwrap();
        std::fs::write(&new, "new").unwrap();
        swap(&cur, &new).unwrap();
        assert_eq!(std::fs::read_to_string(&cur).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(d.join("a.old")).unwrap(), "old");
        // 沒有新檔時要保留原檔
        assert!(swap(&cur, &new).is_err());
        assert_eq!(std::fs::read_to_string(&cur).unwrap(), "new");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rc_version_matches_cargo() {
        assert!(include_str!("../app.rc").contains(&format!("\"{}.0\"", VERSION)));
    }
}
