// 自動喝水輔助：依程式獨立綁定，抓畫面上幾個點的顏色。
// 1. 場景確認：A、B、C…所有點的顏色都吻合（確定在戰鬥中，不是劇情或對話）才往下判斷。
// 2. 量條偵測：D 點顏色和記下來的滿血顏色不同，就代表血量掉了，自動按下指定的鍵。
// 輸出可以是鍵盤按鍵（SendInput），也可以是虛擬 Xbox 手把的按鈕（需要安裝 ViGEmBus 驅動）。
// 只讀螢幕上的像素（GetPixel），不碰遊戲程式本身：不對其他程式 OpenProcess、不讀記憶體（原因見 procs.rs）。
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::{ClientToScreen, GetDC, GetPixel, ReleaseDC};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetForegroundWindow};

// ---------- 設定 ----------
#[derive(Serialize, Deserialize, Clone, Copy, Default, PartialEq)]
#[serde(default)]
pub struct Pt {
    pub x: i32, // 相對於遊戲視窗畫面區左上角
    pub y: i32,
    pub rgb: u32, // 0xRRGGBB
    pub tol: Option<u32>, // 這個點自己的顏色誤差；None = 跟隨設定檔的預設
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct PotProfile {
    pub exe: String,
    pub enabled: bool,
    pub scene: Vec<Pt>,
    pub hp: Option<Pt>,
    pub tol: u32,
    pub poll_ms: u32,
    pub cooldown_ms: u32,
    pub use_pad: bool,
    pub key_vk: u32,
    pub pad_btn: String,
    pub hold_ms: u32,
    // 自動魔力藥水：魔力球上的偵測點 E，顏色和滿魔時不同就按魔力藥水鍵（場景確認共用上面的 A、B、C）
    pub mp_on: bool,
    pub mp: Option<Pt>,
    pub mp_cooldown_ms: u32,
    pub mp_use_pad: bool,
    pub mp_key_vk: u32,
    pub mp_pad_btn: String,
    pub mp_hold_ms: u32,
    // 自動拾取：在角色腳邊的範圍內找指定顏色的物品標籤，移動滑鼠點下去
    pub pick_on: bool,
    pub pick_mode: u32, // 0 = 按住觸發鍵時，1 = 有在操作時持續
    pub pick_btn: u32,  // 觸發用的滑鼠鍵：4 中鍵、5 側鍵1、6 側鍵2
    pub pick_colors: Vec<Pt>,
    pub pick_w: i32,
    pub pick_h: i32,
    pub pick_dx: i32, // 範圍中心相對畫面區中心的偏移
    pub pick_dy: i32,
    pub pick_min: u32, // 範圍內同色像素至少幾個才算物品
    pub pick_interval_ms: u32,
    pub pick_restore: bool, // 點完把滑鼠移回原位
    pub pick_idle_s: u32,   // 超過幾秒沒有鍵盤滑鼠操作就不動作
}

impl Default for PotProfile {
    fn default() -> Self {
        Self {
            exe: String::new(),
            enabled: true,
            scene: Vec::new(),
            hp: None,
            tol: 12,
            poll_ms: 100,
            cooldown_ms: 1500,
            use_pad: false,
            key_vk: 0x31,
            pad_btn: "X".into(),
            hold_ms: 60,
            mp_on: false,
            mp: None,
            mp_cooldown_ms: 1500,
            mp_use_pad: false,
            mp_key_vk: 0x32,
            mp_pad_btn: "Y".into(),
            mp_hold_ms: 60,
            pick_on: false,
            pick_mode: 0,
            pick_btn: 5,
            pick_colors: Vec::new(),
            pick_w: 700,
            pick_h: 420,
            pick_dx: 0,
            pick_dy: 40,
            pick_min: 12,
            pick_interval_ms: 200,
            pick_restore: true,
            pick_idle_s: 8,
        }
    }
}

pub static MASTER_ON: AtomicBool = AtomicBool::new(true);
static PROFILES: Mutex<Vec<PotProfile>> = Mutex::new(Vec::new());
static GEN: AtomicU64 = AtomicU64::new(0);

pub fn set_profiles(list: &[PotProfile]) {
    let mut v: Vec<PotProfile> = list.to_vec();
    for p in &mut v {
        p.exe = p.exe.trim().to_lowercase();
    }
    let want_pad = v.iter().any(|p| p.enabled && p.use_pad);
    *PROFILES.lock().unwrap() = v;
    GEN.fetch_add(1, Ordering::Relaxed);
    // 有人要用手把輸出：先把虛擬手把建好，遊戲才來得及認得它（第一次按鍵才建的話，系統還沒認到手把，按鍵會漏掉）
    if want_pad && !pad::connected() {
        std::thread::spawn(|| {
            let _ = pad::submit(0, 0, 0);
        });
    }
}

// ---------- 顏色 ----------
pub fn close(a: u32, b: u32, tol: u32) -> bool {
    let d = |s: u32| (((a >> s) & 0xFF) as i32 - ((b >> s) & 0xFF) as i32).unsigned_abs();
    d(16).max(d(8)).max(d(0)) <= tol
}

fn pixel(sx: i32, sy: i32) -> Option<u32> {
    unsafe {
        let dc = GetDC(None);
        if dc.is_invalid() {
            return None;
        }
        let c = GetPixel(dc, sx, sy).0;
        ReleaseDC(None, dc);
        if c == 0xFFFF_FFFF {
            return None;
        }
        Some(((c & 0xFF) << 16) | (c & 0xFF00) | ((c >> 16) & 0xFF))
    }
}

fn client_origin(h: HWND) -> Option<(i32, i32)> {
    let mut p = POINT { x: 0, y: 0 };
    unsafe { ClientToScreen(h, &mut p).as_bool().then_some((p.x, p.y)) }
}

// ---------- 狀態（給介面顯示） ----------
#[derive(Clone, Default)]
pub struct Status {
    pub active: bool,                  // 這個程式目前在最前面
    pub scene: Vec<Option<u32>>,       // 場景點目前的顏色
    pub scene_ok: Vec<bool>,
    pub hp_now: Option<u32>,
    pub hp_low: bool,
    pub mp_now: Option<u32>,
    pub mp_low: bool,
}
pub static STATUS: Mutex<Vec<Status>> = Mutex::new(Vec::new());
pub static FIRED: AtomicU64 = AtomicU64::new(0);
pub static PICKED: AtomicU64 = AtomicU64::new(0);
static FIRE_LOG: Mutex<Vec<Instant>> = Mutex::new(Vec::new());
static MP_LOG: Mutex<Vec<Instant>> = Mutex::new(Vec::new());
pub static MP_FIRED: AtomicU64 = AtomicU64::new(0);

// 最近幾秒內自動喝魔力藥水幾次
pub fn recent_mp(secs: u64) -> usize {
    let mut v = MP_LOG.lock().unwrap();
    let now = Instant::now();
    v.retain(|t| now.duration_since(*t) < Duration::from_secs(120));
    v.iter().filter(|t| now.duration_since(**t) < Duration::from_secs(secs)).count()
}

// 最近幾秒內自動喝藥觸發了幾次
pub fn recent_fires(secs: u64) -> usize {
    let mut v = FIRE_LOG.lock().unwrap();
    let now = Instant::now();
    v.retain(|t| now.duration_since(*t) < Duration::from_secs(120));
    v.iter().filter(|t| now.duration_since(**t) < Duration::from_secs(secs)).count()
}

// 某個程式最大的可見視窗：(視窗, 畫面區左上角 X, Y, 畫面區寬, 高)；每秒最多重找一次
pub fn client_rect_of(exe: &str) -> Option<(HWND, i32, i32, i32, i32)> {
    use windows::Win32::Foundation::RECT;
    static CACHE: Mutex<Option<(Instant, String, isize)>> = Mutex::new(None);
    let h = {
        let mut c = CACHE.lock().unwrap();
        match c.as_ref() {
            Some((t, e, h)) if e == exe && t.elapsed() < Duration::from_secs(1) => *h,
            _ => {
                let h = find_window(exe).map(|h| h.0 as isize).unwrap_or(0);
                *c = Some((Instant::now(), exe.to_string(), h));
                h
            }
        }
    };
    if h == 0 {
        return None;
    }
    let hw = HWND(h as *mut _);
    let (ox, oy) = client_origin(hw)?;
    let mut r = RECT::default();
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetClientRect(hw, &mut r).ok()?;
    }
    Some((hw, ox, oy, r.right - r.left, r.bottom - r.top))
}
pub static LAST_MSG: Mutex<String> = Mutex::new(String::new());

