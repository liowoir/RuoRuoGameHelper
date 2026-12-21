// POE 輔助的兩個置頂視窗（獨立的 Win32 視窗與執行緒，不依賴主視窗是否顯示；都不會搶走遊戲焦點）：
// 1. 狀態小視窗：偵測狀態、近 60 秒喝藥次數、拾取次數；背景顏色／透明度可設定，預設點擊穿透。
// 2. 拾取範圍框：疊在遊戲畫面上，可以直接拖曳移動、拉邊框改大小，放開後把結果回報給設定頁。
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

pub static ON: AtomicBool = AtomicBool::new(true);
pub static ALPHA: AtomicU32 = AtomicU32::new(225);
pub static BG: AtomicU32 = AtomicU32::new(0x001C1C22);
pub static BG_NONE: AtomicBool = AtomicBool::new(false);
pub static THROUGH: AtomicBool = AtomicBool::new(true);
// 以下由 autopot 更新
pub static RUNNING: AtomicBool = AtomicBool::new(false); // 有設定檔的遊戲正在執行
pub static ACTIVE: AtomicBool = AtomicBool::new(false); // 遊戲在最前面、偵測中
pub static LAST_FIRE_MS: AtomicU64 = AtomicU64::new(0);
pub static LAST_PICK_MS: AtomicU64 = AtomicU64::new(0);

pub fn now_ms() -> u64 {
    chrono::Local::now().timestamp_millis().max(0) as u64
}

fn pos_path() -> std::path::PathBuf {
    crate::app_dir().join("overlay.json")
}

fn load_pos() -> (i32, i32) {
    // 位置必須落在某個螢幕上（多螢幕排列有空隙）；沒有就放在主螢幕右上角
    let p: Option<(i32, i32)> = std::fs::read_to_string(pos_path()).ok().and_then(|s| serde_json::from_str(&s).ok());
    unsafe {
        if let Some((x, y)) = p {
            let pt = windows::Win32::Foundation::POINT { x: x + 30, y: y + 15 };
            if !MonitorFromPoint(pt, MONITOR_DEFAULTTONULL).is_invalid() {
                return (x, y);
            }
        }
        (GetSystemMetrics(SM_CXSCREEN) - 280, 120)
    }
}

fn ago(ms: u64) -> String {
    if ms == 0 {
        return "尚未觸發".into();
    }
    let d = now_ms().saturating_sub(ms) / 1000;
    if d < 60 { format!("上次 {} 秒前", d) } else { format!("上次 {} 分前", d / 60) }
}

fn rgb_ref(rgb: u32) -> COLORREF {
    COLORREF(((rgb >> 16) & 0xFF) | (rgb & 0xFF00) | ((rgb & 0xFF) << 16))
}

const KEY_COLOR: u32 = 0x00FF00FF; // 背景透明時的挖空色

// ---------- 狀態小視窗 ----------
static APPLIED: AtomicU64 = AtomicU64::new(u64::MAX);
static MOVING: AtomicBool = AtomicBool::new(false); // 小視窗正被拖曳中
static SHIFT: AtomicBool = AtomicBool::new(false); // 按住 Shift：暫時取消點擊穿透，可以拖曳

unsafe fn apply_style(h: HWND) {
    unsafe {
        let through = THROUGH.load(Ordering::Relaxed) && !SHIFT.load(Ordering::Relaxed) && !MOVING.load(Ordering::Relaxed);
        let key = ALPHA.load(Ordering::Relaxed) as u64 | ((BG.load(Ordering::Relaxed) as u64) << 8) | ((BG_NONE.load(Ordering::Relaxed) as u64) << 40) | ((through as u64) << 41);
        if APPLIED.swap(key, Ordering::Relaxed) == key {
            return;
        }
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        let t = WS_EX_TRANSPARENT.0 as isize;
        let new = if through { ex | t } else { ex & !t };
        if new != ex {
            SetWindowLongPtrW(h, GWL_EXSTYLE, new);
        }
        let a = ALPHA.load(Ordering::Relaxed).clamp(30, 255) as u8;
        if BG_NONE.load(Ordering::Relaxed) {
            let _ = SetLayeredWindowAttributes(h, rgb_ref(KEY_COLOR), a, LWA_COLORKEY | LWA_ALPHA);
        } else {
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), a, LWA_ALPHA);
        }
    }
}

