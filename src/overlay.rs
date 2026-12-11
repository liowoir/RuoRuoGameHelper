// 三選一海克斯疊加：擷取遊戲畫面 → Windows 內建 OCR（繁中）→ 比對海克斯名稱 → 在卡片上方顯示國服數據
// 全程只讀取螢幕畫面；覆蓋層為透明點擊穿透、不搶焦點、且排除在螢幕擷取之外。
use crate::augments::{Aug, AugRef};
use crate::champ::{self, Rank};
use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::*;

pub static IN_GAME: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Default)]
struct Panel {
    lines: Vec<String>,
    color: u32, // BGR：依本次三選一的相對勝率
}

static PANELS: Mutex<Vec<Panel>> = Mutex::new(Vec::new());

fn log_path() -> std::path::PathBuf {
    let d = crate::app_dir().join("overlay_debug");
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn dlog(msg: &str) {
    let p = log_path().join("overlay.log");
    if let Ok(md) = std::fs::metadata(&p) {
        if md.len() > 1_500_000 {
            let _ = std::fs::remove_file(&p);
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(f, "[{}] {}", chrono::Local::now().format("%H:%M:%S"), msg);
    }
}

// ---------- 視窗（覆蓋層） ----------
unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_PAINT {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let idx = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as usize;
        let panel = PANELS.lock().ok().and_then(|p| p.get(idx).cloned()).unwrap_or_default();
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let bg = CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x00302020));
        FillRect(hdc, &rc, bg);
        let _ = DeleteObject(bg.into());
        let border = CreateSolidBrush(windows::Win32::Foundation::COLORREF(panel.color));
        for i in 0..3 {
            let r = RECT { left: rc.left + i, top: rc.top + i, right: rc.right - i, bottom: rc.bottom - i };
            let _ = FrameRect(hdc, &r, border);
        }
        let _ = DeleteObject(border.into());
        SetBkMode(hdc, TRANSPARENT);
        let h = rc.bottom - rc.top;
        let line_h = (h - 8) / panel.lines.len().max(1) as i32;
        let font = CreateFontW(-(line_h * 3 / 4), 0, 0, 0, 700, 0, 0, 0, FONT_CHARSET(1), FONT_OUTPUT_PRECISION(0), FONT_CLIP_PRECISION(0), FONT_QUALITY(4), 0, w!("Microsoft JhengHei UI"));
        let old = SelectObject(hdc, font.into());
        for (i, l) in panel.lines.iter().enumerate() {
            let color = if i == 0 { panel.color } else { 0x00F0F0F0 };
            SetTextColor(hdc, windows::Win32::Foundation::COLORREF(color));
            let mut r = RECT { left: rc.left + 8, top: rc.top + 4 + i as i32 * line_h, right: rc.right - 6, bottom: rc.top + 4 + (i as i32 + 1) * line_h };
            let mut wide: Vec<u16> = l.encode_utf16().collect();
            DrawTextW(hdc, &mut wide, &mut r, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        }
        SelectObject(hdc, old);
        let _ = DeleteObject(font.into());
        let _ = EndPaint(hwnd, &ps);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

unsafe fn make_panel(idx: usize) -> Option<HWND> {
    let hinst = GetModuleHandleW(PCWSTR::null()).ok()?;
    let hwnd = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
        w!("RuoRuoGameHelperOverlay"),
        w!(""),
        WS_POPUP,
        0,
        0,
        10,
        10,
        None,
        None,
        Some(hinst.into()),
        None,
    )
    .ok()?;
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, idx as isize);
    let _ = SetLayeredWindowAttributes(hwnd, windows::Win32::Foundation::COLORREF(0), 232, LWA_ALPHA);
    // 讓覆蓋層不出現在螢幕擷取內，避免被 OCR 讀到自己
    let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
    Some(hwnd)
}

fn hide_all(wins: &[HWND]) {
    for h in wins {
        unsafe {
            let _ = ShowWindow(*h, SW_HIDE);
        }
    }
}