pub fn set_msg(s: &str) {
    *LAST_MSG.lock().unwrap() = format!("{}  {}", chrono::Local::now().format("%H:%M:%S"), s);
}

// ---------- 抓點／錄按鍵 ----------
pub static CAPTURE_ARM: AtomicBool = AtomicBool::new(false);
pub static RECORD_ARM: AtomicBool = AtomicBool::new(false);
// 已抓到：(程式, x, y, rgb)
static CAPTURED: Mutex<Option<(String, i32, i32, u32)>> = Mutex::new(None);
static RECORDED: Mutex<Option<u32>> = Mutex::new(None);
// 抓點時游標下的即時顏色：(程式, x, y, rgb)
pub static CAPTURE_EXE: Mutex<String> = Mutex::new(String::new());
pub static LIVE: Mutex<Option<(String, i32, i32, u32)>> = Mutex::new(None);

pub fn take_capture() -> Option<(String, i32, i32, u32)> {
    CAPTURED.lock().unwrap().take()
}
pub fn take_recorded() -> Option<u32> {
    RECORDED.lock().unwrap().take()
}

fn key_down(vk: u32) -> bool {
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

// 找出某個程式最大的可見視窗（抓點時不要求它在最前面）
pub fn find_window(exe: &str) -> Option<HWND> {
    use windows::Win32::Foundation::{LPARAM, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClientRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible};
    let pids: Vec<u32> = crate::procs::list()?.into_iter().filter(|(_, n)| n.eq_ignore_ascii_case(exe)).map(|(p, _)| p).collect();
    if pids.is_empty() {
        return None;
    }
    struct Ctx {
        pids: Vec<u32>,
        best: Option<(i64, isize)>,
    }
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> windows::core::BOOL {
        unsafe {
            let c = &mut *(lp.0 as *mut Ctx);
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if c.pids.contains(&pid) && IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() {
                let mut r = RECT::default();
                if GetClientRect(h, &mut r).is_ok() {
                    let a = (r.right - r.left) as i64 * (r.bottom - r.top) as i64;
                    if a > 10000 && c.best.map(|b| a > b.0).unwrap_or(true) {
                        c.best = Some((a, h.0 as isize));
                    }
                }
            }
        }
        true.into()
    }
    let mut c = Ctx { pids, best: None };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut c as *mut Ctx as isize));
    }
    c.best.map(|b| HWND(b.1 as *mut _))
}