unsafe extern "system" fn wnd(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => return LRESULT(3), // MA_NOACTIVATE：點它不會搶走遊戲的焦點
            WM_NCHITTEST => return LRESULT(2),     // HTCAPTION：（沒開點擊穿透時）整個視窗都能拖曳
            WM_TIMER => {
                // 只在遊戲位於前台（偵測中）時顯示
                let show = ON.load(Ordering::Relaxed) && crate::autopot::MASTER_ON.load(Ordering::Relaxed) && RUNNING.load(Ordering::Relaxed) && ACTIVE.load(Ordering::Relaxed);
                SHIFT.store((windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x10) as u16 & 0x8000) != 0, Ordering::Relaxed);
                let vis = IsWindowVisible(h).as_bool();
                apply_style(h);
                if show && !vis {
                    let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                    let mut r = RECT::default();
                    let _ = GetWindowRect(h, &mut r);
                    crate::conn_log(&format!("POE 小視窗顯示（位置 {},{}，大小 {}x{}）", r.left, r.top, r.right - r.left, r.bottom - r.top));
                } else if !show && vis {
                    let _ = ShowWindow(h, SW_HIDE);
                    crate::conn_log("POE 小視窗隱藏");
                }
                if show {
                    {
                        let _ = InvalidateRect(Some(h), None, false);
                    }
                }
                return LRESULT(0);
            }
            0x0231 => {
                MOVING.store(true, Ordering::Relaxed);
                return LRESULT(0);
            }
            0x0232 => {
                MOVING.store(false, Ordering::Relaxed);
                // WM_EXITSIZEMOVE：拖完存位置
                let mut r = RECT::default();
                if GetWindowRect(h, &mut r).is_ok() {
                    let _ = std::fs::write(pos_path(), serde_json::to_string(&(r.left, r.top)).unwrap_or_default());
                }
                return LRESULT(0);
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(h, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(h, &mut rc);
                let fire = LAST_FIRE_MS.load(Ordering::Relaxed) > 0 && now_ms().saturating_sub(LAST_FIRE_MS.load(Ordering::Relaxed)) < 700;
                let pick = LAST_PICK_MS.load(Ordering::Relaxed) > 0 && now_ms().saturating_sub(LAST_PICK_MS.load(Ordering::Relaxed)) < 500;
                let none = BG_NONE.load(Ordering::Relaxed);
                let bgc = BG.load(Ordering::Relaxed);
                let flash = if fire { Some(0x187838u32) } else if pick { Some(0x966414u32) } else { None };
                let fill = if none { KEY_COLOR } else { flash.unwrap_or(bgc) };
                let br = CreateSolidBrush(rgb_ref(fill));
                FillRect(dc, &rc, br);
                let _ = DeleteObject(br.into());
                let font = CreateFontW(-16, 0, 0, 0, 600, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY, 0, w!("Microsoft JhengHei UI"));
                let old = SelectObject(dc, font.into());
                SetBkMode(dc, TRANSPARENT);
                // 文字顏色：背景亮就用深色字；背景透明時閃色改成字變色
                let lum = (((bgc >> 16) & 0xFF) * 3 + ((bgc >> 8) & 0xFF) * 6 + (bgc & 0xFF)) / 10;
                let base = if !none && lum > 150 && flash.is_none() { 0x101010u32 } else { 0xF0F0F0u32 };
                let text_rgb = if none {
                    if fire { 0x60FF90 } else if pick { 0xFFC060 } else { 0xF0F0F0 }
                } else {
                    base
                };
                let head = if !crate::autopot::MASTER_ON.load(Ordering::Relaxed) {
                    "POE 輔助｜已關閉"
                } else if ACTIVE.load(Ordering::Relaxed) {
                    "POE 輔助｜偵測中"
                } else {
                    "POE 輔助｜暫停（遊戲不在前台）"
                };
                let lines = [
                    head.to_string(),
                    format!("喝藥 近60秒 血{} 魔{}　{}", crate::autopot::recent_fires(60), crate::autopot::recent_mp(60), ago(LAST_FIRE_MS.load(Ordering::Relaxed))),
                    format!("拾取 {} 次　{}", crate::autopot::PICKED.load(Ordering::Relaxed), ago(LAST_PICK_MS.load(Ordering::Relaxed))),
                ];
                for (i, l) in lines.iter().enumerate() {
                    let t: Vec<u16> = l.encode_utf16().collect();
                    // 背景透明時先畫一層黑色陰影，在任何遊戲畫面上都看得清楚
                    let passes: &[(i32, u32)] = if none { &[(1, 0x000000), (0, text_rgb)] } else { &[(0, text_rgb)] };
                    for (d, color) in passes {
                        SetTextColor(dc, rgb_ref(*color));
                        let mut tt = t.clone();
                        let mut r = RECT { left: 10 + d, top: 6 + i as i32 * 22 + d, right: rc.right - 6, bottom: 28 + i as i32 * 22 + d };
                        DrawTextW(dc, &mut tt, &mut r, DT_LEFT | DT_SINGLELINE | DT_NOPREFIX);
                    }
                }
                SelectObject(dc, old);
                let _ = DeleteObject(font.into());
                let _ = EndPaint(h, &ps);
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(h, msg, wp, lp)
    }
}

