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
// 每顆按鍵各自設定：是否防連點、間隔門檻（毫秒）；左、右、中、側1、側2
pub static CHATTER_BTN_ON: [AtomicBool; 5] = [AtomicBool::new(false), AtomicBool::new(false), AtomicBool::new(true), AtomicBool::new(false), AtomicBool::new(false)];
pub static CHATTER_BTN_MS: [AtomicU32; 5] = [AtomicU32::new(50), AtomicU32::new(50), AtomicU32::new(50), AtomicU32::new(50), AtomicU32::new(50)];
pub static CHATTER_BLOCKED: AtomicU64 = AtomicU64::new(0);

fn in_scope(list_only: &AtomicBool) -> bool {
    !list_only.load(Ordering::Relaxed) || FG_IN_LIST.load(Ordering::Relaxed)
}

pub const BUTTON_NAMES: [&str; 5] = ["左鍵", "右鍵", "中鍵", "側鍵1", "側鍵2"];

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
                let on = CHATTER_ON.load(Ordering::Relaxed) && CHATTER_BTN_ON[i].load(Ordering::Relaxed) && in_scope(&CHATTER_LIST_ONLY);
                let dropped = CHATTER.try_lock().ok().and_then(|mut c| c.event(i, down, s.time, CHATTER_BTN_MS[i].load(Ordering::Relaxed), on));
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
        let mut kb = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_hook), hinst.map(|h| h.into()), 0) {
            Ok(h) => {
                log(format!("鍵盤 hook 啟動（{}）", if crate::admin::is_elevated() { "管理員權限" } else { "一般權限" }));
                Some(h)
            }
            Err(e) => {
                log(format!("鍵盤 hook 安裝失敗 {}", e));
                None
            }
        };
        // 低階 hook 是「最後安裝的先看到」。vmconnect 這類程式在取得鍵盤時才裝自己的 hook，
        // 會排在我們前面把按鍵吃掉；所以鎖定期間定期重裝，讓我們永遠排在最前面。
        SetTimer(None, 0, 300, None);
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            if m.message == WM_TIMER && CLIPPING.load(Ordering::Relaxed) {
                if let Some(old) = kb.take() {
                    let _ = UnhookWindowsHookEx(old);
                }
                kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_hook), hinst.map(|h| h.into()), 0).ok();
            }
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    });

    spawn_raw_keys();

    // 遊戲中鎖定滑鼠
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_millis(20));
        static LAST_DIAG: Mutex<Option<(Instant, u64, u64)>> = Mutex::new(None);
        if CLIPPING.load(Ordering::Relaxed) {
            if let Ok(mut d) = LAST_DIAG.lock() {
                let (r, k) = (EV_RAW.load(Ordering::Relaxed), EV_HOOK.load(Ordering::Relaxed));
                if d.map(|(t, ..)| t.elapsed() >= Duration::from_secs(1)).unwrap_or(true) {
                    if d.map(|(_, a, b)| (a, b) != (r, k)).unwrap_or(false) {
                        log(format!("  鎖定中累計按鍵事件 raw={} hook={}", r, k));
                    }
                    *d = Some((Instant::now(), r, k));
                }
            }
        }
        // 就算沒開鎖定，也要知道最前面是不是清單中的程式（套用範圍用）
        let found = game_client_rect();
        FG_IN_LIST.store(found.is_some(), Ordering::Relaxed);
        // 解鎖後只在同一個視窗仍在最前面時維持；切走就清掉，切回來會重新鎖定
        let fg = unsafe { GetForegroundWindow().0 as isize };
        let un = UNLOCKED_HWND.load(Ordering::Relaxed);
        if un != 0 && fg != un {
            UNLOCKED_HWND.store(0, Ordering::Relaxed);
        }
        let target = if CLIP_ON.load(Ordering::Relaxed) && !(un != 0 && fg == un) { found } else { None };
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

// 「只鎖畫面區」的程式（預設空：整個視窗都可以移動，選單與工具列碰得到）
pub static INNER_GAMES: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn set_inner_games(list: &[String]) {
    *INNER_GAMES.lock().unwrap() = list.iter().map(|s| s.trim().to_lowercase()).collect();
}

pub fn set_clip_games(list: &[String]) {
    let v: Vec<String> = list.iter().map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
    *CLIP_GAMES.lock().unwrap() = v;
}