// ---------- 輸出：鍵盤 ----------
fn is_ext(vk: u32) -> bool {
    matches!(vk, 0x21..=0x28 | 0x2D | 0x2E | 0x5B | 0x5C | 0x6F | 0x90 | 0xA3 | 0xA5)
}

fn send_key(vk: u32, down: bool) {
    unsafe {
        let sc = MapVirtualKeyW(vk, MAPVK_VK_TO_VSC) as u16;
        let mut flags = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
        let (w_vk, w_scan) = if sc != 0 {
            flags |= KEYEVENTF_SCANCODE;
            (VIRTUAL_KEY(0), sc)
        } else {
            (VIRTUAL_KEY(vk as u16), 0)
        };
        if is_ext(vk) {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        let inp = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: w_vk, wScan: w_scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
        };
        SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
    }
}

pub fn key_label(vk: u32) -> String {
    unsafe {
        let sc = MapVirtualKeyW(vk, MAPVK_VK_TO_VSC);
        let lp = ((sc << 16) | if is_ext(vk) { 1 << 24 } else { 0 }) as i32;
        let mut buf = [0u16; 64];
        let n = windows::Win32::UI::Input::KeyboardAndMouse::GetKeyNameTextW(lp, &mut buf);
        if n > 0 { String::from_utf16_lossy(&buf[..n as usize]) } else { format!("0x{:02X}", vk) }
    }
}

// ---------- 輸出：虛擬 Xbox 手把（ViGEmBus） ----------
pub const PAD_BUTTONS: [(&str, u16); 17] = [
    ("A", 0x1000),
    ("B", 0x2000),
    ("X", 0x4000),
    ("Y", 0x8000),
    ("LB", 0x0100),
    ("RB", 0x0200),
    ("LT", 0),
    ("RT", 0),
    ("Back", 0x0020),
    ("Start", 0x0010),
    ("L3", 0x0040),
    ("R3", 0x0080),
    ("Up", 0x0001),
    ("Down", 0x0002),
    ("Left", 0x0004),
    ("Right", 0x0008),
    ("Guide", 0x0400),
];