// ---------- 拾取範圍框 ----------
#[derive(Clone, PartialEq)]
pub struct FrameReq {
    pub exe: String,
    pub w: i32,
    pub h: i32,
    pub dx: i32,
    pub dy: i32,
}
static FRAME_REQ: Mutex<Option<FrameReq>> = Mutex::new(None);
static FRAME_RES: Mutex<Option<(i32, i32, i32, i32)>> = Mutex::new(None);
static DRAGGING: AtomicBool = AtomicBool::new(false);

// 顯示（Some）或關閉（None）範圍框
pub fn set_frame(req: Option<FrameReq>) {
    *FRAME_REQ.lock().unwrap() = req;
}
// 使用者拖完或拉完框後的新值：(寬, 高, 中心偏移 X, 中心偏移 Y)
pub fn take_frame_result() -> Option<(i32, i32, i32, i32)> {
    FRAME_RES.lock().unwrap().take()
}

// 範圍框在螢幕上的位置：和實際拾取時算的方式完全一樣
pub fn frame_rect(w0: i32, h0: i32, dx: i32, dy: i32, cw: i32, ch: i32, ox: i32, oy: i32) -> RECT {
    let (w, h) = (w0.clamp(64, cw.max(64)), h0.clamp(64, ch.max(64)));
    let cx = (cw / 2 + dx - w / 2).clamp(0, (cw - w).max(0));
    let cy = (ch / 2 + dy - h / 2).clamp(0, (ch - h).max(0));
    RECT { left: ox + cx, top: oy + cy, right: ox + cx + w, bottom: oy + cy + h }
}