// 視窗所屬程式的執行檔名稱（例如 "League of Legends.exe"）
pub fn window_exe(h: HWND) -> Option<(u32, String)> {
    // 不可 OpenProcess：視窗可能屬於 Riot／Vanguard 保護的程式（原因見 procs.rs）
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    if pid == 0 {
        return None;
    }
    Some((pid, crate::procs::name_of(pid)?))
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

// 找第一個看得見、類別名稱相符的子視窗（只讀視窗類別，不碰其他程式）
unsafe fn find_child(parent: HWND, class: &str) -> Option<HWND> {
    struct Ctx {
        class: Vec<u16>,
        found: Option<HWND>,
    }
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> windows::core::BOOL {
        let c = unsafe { &mut *(lp.0 as *mut Ctx) };
        let mut buf = [0u16; 64];
        let n = unsafe { GetClassNameW(h, &mut buf) }.max(0) as usize;
        if buf[..n] == c.class[..] && unsafe { IsWindowVisible(h) }.as_bool() {
            c.found = Some(h);
            return false.into();
        }
        true.into()
    }
    let mut ctx = Ctx { class: class.encode_utf16().collect(), found: None };
    let _ = unsafe { EnumChildWindows(Some(parent), Some(cb), LPARAM(&mut ctx as *mut _ as isize)) };
    ctx.found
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
        // Hyper-V 連線視窗：只鎖遠端畫面區（IHWindowClass），不含選單、工具列與狀態列
        let is_vm = CLIP_TARGET.lock().map(|t| t.eq_ignore_ascii_case("vmconnect.exe")).unwrap_or(false)
            && INNER_GAMES.lock().map(|l| l.iter().any(|g| g == "vmconnect.exe")).unwrap_or(false);
        let h = if is_vm { find_child(h, "IHWindowClass").unwrap_or(h) } else { h };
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

// ---------- 鎖定中的解鎖方式 ----------
// 用 Raw Input 直接收實體鍵盤事件：遊戲或其他程式就算吃掉按鍵、攔截或轉移，這裡仍然看得到。
// 解鎖後維持到「切到別的視窗、再切回來」才會重新鎖定。
pub static UNLOCK_HK_ON: AtomicBool = AtomicBool::new(true);
pub static UNLOCK_WIN_ON: AtomicBool = AtomicBool::new(true);
// 快捷鍵清單：(修飾鍵 bit0 Ctrl、bit1 Alt、bit2 Shift, 主鍵 vk)，任何一組符合都解鎖
static HOTKEYS: Mutex<Vec<(u32, u32)>> = Mutex::new(Vec::new());
// 緊急解鎖：固定 Ctrl+Alt+Shift+Esc，不受任何設定影響（設定壞掉、快捷鍵清單清空也一定有效）
pub const EMERGENCY_TEXT: &str = "Ctrl+Alt+Shift+Esc";
// 錄製快捷鍵：開啟後下一個組合鍵會存進 REC_RESULT，而不是觸發解鎖
pub static RECORDING: AtomicBool = AtomicBool::new(false);
static REC_RESULT: Mutex<Option<String>> = Mutex::new(None);

pub fn take_recorded() -> Option<String> {
    REC_RESULT.lock().ok().and_then(|mut r| r.take())
}
// 已被解鎖的視窗（0 = 沒有）；最前面換成別的視窗就清掉
static UNLOCKED_HWND: AtomicIsize = AtomicIsize::new(0);
static MODS_HELD: AtomicU32 = AtomicU32::new(0);

pub fn unlocked() -> bool {
    UNLOCKED_HWND.load(Ordering::Relaxed) != 0
}

// 特殊鍵名稱 ↔ 虛擬鍵碼
const SPECIAL_KEYS: [(&str, u32); 12] = [
    ("PAUSE", 0x13), ("SCROLLLOCK", 0x91), ("INSERT", 0x2D), ("DELETE", 0x2E), ("HOME", 0x24), ("END", 0x23),
    ("PAGEUP", 0x21), ("PAGEDOWN", 0x22), ("ESC", 0x1B), ("SPACE", 0x20), ("TAB", 0x09), ("BACKSPACE", 0x08),
];

fn key_name(vk: u32) -> Option<String> {
    match vk {
        0x30..=0x39 | 0x41..=0x5A => Some((vk as u8 as char).to_string()),
        0x70..=0x7B => Some(format!("F{}", vk - 0x6F)),
        _ => SPECIAL_KEYS.iter().find(|(_, v)| *v == vk).map(|(n, _)| {
            let mut c = n.chars();
            c.next().map(|f| f.to_string() + &c.as_str().to_lowercase()).unwrap_or_default()
        }),
    }
}

// 不加修飾鍵也能當快捷鍵的主鍵（不會誤吃正常輸入）：F1–F12、Pause、ScrollLock
fn standalone_ok(vk: u32) -> bool {
    matches!(vk, 0x70..=0x7B | 0x13 | 0x91)
}

fn format_hotkey(mods: u32, vk: u32) -> Option<String> {
    let name = key_name(vk)?;
    let mut parts: Vec<String> = Vec::new();
    if mods & 1 != 0 { parts.push("Ctrl".into()); }
    if mods & 2 != 0 { parts.push("Alt".into()); }
    if mods & 4 != 0 { parts.push("Shift".into()); }
    parts.push(name);
    (mods != 0 || standalone_ok(vk)).then(|| parts.join("+"))
}

// "Ctrl+Alt+Q" → (修飾鍵, 虛擬鍵碼)；沒有修飾鍵時只允許 F1–F12、Pause、ScrollLock
pub fn parse_hotkey(s: &str) -> Option<(u32, u32)> {
    let (mut mods, mut vk) = (0u32, None);
    for p in s.split('+').map(|p| p.trim().to_uppercase()) {
        match p.as_str() {
            "CTRL" | "CONTROL" => mods |= 1,
            "ALT" => mods |= 2,
            "SHIFT" => mods |= 4,
            _ if vk.is_some() => return None,
            k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => vk = Some(k.as_bytes()[0] as u32),
            k if k.starts_with('F') && k[1..].parse::<u32>().is_ok() => {
                let n: u32 = k[1..].parse().ok()?;
                if !(1..=12).contains(&n) {
                    return None;
                }
                vk = Some(0x6F + n);
            }
            k => vk = Some(SPECIAL_KEYS.iter().find(|(n, _)| *n == k)?.1),
        }
    }
    let v = vk?;
    (mods != 0 || standalone_ok(v)).then_some((mods, v))
}

pub fn set_unlock_hotkeys(list: &[String]) {
    if let Ok(mut h) = HOTKEYS.lock() {
        *h = list.iter().filter_map(|s| parse_hotkey(s)).collect();
    }
}

// 立刻放開目前的鎖定
fn unlock_now(why: &str) {
    let h = LOCK_HWND.load(Ordering::Relaxed);
    if h == 0 {
        return;
    }
    UNLOCKED_HWND.store(h, Ordering::Relaxed);
    LOCK_HWND.store(0, Ordering::Relaxed);
    unsafe {
        let _ = ClipCursor(None);
    }
    log(format!("解除鎖定：{}（切到其他視窗再切回來才會重新鎖定）", why));
}

// 診斷：鎖定中各來源收到幾筆按鍵事件（只算數量，不記錄內容）
static EV_RAW: AtomicU64 = AtomicU64::new(0);
static EV_HOOK: AtomicU64 = AtomicU64::new(0);

fn on_key(vk: u16, down: bool, src: &str) {
    if LOCK_HWND.load(Ordering::Relaxed) != 0 {
        (if src == "raw" { &EV_RAW } else { &EV_HOOK }).fetch_add(1, Ordering::Relaxed);
        if matches!(vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5) {
            log(format!("  鎖定中 {} 按鍵 vk=0x{:02X} {}", src, vk, if down { "按下" } else { "放開" }));
        }
    }
    let bit = match vk {
        0x10 | 0xA0 | 0xA1 => 4,
        0x11 | 0xA2 | 0xA3 => 1,
        0x12 | 0xA4 | 0xA5 => 2,
        _ => 0,
    };
    if bit != 0 {
        if down {
            MODS_HELD.fetch_or(bit, Ordering::Relaxed);
        } else {
            MODS_HELD.fetch_and(!bit, Ordering::Relaxed);
        }
        return;
    }
    if !down {
        return;
    }
    let mods = MODS_HELD.load(Ordering::Relaxed);
    // 錄製中：把這個組合鍵存起來，不觸發任何解鎖
    if RECORDING.load(Ordering::Relaxed) {
        if vk != 0x5B && vk != 0x5C {
            if let Some(s) = format_hotkey(mods, vk as u32) {
                if let Ok(mut r) = REC_RESULT.lock() {
                    *r = Some(s);
                }
                RECORDING.store(false, Ordering::Relaxed);
            }
        }
        return;
    }
    // 緊急解鎖：固定組合，永遠有效
    if vk == 0x1B && mods == 7 {
        log("收到緊急解鎖組合".to_string());
        unlock_now("緊急解鎖");
        return;
    }
    // 來源重複（Raw Input 與鍵盤 hook 都會送進來）沒關係：解鎖本身可重複執行
    if (vk == 0x5B || vk == 0x5C) && UNLOCK_WIN_ON.load(Ordering::Relaxed) {
        log(format!("收到 Win 鍵（{}，{}）", src, if LOCK_HWND.load(Ordering::Relaxed) != 0 { "鎖定中" } else { "未鎖定" }));
        unlock_now("按下 Win 鍵");
    } else if UNLOCK_HK_ON.load(Ordering::Relaxed) && HOTKEYS.lock().map(|h| h.contains(&(mods, vk as u32))).unwrap_or(false) {
        log(format!("收到解鎖快捷鍵（{}，{}）", src, if LOCK_HWND.load(Ordering::Relaxed) != 0 { "鎖定中" } else { "未鎖定" }));
        unlock_now("快捷鍵");
    }
}

// 低階鍵盤 hook：和 Raw Input 互為備援（兩邊任一收到都會解鎖）
unsafe extern "system" fn kb_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 {
        let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        let down = matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let up = matches!(wp.0 as u32, WM_KEYUP | WM_SYSKEYUP);
        if (down || up) && k.vkCode < 0x100 {
            on_key(k.vkCode as u16, down, "hook");
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

unsafe extern "system" fn raw_wnd(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    use windows::Win32::UI::Input::*;
    if msg == WM_INPUT {
        let hri = HRAWINPUT(lp.0 as *mut _);
        let hs = std::mem::size_of::<RAWINPUTHEADER>() as u32;
        let mut size = 0u32;
        if GetRawInputData(hri, RID_INPUT, None, &mut size, hs) == 0 && size > 0 {
            let mut buf = vec![0u64; (size as usize).div_ceil(8)];
            if GetRawInputData(hri, RID_INPUT, Some(buf.as_mut_ptr() as *mut _), &mut size, hs) == size {
                let ri = &*(buf.as_ptr() as *const RAWINPUT);
                if ri.header.dwType == RIM_TYPEKEYBOARD.0 {
                    let k = ri.data.keyboard;
                    on_key(k.VKey, k.Flags & 1 == 0, "raw"); // Flags bit0 = RI_KEY_BREAK
                }
            }
        }
    }
    DefWindowProcW(h, msg, wp, lp)
}

fn spawn_raw_keys() {
    std::thread::spawn(|| unsafe {
        use windows::Win32::UI::Input::*;
        let Ok(hinst) = GetModuleHandleW(PCWSTR::null()) else { return };
        let class = w!("RuoRuoRawKeys");
        let wc = WNDCLASSW { lpfnWndProc: Some(raw_wnd), hInstance: hinst.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        let Ok(win) = CreateWindowExW(WINDOW_EX_STYLE(0), class, w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(hinst.into()), None) else {
            log("Raw Input 視窗建立失敗，無法使用解鎖快捷鍵".to_string());
            return;
        };
        let dev = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 6, dwFlags: RIDEV_INPUTSINK, hwndTarget: win };
        if let Err(e) = RegisterRawInputDevices(&[dev], std::mem::size_of::<RAWINPUTDEVICE>() as u32) {
            log(format!("Raw Input 註冊失敗 {}", e));
            return;
        }
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    });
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
    fn hotkey_parsing() {
        assert_eq!(parse_hotkey("Ctrl+Alt+Q"), Some((3, 0x51)));
        assert_eq!(parse_hotkey("shift+F5"), Some((4, 0x74)));
        assert_eq!(parse_hotkey("Q"), None); // 一般按鍵一定要有修飾鍵
        assert_eq!(parse_hotkey("Pause"), Some((0, 0x13))); // 這幾個可以單獨使用
        assert_eq!(parse_hotkey("F9"), Some((0, 0x78)));
        assert_eq!(parse_hotkey("Ctrl+Home"), Some((1, 0x24)));
        assert_eq!(parse_hotkey("Ctrl+F13"), None);
        assert_eq!(parse_hotkey("Ctrl+Alt"), None);
        assert_eq!(parse_hotkey("Ctrl+A+B"), None);
        assert_eq!(format_hotkey(7, 0x1B).as_deref(), Some("Ctrl+Alt+Shift+Esc"));
        assert_eq!(parse_hotkey("Ctrl+Alt+Shift+Esc"), Some((7, 0x1B)));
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