// ---------- 擷取 ----------
fn capture(x: i32, y: i32, w: i32, h: i32) -> Option<Vec<u8>> {
    unsafe {
        let hdc = GetDC(None);
        if hdc.is_invalid() {
            return None;
        }
        let mem = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        let old = SelectObject(mem, bmp.into());
        let ok = BitBlt(mem, 0, 0, w, h, Some(hdc), x, y, SRCCOPY | CAPTUREBLT).is_ok();
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = w;
        bi.bmiHeader.biHeight = -h;
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        bi.bmiHeader.biCompression = BI_RGB.0;
        let lines = GetDIBits(mem, bmp, 0, h as u32, Some(buf.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, hdc);
        if !ok || lines == 0 {
            return None;
        }
        for px in buf.chunks_exact_mut(4) {
            px[3] = 255;
        }
        Some(buf)
    }
}

fn save_bmp_half(buf: &[u8], w: i32, h: i32, path: &std::path::Path) {
    let (nw, nh) = (w / 2, h / 2);
    let mut out = Vec::with_capacity((nw * nh * 3 + 54) as usize);
    let row_pad = (4 - (nw * 3) % 4) % 4;
    let size = 54 + (nw * 3 + row_pad) * nh;
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(size as u32).to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0, 54, 0, 0, 0, 40, 0, 0, 0]);
    out.extend_from_slice(&nw.to_le_bytes());
    out.extend_from_slice(&nh.to_le_bytes());
    out.extend_from_slice(&[1, 0, 24, 0, 0, 0, 0, 0]);
    out.extend_from_slice(&((size - 54) as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);
    for y in (0..nh).rev() {
        for x in 0..nw {
            let i = (((y * 2) * w + x * 2) * 4) as usize;
            out.extend_from_slice(&buf[i..i + 3]);
        }
        out.extend(std::iter::repeat(0).take(row_pad as usize));
    }
    let _ = std::fs::write(path, out);
}

// ---------- OCR ----------
struct OcrLine {
    text: String,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

fn ocr(buf: &[u8], w: i32, h: i32, engine: &windows::Media::Ocr::OcrEngine) -> Option<Vec<OcrLine>> {
    use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
    use windows::Storage::Streams::DataWriter;
    // 前處理：遊戲介面多為深底亮字，轉成亮底深字（灰階反相）後 OCR 辨識率較高
    let mut pre = buf.to_vec();
    let mean: u64 = pre.chunks_exact(4).step_by(7).map(|p| (p[0] as u64 + p[1] as u64 + p[2] as u64) / 3).sum::<u64>() / (pre.len() as u64 / 28).max(1);
    let invert = mean < 128;
    for p in pre.chunks_exact_mut(4) {
        let g = ((p[0] as u32 * 29 + p[1] as u32 * 150 + p[2] as u32 * 77) >> 8) as u8;
        let v = if invert { 255 - g } else { g };
        p[0] = v;
        p[1] = v;
        p[2] = v;
    }
    let writer = DataWriter::new().ok()?;
    writer.WriteBytes(&pre).ok()?;
    let ibuf = writer.DetachBuffer().ok()?;
    let bmp = SoftwareBitmap::CreateCopyFromBuffer(&ibuf, BitmapPixelFormat::Bgra8, w, h).ok()?;
    let res = engine.RecognizeAsync(&bmp).ok()?.join().ok()?;
    let mut out = Vec::new();
    for line in res.Lines().ok()? {
        let text = line.Text().ok()?.to_string();
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, 0f32, 0f32);
        for wd in line.Words().ok()? {
            if let Ok(r) = wd.BoundingRect() {
                x0 = x0.min(r.X);
                y0 = y0.min(r.Y);
                x1 = x1.max(r.X + r.Width);
                y1 = y1.max(r.Y + r.Height);
            }
        }
        if x1 > x0 {
            out.push(OcrLine { text, x: x0, y: y0, w: x1 - x0, h: y1 - y0 });
        }
    }
    Some(out)
}

fn norm(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace() && !"·・,.，。:：!！?？-—_~()（）[]【】「」'\"".contains(*c)).collect()
}

fn lev(a: &[char], b: &[char], limit: usize) -> usize {
    if a.len().abs_diff(b.len()) > limit {
        return limit + 1;
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let c = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + c);
        }
        prev = cur;
    }
    prev[b.len()]
}

struct Hit {
    aug: Aug,
    cx: f32,
    top: f32,
    nh: f32,
}

