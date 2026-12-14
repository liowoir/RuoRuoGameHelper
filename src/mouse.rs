// 滑鼠輔助：
// 1. 暴衝過濾：實體滑鼠單筆移動距離大得不合理就丟掉。
//    - 一般門檻 MAX_JUMP；擋到一筆後 BURST_MS 毫秒內門檻降為 BURST_JUMP，把同一串殘餘暴衝也擋掉
//    - 程式注入的輸入（遠端桌面等）一律不擋；hook 內不做 I/O
// 2. 遊戲中鎖定滑鼠：清單中的遊戲（預設 LOL）視窗在最前面時，把游標限制在遊戲畫面內；切走或縮小就放開。
// 3. 防止連點：同一顆按鍵放開後極短時間內又按下，視為微動彈跳，連同對應的放開一起丟掉。
//    暴衝過濾與防止連點可各自選擇套用在整個電腦，或只在清單中的程式於最前面時。
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

pub static GUARD_ON: AtomicBool = AtomicBool::new(true);
pub static CLIP_ON: AtomicBool = AtomicBool::new(true);
pub static MAX_JUMP: AtomicI64 = AtomicI64::new(300);
const BURST_JUMP: i64 = 120;
const BURST_MS: u64 = 250;

pub static BLOCKED: AtomicU64 = AtomicU64::new(0);
pub static EPISODES: AtomicU64 = AtomicU64::new(0);
pub static CLIPPING: AtomicBool = AtomicBool::new(false);

// 套用範圍：true = 僅限清單中的程式
pub static GUARD_LIST_ONLY: AtomicBool = AtomicBool::new(false);
pub static CHATTER_LIST_ONLY: AtomicBool = AtomicBool::new(false);
// 最前面是不是清單中的程式（每 20ms 更新，hook 只讀這個值）
static FG_IN_LIST: AtomicBool = AtomicBool::new(false);

pub static CHATTER_ON: AtomicBool = AtomicBool::new(true);
pub static CHATTER_MS: AtomicU32 = AtomicU32::new(50);
pub static CHATTER_BLOCKED: AtomicU64 = AtomicU64::new(0);

fn in_scope(list_only: &AtomicBool) -> bool {
    !list_only.load(Ordering::Relaxed) || FG_IN_LIST.load(Ordering::Relaxed)
}

const BUTTON_NAMES: [&str; 5] = ["左鍵", "右鍵", "中鍵", "側鍵1", "側鍵2"];

#[derive(Clone, Copy)]
struct Button {
    last_up: Option<u32>,
    eat_up: bool,
}

struct Chatter([Button; 5]);

impl Chatter {
    const fn new() -> Self {
        Chatter([Button { last_up: None, eat_up: false }; 5])
    }

    // 回傳 Some(距上次放開的毫秒數) 代表這個事件要丟掉；time 是系統給的毫秒計數，會繞回
    fn event(&mut self, i: usize, down: bool, time: u32, limit: u32, active: bool) -> Option<u32> {
        let b = &mut self.0[i];
        if down {
            let gap = time.wrapping_sub(b.last_up?);
            b.eat_up = active && gap < limit;
            b.eat_up.then_some(gap)
        } else {
            // 被丟掉的按下，它的放開也要丟（不論範圍是否剛好改變）
            let eat = std::mem::take(&mut b.eat_up);
            b.last_up = Some(time);
            eat.then_some(0)
        }
    }
}

static CHATTER: Mutex<Chatter> = Mutex::new(Chatter::new());

// 滑鼠按鍵訊息 → (按鍵編號, 是否按下)
fn button_of(msg: u32, mouse_data: u32) -> Option<(usize, bool)> {
    let x = if (mouse_data >> 16) == 2 { 4 } else { 3 };
    Some(match msg {
        WM_LBUTTONDOWN => (0, true),
        WM_LBUTTONUP => (0, false),
        WM_RBUTTONDOWN => (1, true),
        WM_RBUTTONUP => (1, false),
        WM_MBUTTONDOWN => (2, true),
        WM_MBUTTONUP => (2, false),
        WM_XBUTTONDOWN => (x, true),
        WM_XBUTTONUP => (x, false),
        _ => return None,
    })
}

// 目前要鎖定的遊戲視窗與畫面區域，給 hook 在每筆移動生效前檢查（0 = 沒有鎖定）
static LOCK_HWND: AtomicIsize = AtomicIsize::new(0);
static LOCK_RECT: [AtomicI32; 4] = [AtomicI32::new(0), AtomicI32::new(0), AtomicI32::new(0), AtomicI32::new(0)];