mod pad {
    use std::sync::Mutex;
    use windows::core::{GUID, PCWSTR};
    use windows::Win32::Devices::DeviceAndDriverInstallation::{CM_Get_Device_Interface_ListW, CM_GET_DEVICE_INTERFACE_LIST_FLAGS, CM_Get_Device_Interface_List_SizeW};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, GENERIC_READ, GENERIC_WRITE};
    use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows::Win32::System::IO::DeviceIoControl;

    // 來源：ViGEmClient 的 BusShared.h（FILE_DEVICE_BUS_EXTENDER，METHOD_BUFFERED，FILE_WRITE_DATA）
    const IOCTL_PLUGIN: u32 = 0x002A_A004;
    const IOCTL_CHECK_VERSION: u32 = 0x002A_A00C;
    const IOCTL_WAIT_READY: u32 = 0x002A_A010;
    const IOCTL_XUSB_SUBMIT: u32 = 0x002A_A808;

    struct Dev {
        h: isize,
        serial: u32,
    }
    static DEV: Mutex<Option<Dev>> = Mutex::new(None);

    fn ioctl(h: isize, code: u32, data: &[u8]) -> Result<(), String> {
        let mut ret = 0u32;
        unsafe {
            DeviceIoControl(HANDLE(h as *mut _), code, Some(data.as_ptr() as *const _), data.len() as u32, None, 0, Some(&mut ret), None)
                .map_err(|e| e.to_string())
        }
    }

    fn u32s(v: &[u32]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    fn open_bus() -> Result<isize, String> {
        let guid = GUID::from_u128(0x96E42B22_F5E9_42F8_B043_ED0F932F014F);
        unsafe {
            let mut len = 0u32;
            if CM_Get_Device_Interface_List_SizeW(&mut len, &guid, PCWSTR::null(), CM_GET_DEVICE_INTERFACE_LIST_FLAGS(0)).0 != 0 || len < 2 {
                return Err("找不到 ViGEmBus 驅動（沒有安裝？）".into());
            }
            let mut buf = vec![0u16; len as usize];
            if CM_Get_Device_Interface_ListW(&guid, PCWSTR::null(), &mut buf, CM_GET_DEVICE_INTERFACE_LIST_FLAGS(0)).0 != 0 {
                return Err("讀取 ViGEmBus 裝置失敗".into());
            }
            let end = buf.iter().position(|c| *c == 0).unwrap_or(0);
            if end == 0 {
                return Err("找不到 ViGEmBus 驅動（沒有安裝？）".into());
            }
            let path: Vec<u16> = buf[..=end].to_vec();
            let h = CreateFileW(
                PCWSTR(path.as_ptr()),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .map_err(|e| format!("開啟 ViGEmBus 失敗：{}", e))?;
            Ok(h.0 as isize)
        }
    }

    fn ensure(slot: &mut Option<Dev>) -> Result<(isize, u32), String> {
        if let Some(d) = slot.as_ref() {
            return Ok((d.h, d.serial));
        }
        let h = open_bus()?;
        let setup = || -> Result<u32, String> {
            ioctl(h, IOCTL_CHECK_VERSION, &u32s(&[8, 1]))?;
            let mut last = String::new();
            for serial in 1..=8u32 {
                // Size, SerialNo, TargetType(0 = Xbox 360), VendorId, ProductId
                let mut b = u32s(&[16, serial, 0]);
                b.extend_from_slice(&0x045Eu16.to_le_bytes());
                b.extend_from_slice(&0x028Eu16.to_le_bytes());
                match ioctl(h, IOCTL_PLUGIN, &b) {
                    Ok(_) => {
                        let _ = ioctl(h, IOCTL_WAIT_READY, &u32s(&[8, serial]));
                        return Ok(serial);
                    }
                    Err(e) => last = e,
                }
            }
            Err(format!("建立虛擬手把失敗：{}", last))
        };
        match setup() {
            Ok(serial) => {
                *slot = Some(Dev { h, serial });
                Ok((h, serial))
            }
            Err(e) => {
                unsafe {
                    let _ = CloseHandle(HANDLE(h as *mut _));
                }
                Err(e)
            }
        }
    }

    pub fn submit(buttons: u16, lt: u8, rt: u8) -> Result<(), String> {
        let mut g = DEV.lock().unwrap();
        let (h, serial) = ensure(&mut g)?;
        let mut b = u32s(&[20, serial]);
        b.extend_from_slice(&buttons.to_le_bytes());
        b.push(lt);
        b.push(rt);
        b.extend_from_slice(&[0u8; 8]); // 四個搖桿軸
        // 剛建立的手把還在初始化時驅動會回「資源使用中」，等一下再送
        let mut r = ioctl(h, IOCTL_XUSB_SUBMIT, &b);
        for _ in 0..30 {
            if !matches!(&r, Err(e) if e.contains("0x800700AA")) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            r = ioctl(h, IOCTL_XUSB_SUBMIT, &b);
        }
        // 「不再有任何資料」＝遊戲還沒來讀這支手把，報告會留著等它來讀，不算失敗（ViGEmClient 也只看存取被拒）
        if matches!(&r, Err(e) if e.contains("0x80070103")) {
            return Ok(());
        }
        if r.is_err() {
            // 驅動重啟或手把被移除：丟掉舊的，下次重建
            unsafe {
                let _ = CloseHandle(HANDLE(h as *mut _));
            }
            *g = None;
        }
        r
    }

    pub fn connected() -> bool {
        DEV.lock().unwrap().is_some()
    }
}

pub fn pad_connected() -> bool {
    pad::connected()
}

pub fn pad_press(name: &str, hold_ms: u32) -> Result<(), String> {
    let (mask, lt, rt) = match name {
        "LT" => (0, 255, 0),
        "RT" => (0, 0, 255),
        n => (PAD_BUTTONS.iter().find(|(k, _)| *k == n).map(|(_, m)| *m).ok_or("未知的手把按鈕")?, 0, 0),
    };
    pad::submit(mask, lt, rt)?;
    std::thread::sleep(Duration::from_millis(hold_ms.clamp(20, 1000) as u64));
    pad::submit(0, 0, 0)
}

// 立即輸出一次（測試按鈕與自動觸發共用）
pub fn fire(p: &PotProfile) -> Result<(), String> {
    if p.use_pad {
        pad_press(&p.pad_btn, p.hold_ms)
    } else {
        if p.key_vk == 0 {
            return Err("還沒設定按鍵".into());
        }
        send_key(p.key_vk, true);
        std::thread::sleep(Duration::from_millis(p.hold_ms.clamp(20, 1000) as u64));
        send_key(p.key_vk, false);
        Ok(())
    }
}

// 魔力藥水的輸出（借用生命藥水的輸出函式）
pub fn fire_mp(p: &PotProfile) -> Result<(), String> {
    fire(&PotProfile { use_pad: p.mp_use_pad, key_vk: p.mp_key_vk, pad_btn: p.mp_pad_btn.clone(), hold_ms: p.mp_hold_ms, ..Default::default() })
}

// ---------- 偵測執行緒 ----------
struct RunState {
    scene_ok: bool,
    last_pick: Instant,
    last_check: Instant,
    last_fire: Option<Instant>,
    streak: u32,
    mp_last_fire: Option<Instant>,
    mp_streak: u32,
}

// ---------- 自動拾取 ----------
fn idle_ms() -> u64 {
    unsafe {
        let mut li = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        if GetLastInputInfo(&mut li).as_bool() {
            (windows::Win32::System::SystemInformation::GetTickCount().wrapping_sub(li.dwTime)) as u64
        } else {
            0
        }
    }
}

fn click_left() {
    unsafe {
        let mk = |f: MOUSE_EVENT_FLAGS| INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dx: 0, dy: 0, mouseData: 0, dwFlags: f, time: 0, dwExtraInfo: 0 } } };
        SendInput(&[mk(MOUSEEVENTF_LEFTDOWN)], std::mem::size_of::<INPUT>() as i32);
        std::thread::sleep(Duration::from_millis(30));
        SendInput(&[mk(MOUSEEVENTF_LEFTUP)], std::mem::size_of::<INPUT>() as i32);
    }
}