fn match_lines(lines: &[OcrLine], names: &[(Vec<char>, usize)], augs: &[Aug]) -> Vec<Hit> {
    let mut hits: Vec<Hit> = Vec::new();
    let mut cands: Vec<(String, f32, f32, f32, f32)> = lines.iter().map(|l| (norm(&l.text), l.x, l.y, l.w, l.h)).collect();
    // 名稱過長換行時，把垂直相鄰的兩行合併再比一次
    for i in 0..lines.len() {
        for j in 0..lines.len() {
            if i != j && (lines[j].y - (lines[i].y + lines[i].h)).abs() < lines[i].h * 0.9 && (lines[j].x + lines[j].w / 2.0 - lines[i].x - lines[i].w / 2.0).abs() < lines[i].w.max(lines[j].w) * 0.6 && lines[j].y > lines[i].y {
                cands.push((norm(&format!("{}{}", lines[i].text, lines[j].text)), lines[i].x.min(lines[j].x), lines[i].y, lines[i].w.max(lines[j].w), lines[i].h + lines[j].h));
            }
        }
    }
    for (t, x, y, w, h) in cands {
        let tc: Vec<char> = t.chars().collect();
        if tc.len() < 2 {
            continue;
        }
        let mut best: Option<(usize, usize)> = None; // (距離, index)
        for (ni, (nc, _)) in names.iter().enumerate() {
            if nc.len() < 2 || nc.len().abs_diff(tc.len()) > 2 {
                continue;
            }
            let limit = if nc.len() >= 6 { 2 } else if nc.len() >= 4 { 1 } else { 0 };
            let d = lev(&tc, nc, limit);
            if d <= limit && best.map(|b| d < b.0).unwrap_or(true) {
                best = Some((d, ni));
            }
        }
        if let Some((_, ni)) = best {
            let ai = names[ni].1;
            if !hits.iter().any(|hh| hh.aug.id == augs[ai].id) {
                hits.push(Hit { aug: augs[ai].clone(), cx: x + w / 2.0, top: y, nh: h });
            }
        }
    }
    hits
}

// ---------- 主迴圈 ----------
pub fn spawn(aug: AugRef, enabled: Arc<AtomicBool>, dy_pct: Arc<Mutex<f32>>) {
    std::thread::spawn(move || run(aug, enabled, dy_pct));
}

fn find_game() -> Option<(HWND, RECT)> {
    unsafe {
        let h = FindWindowW(w!("RiotWindowClass"), PCWSTR::null()).ok()?;
        if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
            return None;
        }
        let mut r = RECT::default();
        GetWindowRect(h, &mut r).ok()?;
        Some((h, r))
    }
}