// 系統或遊戲隨時可能解除 ClipCursor；在滑鼠移動「生效之前」補回去，游標就不會先跑出去再被拉回
// 回傳 true 代表這筆移動已由我們改放到邊界內，原事件要丟掉
unsafe fn hold_inside(pt: POINT) -> bool {
    let h = LOCK_HWND.load(Ordering::Relaxed);
    if h == 0 || GetForegroundWindow().0 as isize != h {
        return false;
    }
    let [l, t, r, b] = [0, 1, 2, 3].map(|i| LOCK_RECT[i].load(Ordering::Relaxed));
    let mut c = RECT::default();
    if GetClipCursor(&mut c).is_ok() && c.left >= l && c.top >= t && c.right <= r && c.bottom <= b {
        return false; // 限制仍有效，Windows 自己會擋在邊界
    }
    let _ = ClipCursor(Some(&RECT { left: l, top: t, right: r, bottom: b }));
    if pt.x >= l && pt.x < r && pt.y >= t && pt.y < b {
        return false;
    }
    let _ = SetCursorPos(pt.x.clamp(l, r - 1), pt.y.clamp(t, b - 1));
    true
}

struct HookState {
    last_ok: Option<POINT>,
    burst_until: Option<Instant>,
    last_block: Option<Instant>,
}
static STATE: Mutex<HookState> = Mutex::new(HookState { last_ok: None, burst_until: None, last_block: None });
static LOG_TX: OnceLock<Mutex<Sender<String>>> = OnceLock::new();

fn log(s: String) {
    if let Some(tx) = LOG_TX.get() {
        if let Ok(tx) = tx.lock() {
            let _ = tx.send(format!("{}  {}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"), s));
        }
    }
}

fn dist(a: POINT, b: POINT) -> i64 {
    ((a.x - b.x).abs() + (a.y - b.y).abs()) as i64
}

unsafe extern "system" fn hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 {
        let s = &*(lp.0 as *const MSLLHOOKSTRUCT);
        if s.flags & LLMHF_INJECTED == 0 {
            if let Some((i, down)) = button_of(wp.0 as u32, s.mouseData) {
                let on = CHATTER_ON.load(Ordering::Relaxed) && in_scope(&CHATTER_LIST_ONLY);
                let dropped = CHATTER.try_lock().ok().and_then(|mut c| c.event(i, down, s.time, CHATTER_MS.load(Ordering::Relaxed), on));
                if let Some(gap) = dropped {
                    if down {
                        CHATTER_BLOCKED.fetch_add(1, Ordering::Relaxed);
                        log(format!("擋下連點：{}（放開後 {}ms 又按下）", BUTTON_NAMES[i], gap));
                    }
                    return LRESULT(1);
                }
            }
        }
    }
    if code >= 0 && wp.0 as u32 == WM_MOUSEMOVE && GUARD_ON.load(Ordering::Relaxed) && in_scope(&GUARD_LIST_ONLY) {
        let s = &*(lp.0 as *const MSLLHOOKSTRUCT);
        if s.flags & LLMHF_INJECTED == 0 {
            // 只管實體滑鼠
            let mut cur = POINT::default();
            let _ = GetCursorPos(&mut cur);
            if let Ok(mut st) = STATE.try_lock() {
                let mut d = dist(s.pt, cur);
                if let Some(l) = st.last_ok {
                    d = d.min(dist(s.pt, l));
                }
                let now = Instant::now();
                let in_burst = st.burst_until.map(|t| now < t).unwrap_or(false);
                let limit = if in_burst { BURST_JUMP } else { MAX_JUMP.load(Ordering::Relaxed) };
                if d > limit {
                    if st.last_block.map(|t| now.duration_since(t) > Duration::from_secs(1)).unwrap_or(true) {
                        let n = EPISODES.fetch_add(1, Ordering::Relaxed) + 1;
                        log(format!("擋下暴衝 #{}", n));
                    }
                    BLOCKED.fetch_add(1, Ordering::Relaxed);
                    st.last_block = Some(now);
                    st.burst_until = Some(now + Duration::from_millis(BURST_MS));
                    log(format!("  擋 ({},{}) 距離{} 門檻{}", s.pt.x, s.pt.y, d, limit));
                    return LRESULT(1); // 丟掉這筆
                }
                if d > 150 {
                    log(format!("  放行(接近門檻) 距離{}", d));
                }
                st.last_ok = Some(s.pt);
            }
        }
    }
    if code >= 0 && wp.0 as u32 == WM_MOUSEMOVE && hold_inside((*(lp.0 as *const MSLLHOOKSTRUCT)).pt) {
        return LRESULT(1);
    }
    CallNextHookEx(None, code, wp, lp)
}