// 抓一塊螢幕範圍的像素（BGRA，由上到下）
fn grab(sx: i32, sy: i32, w: i32, h: i32) -> Option<Vec<u8>> {
    use windows::Win32::Graphics::Gdi::*;
    unsafe {
        let sdc = GetDC(None);
        if sdc.is_invalid() {
            return None;
        }
        let mdc = CreateCompatibleDC(Some(sdc));
        let bmp = CreateCompatibleBitmap(sdc, w, h);
        let old = SelectObject(mdc, bmp.into());
        let ok = BitBlt(mdc, 0, 0, w, h, Some(sdc), sx, sy, SRCCOPY).is_ok();
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let mut bi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: 0, ..Default::default() }, ..Default::default() };
        let lines = if ok { GetDIBits(mdc, bmp, 0, h as u32, Some(buf.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS) } else { 0 };
        SelectObject(mdc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mdc);
        ReleaseDC(None, sdc);
        if lines == h { Some(buf) } else { None }
    }
}

// 在像素塊裡找指定顏色最多的格子，回傳離中心最近的一處（塊內座標）
pub fn find_target(buf: &[u8], w: i32, h: i32, colors: &[(u32, u32)], min: u32, center: (i32, i32)) -> Option<(i32, i32)> {
    const CELL: i32 = 8;
    let (cw, ch) = ((w + CELL - 1) / CELL, (h + CELL - 1) / CELL);
    let mut cells = vec![(0u32, 0i64, 0i64); (cw * ch) as usize];
    for y in 0..h {
        let row = (y * w * 4) as usize;
        for x in 0..w {
            let o = row + (x * 4) as usize;
            let rgb = ((buf[o + 2] as u32) << 16) | ((buf[o + 1] as u32) << 8) | buf[o] as u32;
            if colors.iter().any(|(c, t)| close(rgb, *c, *t)) {
                let c = &mut cells[((y / CELL) * cw + x / CELL) as usize];
                c.0 += 1;
                c.1 += x as i64;
                c.2 += y as i64;
            }
        }
    }
    let mut best: Option<(i64, i32, i32)> = None;
    for (i, c) in cells.iter().enumerate() {
        if c.0 >= min {
            let (x, y) = ((c.1 / c.0 as i64) as i32, (c.2 / c.0 as i64) as i32);
            let _ = i;
            let d = ((x - center.0) as i64).pow(2) + ((y - center.1) as i64).pow(2);
            if best.map(|b| d < b.0).unwrap_or(true) {
                best = Some((d, x, y));
            }
        }
    }
    best.map(|b| (b.1, b.2))
}