fn run(aug: AugRef, enabled: Arc<AtomicBool>, dy_pct: Arc<Mutex<f32>>) {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
        let hinst = match GetModuleHandleW(PCWSTR::null()) {
            Ok(h) => h,
            Err(_) => return,
        };
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst.into(), lpszClassName: w!("RuoRuoGameHelperOverlay"), ..Default::default() };
        RegisterClassW(&wc);
    }
    *PANELS.lock().unwrap() = vec![Panel::default(); 3];
    let wins: Vec<HWND> = (0..3).filter_map(|i| unsafe { make_panel(i) }).collect();
    if wins.len() < 3 {
        dlog("覆蓋層視窗建立失敗");
        return;
    }
    let engine = unsafe {
        use windows::Globalization::Language;
        Language::CreateLanguage(&HSTRING::from("zh-Hant-TW")).ok().and_then(|l| windows::Media::Ocr::OcrEngine::TryCreateFromLanguage(&l).ok())
    };
    let Some(engine) = engine else {
        dlog("無法建立繁中 OCR 引擎（可能缺少語言包）");
        return;
    };
    dlog("覆蓋層已啟動");

    let mut names: Vec<(Vec<char>, usize)> = Vec::new();
    let mut augs: Vec<Aug> = Vec::new();
    let mut names_stamp = 0u64;
    let mut miss = 0u32;
    let mut last_scan = Instant::now() - Duration::from_secs(10);
    let mut last_debug = Instant::now() - Duration::from_secs(100);
    let mut shown = false;

    loop {
        // 處理視窗訊息
        unsafe {
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
        std::thread::sleep(Duration::from_millis(80));

        let active = enabled.load(Ordering::Relaxed) && IN_GAME.load(Ordering::Relaxed);
        let game = if active { find_game() } else { None };
        let fg_ok = game.as_ref().map(|(h, _)| unsafe { GetForegroundWindow() == *h }).unwrap_or(false);
        if !IN_GAME.load(Ordering::Relaxed) {
            champ::reset();
        } else if active {
            champ::tick();
        }
        if !fg_ok {
            if shown {
                hide_all(&wins);
                shown = false;
            }
            miss = 0;
            std::thread::sleep(Duration::from_millis(300));
            continue;
        }
        if last_scan.elapsed() < Duration::from_millis(700) {
            continue;
        }
        last_scan = Instant::now();
        let (_, gr) = game.unwrap();
        let (gw, gh) = (gr.right - gr.left, gr.bottom - gr.top);
        if gw < 800 || gh < 450 {
            continue;
        }

        // 資料（名稱表）
        {
            let st = aug.lock().unwrap();
            if st.cache.fetched_at != names_stamp || augs.is_empty() {
                augs = st.cache.augs.clone();
                names = augs.iter().enumerate().filter(|(_, a)| !a.name_tw.is_empty()).map(|(i, a)| (norm(&a.name_tw).chars().collect(), i)).collect();
                names_stamp = st.cache.fetched_at;
            }
        }
        if names.is_empty() {
            continue;
        }

        // 每 30 秒存一張縮小的整個遊戲畫面，供校準版面位置（只保留最近 8 張）
        if crate::DEBUG_LOG.load(Ordering::Relaxed) && last_debug.elapsed() > Duration::from_secs(30) {
            last_debug = Instant::now();
            if let Some(full) = capture(gr.left, gr.top, gw, gh) {
                let p = log_path().join(format!("shot_{}.bmp", chrono::Local::now().format("%H%M%S")));
                save_bmp_half(&full, gw, gh, &p);
                if let Ok(rd) = std::fs::read_dir(log_path()) {
                    let mut shots: Vec<_> = rd.filter_map(|e| e.ok()).filter(|e| e.file_name().to_string_lossy().starts_with("shot_")).collect();
                    shots.sort_by_key(|e| e.file_name());
                    while shots.len() > 8 {
                        let _ = std::fs::remove_file(shots.remove(0).path());
                    }
                }
            }
        }

        // 只 OCR 畫面中央區域（卡片出現的位置）
        let (cx0, cy0, cw, ch) = ((gw as f32 * 0.10) as i32, (gh as f32 * 0.20) as i32, (gw as f32 * 0.80) as i32, (gh as f32 * 0.65) as i32);
        let Some(buf) = capture(gr.left + cx0, gr.top + cy0, cw, ch) else { continue };
        let Some(lines) = ocr(&buf, cw, ch, &engine) else { continue };
        let hits = match_lines(&lines, &names, &augs);

        // 三選一判定：至少 2 個不同海克斯，位於相近高度、水平位置分開
        let mut offered: Vec<&Hit> = Vec::new();
        if hits.len() >= 2 {
            let base = hits.iter().map(|h| h.top).fold(f32::MAX, f32::min);
            offered = hits.iter().filter(|h| (h.top - base).abs() < ch as f32 * 0.12).collect();
            offered.sort_by(|a, b| a.cx.partial_cmp(&b.cx).unwrap());
            let spread_ok = offered.windows(2).all(|p| p[1].cx - p[0].cx > cw as f32 * 0.12);
            if offered.len() < 2 || !spread_ok {
                offered.clear();
            }
        }
        if !offered.is_empty() {
            miss = 0;
            let dy = *dy_pct.lock().unwrap();
            let s = gh as f32 / 1440.0;
            let (pw, ph) = ((330.0 * s) as i32, (92.0 * s) as i32);
            let mut p = PANELS.lock().unwrap();
            // 有角色資料就用角色勝率排序；認不到角色才退回全英雄勝率（兩種不混著比）
            let hero = champ::current();
            let rates: Vec<Option<f32>> = offered
                .iter()
                .take(3)
                .map(|h| match &hero {
                    Some(c) => c.augs.get(&h.aug.id).map(|x| x.winrate),
                    None => Some(h.aug.winrate),
                })
                .collect();
            let ranks = champ::rank(&rates);
            for (i, hit) in offered.iter().take(3).enumerate() {
                let a = &hit.aug;
                let (first, second) = match &hero {
                    Some(c) => match c.augs.get(&a.id) {
                        Some(x) => (format!("{} 勝率 {:.1}%", c.name, x.winrate), format!("局數 {}　全英雄 {:.1}%", champ::games_text(x.games), a.winrate)),
                        None => (format!("{} 無足夠資料", c.name), format!("全英雄 {:.1}%　{}", a.winrate, a.rarity)),
                    },
                    None => (format!("全英雄勝率 {:.1}%", a.winrate), "尚未取得角色資料".to_string()),
                };
                let color = match ranks[i] {
                    Rank::Best => 0x0060E060,   // 綠
                    Rank::Worst => 0x005A5AFF,  // 紅
                    Rank::Middle => 0x00F0F0F0, // 白
                    Rank::NoData => 0x00A0A0A0, // 灰
                };
                p[i] = Panel { lines: vec![first, second], color };
                let x = gr.left + cx0 + hit.cx as i32 - pw / 2;
                let y = gr.top + cy0 + hit.top as i32 - ph - (dy * gh as f32) as i32;
                unsafe {
                    let _ = SetWindowPos(wins[i], Some(HWND_TOPMOST), x, y.max(gr.top + 4), pw, ph, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                    let _ = InvalidateRect(Some(wins[i]), None, true);
                }
            }
            for i in offered.len().min(3)..3 {
                unsafe {
                    let _ = ShowWindow(wins[i], SW_HIDE);
                }
            }
            drop(p);
            if !shown {
                let names: Vec<String> = offered.iter().map(|h| format!("{}({:.1}%)", h.aug.name_tw, h.aug.winrate)).collect();
                dlog(&format!("偵測到三選一：{}", names.join(" / ")));
                for l in &lines {
                    dlog(&format!("  OCR '{}' @({:.0},{:.0} {:.0}x{:.0})", l.text, l.x, l.y, l.w, l.h));
                }
            }
            shown = true;
        } else {
            miss += 1;
            if shown && miss >= 2 {
                hide_all(&wins);
                shown = false;
                dlog("選取完畢或卡片消失，已移除覆蓋層");
            }
        }
    }
}

#[allow(dead_code)]
fn _unused(_: HashMap<u32, u32>) {}

// 自我測試：在記憶體畫布上用 GDI 畫出三個海克斯名稱，走一次 OCR + 比對流程，結果寫入 overlay_debug\selftest.txt
pub fn selftest(aug: &crate::augments::Cache) {
    let mut out = String::new();
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    let augs = aug.augs.clone();
    let names: Vec<(Vec<char>, usize)> = augs.iter().enumerate().filter(|(_, a)| !a.name_tw.is_empty()).map(|(i, a)| (norm(&a.name_tw).chars().collect(), i)).collect();
    let pick: Vec<&Aug> = augs.iter().filter(|a| !a.name_tw.is_empty()).take(3).collect();
    out += &format!("名稱表 {} 筆；測試名稱：{}\n", names.len(), pick.iter().map(|a| a.name_tw.as_str()).collect::<Vec<_>>().join(" / "));
    let (w, h) = (1600i32, 700i32);
    let buf = unsafe {
        let hdc = GetDC(None);
        let mem = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        let old = SelectObject(mem, bmp.into());
        let rc = RECT { left: 0, top: 0, right: w, bottom: h };
        let br = CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x00201810));
        FillRect(mem, &rc, br);
        let _ = DeleteObject(br.into());
        SetBkMode(mem, TRANSPARENT);
        SetTextColor(mem, windows::Win32::Foundation::COLORREF(0x00E8F0F8));
        let font = CreateFontW(-34, 0, 0, 0, 700, 0, 0, 0, FONT_CHARSET(1), FONT_OUTPUT_PRECISION(0), FONT_CLIP_PRECISION(0), FONT_QUALITY(4), 0, w!("Microsoft JhengHei UI"));
        let of = SelectObject(mem, font.into());
        for (i, a) in pick.iter().enumerate() {
            let mut r = RECT { left: 100 + i as i32 * 500, top: 300, right: 520 + i as i32 * 500, bottom: 350 };
            let mut wide: Vec<u16> = a.name_tw.encode_utf16().collect();
            DrawTextW(mem, &mut wide, &mut r, DT_CENTER | DT_SINGLELINE);
        }
        SelectObject(mem, of);
        let _ = DeleteObject(font.into());
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = w;
        bi.bmiHeader.biHeight = -h;
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        bi.bmiHeader.biCompression = BI_RGB.0;
        GetDIBits(mem, bmp, 0, h as u32, Some(buf.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, hdc);
        for px in buf.chunks_exact_mut(4) {
            px[3] = 255;
        }
        buf
    };
    let engine = unsafe {
        use windows::Globalization::Language;
        Language::CreateLanguage(&HSTRING::from("zh-Hant-TW")).ok().and_then(|l| windows::Media::Ocr::OcrEngine::TryCreateFromLanguage(&l).ok())
    };
    match engine {
        None => out += "OCR 引擎建立失敗\n",
        Some(e) => match ocr(&buf, w, h, &e) {
            None => out += "OCR 執行失敗\n",
            Some(lines) => {
                for l in &lines {
                    out += &format!("OCR '{}' @({:.0},{:.0} {:.0}x{:.0})\n", l.text, l.x, l.y, l.w, l.h);
                }
                let hits = match_lines(&lines, &names, &augs);
                out += &format!("比對到 {} 個：{}\n", hits.len(), hits.iter().map(|h| format!("{}({:.1}%)", h.aug.name_tw, h.aug.winrate)).collect::<Vec<_>>().join(" / "));
            }
        },
    }
    let _ = std::fs::write(log_path().join("selftest.txt"), out);
}