fn log_dir() -> std::path::PathBuf {
    let d = crate::app_dir().join("mouse_guard");
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn spawn() {
    // 記錄寫檔執行緒
    let (tx, rx) = channel::<String>();
    let _ = LOG_TX.set(Mutex::new(tx));
    std::thread::spawn(move || {
        while let Ok(first) = rx.recv() {
            let path = log_dir().join(format!("guard_{}.log", chrono::Local::now().format("%Y%m%d")));
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(f, "{}", first);
                while let Ok(more) = rx.try_recv() {
                    let _ = writeln!(f, "{}", more);
                }
            }
        }
    });

    // hook 執行緒（需要訊息迴圈）
    std::thread::spawn(|| unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        let hinst = GetModuleHandleW(PCWSTR::null()).ok();
        match SetWindowsHookExW(WH_MOUSE_LL, Some(hook), hinst.map(|h| h.into()), 0) {
            Ok(_) => log(format!("===== 過濾器啟動門檻 {}px／發作中 {}px（{}ms）=====", MAX_JUMP.load(Ordering::Relaxed), BURST_JUMP, BURST_MS)),
            Err(e) => {
                log(format!("hook 安裝失敗 {}", e));
                return;
            }
        }
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {}
    });

    // 遊戲中鎖定滑鼠
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_millis(20));
        // 就算沒開鎖定，也要知道最前面是不是清單中的程式（套用範圍用）
        let found = game_client_rect();
        FG_IN_LIST.store(found.is_some(), Ordering::Relaxed);
        let target = if CLIP_ON.load(Ordering::Relaxed) { found } else { None };
        unsafe {
            match target {
                Some(r) => {
                    // Windows 會在某些情況重設限制，所以持續套用；移動中的補救由 hook 立即處理
                    for (a, v) in LOCK_RECT.iter().zip([r.left, r.top, r.right, r.bottom]) {
                        a.store(v, Ordering::Relaxed);
                    }
                    LOCK_HWND.store(GetForegroundWindow().0 as isize, Ordering::Relaxed);
                    let _ = ClipCursor(Some(&r));
                    if !CLIPPING.swap(true, Ordering::Relaxed) {
                        let name = CLIP_TARGET.lock().map(|t| t.clone()).unwrap_or_default();
                        log(format!("鎖定滑鼠：{}（{}x{}）", name, r.right - r.left, r.bottom - r.top));
                    }
                }
                None => {
                    LOCK_HWND.store(0, Ordering::Relaxed);
                    if CLIPPING.swap(false, Ordering::Relaxed) {
                        let _ = ClipCursor(None);
                        log("放開滑鼠".to_string());
                    }
                }
            }
        }
    });
}

// 要鎖定滑鼠的遊戲（執行檔名稱，小寫）
pub static CLIP_GAMES: Mutex<Vec<String>> = Mutex::new(Vec::new());
// 目前鎖定中的遊戲（顯示用）
pub static CLIP_TARGET: Mutex<String> = Mutex::new(String::new());

pub fn set_clip_games(list: &[String]) {
    let v: Vec<String> = list.iter().map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
    *CLIP_GAMES.lock().unwrap() = v;
}

// 視窗所屬程式的執行檔名稱（例如 "League of Legends.exe"）
fn window_exe(h: HWND) -> Option<(u32, String)> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let ph = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(ph, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(ph);
        if !ok {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        let name = full.rsplit(['\\', '/']).next().unwrap_or("").to_string();
        Some((pid, name))
    }
}