fn pickup_tick(p: &PotProfile, s: &mut RunState, fg: HWND, ox: i32, oy: i32) {
    if !MASTER_ON.load(Ordering::Relaxed) || p.pick_colors.is_empty() || !s.scene_ok {
        return; // 場景（UI 狀態）沒通過：有開著背包、選單、對話等，不動作
    }
    if s.last_pick.elapsed() < Duration::from_millis(p.pick_interval_ms.clamp(60, 2000) as u64) {
        return;
    }
    if p.pick_mode == 0 && !key_down(p.pick_btn.clamp(4, 6)) {
        return;
    }
    if idle_ms() > p.pick_idle_s.clamp(1, 600) as u64 * 1000 {
        return; // 一段時間沒有鍵盤滑鼠操作：不動作
    }
    s.last_pick = Instant::now();
    let mut rc = windows::Win32::Foundation::RECT::default();
    unsafe {
        if windows::Win32::UI::WindowsAndMessaging::GetClientRect(fg, &mut rc).is_err() {
            return;
        }
    }
    let (cw, ch) = (rc.right - rc.left, rc.bottom - rc.top);
    let fr = crate::overlay::frame_rect(p.pick_w, p.pick_h, p.pick_dx, p.pick_dy, cw, ch, 0, 0);
    let (cx, cy, w, h) = (fr.left, fr.top, fr.right - fr.left, fr.bottom - fr.top);
    let Some(buf) = grab(ox + cx, oy + cy, w, h) else { return };
    let colors: Vec<(u32, u32)> = p.pick_colors.iter().map(|c| (c.rgb, c.tol.unwrap_or(p.tol))).collect();
    let feet = (w / 2, h / 2);
    let Some((tx, ty)) = find_target(&buf, w, h, &colors, p.pick_min.clamp(1, 400), feet) else { return };
    unsafe {
        // 送出前再確認遊戲還在最前面
        if GetForegroundWindow() != fg {
            return;
        }
        let mut orig = POINT::default();
        let _ = GetCursorPos(&mut orig);
        let _ = windows::Win32::UI::WindowsAndMessaging::SetCursorPos(ox + cx + tx, oy + cy + ty);
        std::thread::sleep(Duration::from_millis(25));
        click_left();
        if p.pick_restore {
            std::thread::sleep(Duration::from_millis(20));
            let _ = windows::Win32::UI::WindowsAndMessaging::SetCursorPos(orig.x, orig.y);
        }
    }
    PICKED.fetch_add(1, Ordering::Relaxed);
    crate::overlay::LAST_PICK_MS.store(crate::overlay::now_ms(), Ordering::Relaxed);
}