unsafe extern "system" fn frame_wnd(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => return LRESULT(3),
            WM_NCHITTEST => {
                let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
                let mut r = RECT::default();
                let _ = GetWindowRect(h, &mut r);
                let b = 9;
                let (l, rt, t, bt) = (x - r.left < b, r.right - x <= b, y - r.top < b, r.bottom - y <= b);
                let code = match (l, rt, t, bt) {
                    (true, _, true, _) => 13,
                    (_, true, true, _) => 14,
                    (true, _, _, true) => 16,
                    (_, true, _, true) => 17,
                    (true, ..) => 10,
                    (_, true, ..) => 11,
                    (_, _, true, _) => 12,
                    (_, _, _, true) => 15,
                    _ => 2,
                };
                return LRESULT(code);
            }
            0x0231 => {
                DRAGGING.store(true, Ordering::Relaxed); // WM_ENTERSIZEMOVE
                return LRESULT(0);
            }
            0x0232 => {
                // WM_EXITSIZEMOVE：算出新的範圍值，交給設定頁
                DRAGGING.store(false, Ordering::Relaxed);
                let req = FRAME_REQ.lock().unwrap().clone();
                if let Some(req) = req {
                    if let Some((_, ox, oy, cw, ch)) = crate::autopot::client_rect_of(&req.exe) {
                        let mut r = RECT::default();
                        if GetWindowRect(h, &mut r).is_ok() {
                            let (nw, nh) = ((r.right - r.left).max(64), (r.bottom - r.top).max(64));
                            let (cx, cy) = ((r.left + r.right) / 2 - ox, (r.top + r.bottom) / 2 - oy);
                            let res = (nw, nh, cx - cw / 2, cy - ch / 2);
                            *FRAME_RES.lock().unwrap() = Some(res);
                            *FRAME_REQ.lock().unwrap() = Some(FrameReq { exe: req.exe, w: res.0, h: res.1, dx: res.2, dy: res.3 });
                        }
                    }
                }
                return LRESULT(0);
            }
            WM_TIMER => {
                let req = FRAME_REQ.lock().unwrap().clone();
                match req {
                    None => {
                        if IsWindowVisible(h).as_bool() {
                            let _ = ShowWindow(h, SW_HIDE);
                        }
                    }
                    Some(req) => {
                        if !DRAGGING.load(Ordering::Relaxed) {
                            if let Some((_, ox, oy, cw, ch)) = crate::autopot::client_rect_of(&req.exe) {
                                let d = frame_rect(req.w, req.h, req.dx, req.dy, cw, ch, ox, oy);
                                let mut cur = RECT::default();
                                let _ = GetWindowRect(h, &mut cur);
                                if cur.left != d.left || cur.top != d.top || cur.right != d.right || cur.bottom != d.bottom || !IsWindowVisible(h).as_bool() {
                                    let _ = SetWindowPos(h, Some(HWND_TOPMOST), d.left, d.top, d.right - d.left, d.bottom - d.top, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                                }
                            } else if IsWindowVisible(h).as_bool() {
                                let _ = ShowWindow(h, SW_HIDE); // 找不到遊戲視窗
                            }
                        }
                    }
                }
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(h, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(h, &mut rc);
                let bg = CreateSolidBrush(COLORREF(0x00502800));
                FillRect(dc, &rc, bg);
                let _ = DeleteObject(bg.into());
                let edge = CreateSolidBrush(COLORREF(0x0000C8FF));
                let mut r = rc;
                for _ in 0..3 {
                    FrameRect(dc, &r, edge);
                    r = RECT { left: r.left + 1, top: r.top + 1, right: r.right - 1, bottom: r.bottom - 1 };
                }
                let _ = DeleteObject(edge.into());
                // 中心十字：拾取時優先挑離這裡最近的物品
                let (cx, cy) = ((rc.right - rc.left) / 2, (rc.bottom - rc.top) / 2);
                let pen = CreatePen(PS_SOLID, 2, COLORREF(0x0000C8FF));
                let oldp = SelectObject(dc, pen.into());
                let _ = MoveToEx(dc, cx - 12, cy, None);
                let _ = LineTo(dc, cx + 13, cy);
                let _ = MoveToEx(dc, cx, cy - 12, None);
                let _ = LineTo(dc, cx, cy + 13);
                SelectObject(dc, oldp);
                let _ = DeleteObject(pen.into());
                let font = CreateFontW(-15, 0, 0, 0, 600, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY, 0, w!("Microsoft JhengHei UI"));
                let oldf = SelectObject(dc, font.into());
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, COLORREF(0x00FFFFFF));
                let mut t: Vec<u16> = format!("拾取範圍 {}x{}（拖曳移動、拉邊框改大小）", rc.right - rc.left, rc.bottom - rc.top).encode_utf16().collect();
                let mut tr = RECT { left: 10, top: 8, right: rc.right - 6, bottom: 30 };
                DrawTextW(dc, &mut t, &mut tr, DT_LEFT | DT_SINGLELINE | DT_NOPREFIX);
                SelectObject(dc, oldf);
                let _ = DeleteObject(font.into());
                let _ = EndPaint(h, &ps);
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(h, msg, wp, lp)
    }
}

pub fn spawn() {
    std::thread::spawn(|| unsafe {
        let Ok(hi) = GetModuleHandleW(PCWSTR::null()) else {
            crate::conn_log("POE 小視窗：取得模組失敗");
            return;
        };
        let class = w!("RuoRuoPoeOverlay");
        let wc = WNDCLASSW { lpfnWndProc: Some(wnd), hInstance: hi.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        let fclass = w!("RuoRuoPoeFrame");
        let fwc = WNDCLASSW { lpfnWndProc: Some(frame_wnd), hInstance: hi.into(), lpszClassName: fclass, ..Default::default() };
        RegisterClassW(&fwc);
        let (x, y) = load_pos();
        let created = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            class,
            w!("POE 輔助狀態"),
            WS_POPUP,
            x,
            y,
            250,
            78,
            None,
            None,
            Some(hi.into()),
            None,
        );
        let h = match created {
            Ok(h) => h,
            Err(e) => {
                crate::conn_log(&format!("POE 小視窗建立失敗：{}", e));
                return;
            }
        };
        crate::conn_log("POE 小視窗已建立");
        apply_style(h);
        SetTimer(Some(h), 1, 80, None);
        if let Ok(f) = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED, fclass, w!("POE 拾取範圍"), WS_POPUP, 0, 0, 300, 200, None, None, Some(hi.into()), None) {
            let _ = SetLayeredWindowAttributes(f, COLORREF(0), 110, LWA_ALPHA);
            SetTimer(Some(f), 2, 200, None);
        }
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    });
}