// 目前有視窗的程式（給設定頁挑選用；只列執行檔名稱，不讀視窗標題內容）
pub fn running_exes() -> Vec<String> {
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> windows::core::BOOL {
        let v = &mut *(lp.0 as *mut Vec<HWND>);
        if IsWindowVisible(h).as_bool() && GetWindow(h, GW_OWNER).map(|o| o.0.is_null()).unwrap_or(true) {
            let mut r = RECT::default();
            if GetWindowRect(h, &mut r).is_ok() && r.right - r.left >= 300 && r.bottom - r.top >= 200 {
                v.push(h);
            }
        }
        true.into()
    }
    let mut hs: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut hs as *mut _ as isize));
    }
    let me = std::process::id();
    let skip = ["explorer.exe", "applicationframehost.exe", "textinputhost.exe", "systemsettings.exe", "shellexperiencehost.exe", "searchhost.exe", "startmenuexperiencehost.exe"];
    let mut out: Vec<String> = hs
        .into_iter()
        .filter_map(window_exe)
        .filter(|(pid, n)| *pid != me && !skip.contains(&n.to_lowercase().as_str()))
        .map(|(_, n)| n)
        .collect();
    out.sort_by_key(|s| s.to_lowercase());
    out.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    out
}

// 清單中的遊戲視窗在最前面、沒縮小時，回傳它的畫面區域（螢幕座標）
fn game_client_rect() -> Option<RECT> {
    unsafe {
        let h = GetForegroundWindow();
        if h.0.is_null() || !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
            return None;
        }
        let games = CLIP_GAMES.lock().ok()?.clone();
        if games.is_empty() {
            return None;
        }
        // LOL 遊戲視窗用視窗類別判斷最可靠（受保護程式可能查不到執行檔）
        let riot = FindWindowW(w!("RiotWindowClass"), PCWSTR::null()).ok() == Some(h);
        let name = if riot && games.iter().any(|g| g == "league of legends.exe") {
            "League of Legends.exe".to_string()
        } else {
            static SEEN: Mutex<Option<(isize, u32, String)>> = Mutex::new(None);
            let mut seen = SEEN.lock().ok()?;
            let mut owner = 0u32;
            GetWindowThreadProcessId(h, Some(&mut owner));
            if !matches!(&*seen, Some((w, p, _)) if *w == h.0 as isize && *p == owner) {
                let (pid, n) = window_exe(h)?;
                *seen = Some((h.0 as isize, pid, n));
            }
            let (pid, n) = seen.as_ref().map(|(_, p, n)| (*p, n.clone()))?;
            if pid == std::process::id() || !games.contains(&n.to_lowercase()) {
                return None;
            }
            n
        };
        if let Ok(mut t) = CLIP_TARGET.lock() {
            if *t != name {
                *t = name;
            }
        }
        let mut r = RECT::default();
        GetClientRect(h, &mut r).ok()?;
        let mut tl = POINT { x: r.left, y: r.top };
        let mut br = POINT { x: r.right, y: r.bottom };
        if !ClientToScreen(h, &mut tl).as_bool() || !ClientToScreen(h, &mut br).as_bool() {
            return None;
        }
        if br.x - tl.x < 200 || br.y - tl.y < 200 {
            return None;
        }
        Some(RECT { left: tl.x, top: tl.y, right: br.x, bottom: br.y })
    }
}

pub fn release_clip() {
    LOCK_HWND.store(0, Ordering::Relaxed);
    if CLIPPING.swap(false, Ordering::Relaxed) {
        unsafe {
            let _ = ClipCursor(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_bounce_and_its_release() {
        let mut c = Chatter::new();
        assert_eq!(c.event(0, true, 1000, 50, true), None);
        assert_eq!(c.event(0, false, 1080, 50, true), None);
        assert_eq!(c.event(0, true, 1090, 50, true), Some(10));
        assert!(c.event(0, false, 1095, 50, true).is_some());
        // 連續彈跳：以最後一次放開起算
        assert_eq!(c.event(0, true, 1120, 50, true), Some(25));
        assert!(c.event(0, false, 1125, 50, true).is_some());
        // 正常的雙擊放行
        assert_eq!(c.event(0, true, 1225, 50, true), None);
        assert_eq!(c.event(0, false, 1300, 50, true), None);
    }

    #[test]
    fn buttons_scope_and_wraparound() {
        let mut c = Chatter::new();
        assert_eq!(c.event(0, false, u32::MAX - 5, 50, true), None);
        assert_eq!(c.event(1, true, 3, 50, true), None); // 另一顆按鍵不受影響
        assert_eq!(c.event(0, true, 3, 50, true), Some(9)); // 計數繞回
        // 範圍在按住時改變，對應的放開仍要丟
        assert!(c.event(0, false, 8, 50, false).is_some());
        assert_eq!(c.event(0, true, 10, 50, false), None); // 不在範圍內就不擋
        assert_eq!(c.event(0, false, 20, 50, false), None);
    }
}