pub fn spawn() {
    std::thread::spawn(|| {
        let mut states: Vec<RunState> = Vec::new();
        let mut gen_seen = u64::MAX;
        let mut fg_cache: (isize, String) = (0, String::new());
        let mut run_check = Instant::now() - Duration::from_secs(10);
        let mut cap_prev = key_down(0x77); // F8
        let mut cap_win: (Instant, isize) = (Instant::now() - Duration::from_secs(5), 0);
        loop {
            std::thread::sleep(Duration::from_millis(20));
            // 設定檔的遊戲有沒有在執行（給小視窗決定要不要顯示）
            if run_check.elapsed() > Duration::from_secs(3) {
                run_check = Instant::now();
                let exes: Vec<String> = PROFILES.lock().unwrap().iter().filter(|p| p.enabled).map(|p| p.exe.clone()).collect();
                let running = !exes.is_empty() && crate::procs::list().map(|l| l.iter().any(|(_, n)| exes.contains(&n.to_lowercase()))).unwrap_or(false);
                crate::overlay::RUNNING.store(running, Ordering::Relaxed);
            }
            // --- 抓點：游標移到位置後按 F8（不要求遊戲在最前面） ---
            if CAPTURE_ARM.load(Ordering::Relaxed) {
                let exe = CAPTURE_EXE.lock().unwrap().to_lowercase();
                if cap_win.0.elapsed() > Duration::from_millis(300) {
                    cap_win = (Instant::now(), find_window(&exe).map(|h| h.0 as isize).unwrap_or(0));
                }
                let f8 = key_down(0x77);
                match (cap_win.1 != 0).then(|| HWND(cap_win.1 as *mut _)).and_then(client_origin) {
                    Some((ox, oy)) => {
                        let mut p = POINT::default();
                        unsafe {
                            let _ = GetCursorPos(&mut p);
                        }
                        let rgb = pixel(p.x, p.y).unwrap_or(0);
                        *LIVE.lock().unwrap() = Some((exe.clone(), p.x - ox, p.y - oy, rgb));
                        if f8 && !cap_prev {
                            *CAPTURED.lock().unwrap() = Some((exe, p.x - ox, p.y - oy, rgb));
                            CAPTURE_ARM.store(false, Ordering::Relaxed);
                        }
                    }
                    None => *LIVE.lock().unwrap() = None,
                }
                cap_prev = f8;
            } else {
                cap_prev = key_down(0x77);
                *LIVE.lock().unwrap() = None;
            }
            // --- 錄按鍵 ---
            if RECORD_ARM.load(Ordering::Relaxed) {
                let hit = (0x08u32..=0xFE).find(|vk| !matches!(*vk, 0x01..=0x06 | 0x10..=0x12) && key_down(*vk));
                if let Some(vk) = hit {
                    *RECORDED.lock().unwrap() = Some(vk);
                    RECORD_ARM.store(false, Ordering::Relaxed);
                }
            }
            // --- 偵測 ---
            let g = GEN.load(Ordering::Relaxed);
            let profiles = PROFILES.lock().unwrap().clone();
            if g != gen_seen || states.len() != profiles.len() {
                gen_seen = g;
                states = profiles.iter().map(|_| RunState { scene_ok: false, last_pick: Instant::now(), last_check: Instant::now() - Duration::from_secs(10), last_fire: None, streak: 0, mp_last_fire: None, mp_streak: 0 }).collect();
            }
            if profiles.is_empty() {
                continue;
            }
            let fg = unsafe { GetForegroundWindow() };
            if fg.0.is_null() {
                continue;
            }
            if fg_cache.0 != fg.0 as isize {
                let exe = crate::mouse::window_exe(fg).map(|(_, n)| n.to_lowercase()).unwrap_or_default();
                fg_cache = (fg.0 as isize, exe);
            }
            let origin = client_origin(fg);
            let mut st: Vec<Status> = vec![Status::default(); profiles.len()];
            for (i, p) in profiles.iter().enumerate() {
                if !p.enabled || p.exe.is_empty() || p.exe != fg_cache.1 {
                    states[i].streak = 0;
                    continue;
                }
                let Some((ox, oy)) = origin else { continue };
                st[i].active = true;
                let s = &mut states[i];
                if s.last_check.elapsed() < Duration::from_millis(p.poll_ms.clamp(30, 2000) as u64) {
                    // 還沒到下一次檢查：沿用上次顯示
                    if let Ok(old) = STATUS.lock() {
                        if let Some(o) = old.get(i) {
                            st[i] = o.clone();
                            st[i].active = true;
                        }
                    }
                    continue;
                }
                s.last_check = Instant::now();
                st[i].scene = p.scene.iter().map(|pt| pixel(ox + pt.x, oy + pt.y)).collect();
                st[i].scene_ok = p.scene.iter().zip(&st[i].scene).map(|(pt, c)| c.map(|c| close(c, pt.rgb, pt.tol.unwrap_or(p.tol))).unwrap_or(false)).collect();
                let scene_ok = st[i].scene_ok.iter().all(|b| *b);
                s.scene_ok = scene_ok;
                if let Some(hp) = p.hp {
                let now = pixel(ox + hp.x, oy + hp.y);
                st[i].hp_now = now;
                st[i].hp_low = now.map(|c| !close(c, hp.rgb, hp.tol.unwrap_or(p.tol))).unwrap_or(false);
                // 場景確認通過 + 量條點顏色不同，連續兩次才算數（避免單次畫面閃爍）
                if MASTER_ON.load(Ordering::Relaxed) && scene_ok && st[i].hp_low {
                    s.streak += 1;
                } else {
                    s.streak = 0;
                }
                let cool = Duration::from_millis(p.cooldown_ms.clamp(100, 60000) as u64);
                if s.streak >= 2 && s.last_fire.map(|t| t.elapsed() >= cool).unwrap_or(true) {
                    s.streak = 0;
                    s.last_fire = Some(Instant::now());
                    FIRED.fetch_add(1, Ordering::Relaxed);
                    FIRE_LOG.lock().unwrap().push(Instant::now());
                    crate::overlay::LAST_FIRE_MS.store(crate::overlay::now_ms(), Ordering::Relaxed);
                    let pc = p.clone();
                    let fg_at = fg.0 as isize;
                    std::thread::spawn(move || {
                        // 送出前再確認一次遊戲還在最前面（偵測到送出之間視窗可能已被切走）
                        if unsafe { GetForegroundWindow() }.0 as isize != fg_at {
                            return;
                        }
                        match fire(&pc) {
                        Ok(_) => set_msg(&format!("{}：血量低，已按下", pc.exe)),
                        Err(e) => set_msg(&format!("{}：輸出失敗（{}）", pc.exe, e)),
                        }
                    });
                }
            }
            // 魔力
                if let (true, Some(mp)) = (p.mp_on, p.mp) {
                    let now = pixel(ox + mp.x, oy + mp.y);
                    st[i].mp_now = now;
                    st[i].mp_low = now.map(|c| !close(c, mp.rgb, mp.tol.unwrap_or(p.tol))).unwrap_or(false);
                    if MASTER_ON.load(Ordering::Relaxed) && scene_ok && st[i].mp_low {
                        s.mp_streak += 1;
                    } else {
                        s.mp_streak = 0;
                    }
                    let cool = Duration::from_millis(p.mp_cooldown_ms.clamp(100, 60000) as u64);
                    if s.mp_streak >= 2 && s.mp_last_fire.map(|t| t.elapsed() >= cool).unwrap_or(true) {
                        s.mp_streak = 0;
                        s.mp_last_fire = Some(Instant::now());
                        MP_FIRED.fetch_add(1, Ordering::Relaxed);
                        MP_LOG.lock().unwrap().push(Instant::now());
                        let pc = p.clone();
                        let fg_at = fg.0 as isize;
                        std::thread::spawn(move || {
                            if unsafe { GetForegroundWindow() }.0 as isize != fg_at {
                                return;
                            }
                            match fire_mp(&pc) {
                                Ok(_) => set_msg(&format!("{}：魔力低，已按下", pc.exe)),
                                Err(e) => set_msg(&format!("{}：魔力藥水輸出失敗（{}）", pc.exe, e)),
                            }
                        });
                    }
                }
            }
            // 自動拾取：只在遊戲在前台、UI 場景確認通過、而且使用者有在操作時動作
            for (i, p) in profiles.iter().enumerate() {
                if p.enabled && p.pick_on && st[i].active {
                    if let Some((ox, oy)) = origin {
                        pickup_tick(p, &mut states[i], fg, ox, oy);
                    }
                }
            }
            crate::overlay::ACTIVE.store(st.iter().any(|x| x.active), Ordering::Relaxed);
            if let Ok(mut s) = STATUS.lock() {
                *s = st;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_tolerance() {
        assert!(close(0x102030, 0x102030, 0));
        assert!(close(0x102030, 0x1C2C3C, 12));
        assert!(!close(0x102030, 0x1D2030, 12));
        assert!(!close(0xFF0000, 0x000000, 100));
    }

    #[test]
    fn finds_nearest_colored_label() {
        // 100x60 的圖，兩塊橘色 (0xFF8000) 標籤：一塊在 (10..30, 10..20)，一塊在 (60..80, 30..40)
        let (w, h) = (100, 60);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let mut paint = |x0: i32, x1: i32, y0: i32, y1: i32| {
            for y in y0..y1 {
                for x in x0..x1 {
                    let o = ((y * w + x) * 4) as usize;
                    buf[o] = 0x00;
                    buf[o + 1] = 0x80;
                    buf[o + 2] = 0xFF;
                }
            }
        };
        paint(10, 30, 10, 20);
        paint(60, 80, 30, 40);
        let t = find_target(&buf, w, h, &[(0xFF8000, 10)], 12, (65, 35)).unwrap();
        assert!((60..80).contains(&t.0) && (30..40).contains(&t.1));
        assert!(find_target(&buf, w, h, &[(0x00FF00, 10)], 12, (0, 0)).is_none());
        assert!(find_target(&buf, w, h, &[(0xFF8000, 10)], 500, (0, 0)).is_none());
    }

    #[test]
    fn frame_geometry_roundtrip_and_recent_fires() {
        // 1920x1080 畫面區，預設 700x420 往下 40：框的中心要等於畫面中心 + 偏移
        let r = crate::overlay::frame_rect(700, 420, 0, 40, 1920, 1080, 100, 50);
        assert_eq!((r.right - r.left, r.bottom - r.top), (700, 420));
        assert_eq!(((r.left + r.right) / 2 - 100, (r.top + r.bottom) / 2 - 50), (960, 540 + 40));
        // 太大會被限制在畫面區內
        let r = crate::overlay::frame_rect(5000, 5000, 0, 0, 800, 600, 0, 0);
        assert_eq!((r.left, r.top, r.right, r.bottom), (0, 0, 800, 600));
        FIRE_LOG.lock().unwrap().push(Instant::now());
        assert!(recent_fires(60) >= 1);
    }

    #[test]
    fn profile_roundtrip_and_old_config() {
        let p = PotProfile { exe: "a.exe".into(), hp: Some(Pt { x: 1, y: 2, rgb: 3, tol: None }), ..Default::default() };
        let s = serde_json::to_string(&p).unwrap();
        let q: PotProfile = serde_json::from_str(&s).unwrap();
        assert_eq!(q.hp.unwrap().y, 2);
        let d: PotProfile = serde_json::from_str("{\"exe\":\"b.exe\"}").unwrap();
        assert_eq!(d.cooldown_ms, 1500);
        assert!(d.enabled);
    }

    // 需要 ViGEmBus 已安裝；用 XInput 讀回，確認虛擬手把真的收到按鍵
    #[test]
    #[ignore]
    fn virtual_pad_reaches_xinput() {
        use windows::Win32::UI::Input::XboxController::{XInputGetState, XINPUT_STATE};
        pad::submit(0, 0, 0).unwrap();
        std::thread::sleep(Duration::from_millis(2000)); // 讓系統先認得新手把
        let t = std::thread::spawn(|| pad_press("A", 1500));
        let mut seen = false;
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(50));
            for slot in 0..4 {
                let mut st = XINPUT_STATE::default();
                if unsafe { XInputGetState(slot, &mut st) } == 0 && st.Gamepad.wButtons.0 & 0x1000 != 0 {
                    seen = true;
                }
            }
        }
        t.join().unwrap().unwrap();
        assert!(seen, "XInput 沒看到 A 鍵");
    }
}
