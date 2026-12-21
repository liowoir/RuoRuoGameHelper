// 單一執行個體：新開的程式會請舊的結束（舊版不認得通知時直接關掉），再接手。
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{CreateEventW, CreateMutexW, OpenEventW, OpenMutexW, OpenProcess, SetEvent, TerminateProcess, WaitForSingleObject, EVENT_MODIFY_STATE, INFINITE, PROCESS_TERMINATE, SYNCHRONIZATION_SYNCHRONIZE};
use windows::Win32::UI::WindowsAndMessaging::ClipCursor;

// 本程式（含舊名稱）的執行檔
const NAMES: [&str; 5] = ["若若通用遊戲助手.exe", "RuoRuoGameHelper.exe", "LOL輔助程式.exe", "LOL邀請記錄器.exe", "lol_invite_log.exe"];

fn alive() -> bool {
    unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, w!("RuoRuo.GameHelper.mutex")) {
            Ok(h) => {
                let _ = CloseHandle(h);
                true
            }
            Err(_) => false,
        }
    }
}

fn others() -> Vec<u32> {
    let me = std::process::id();
    crate::procs::list()
        .unwrap_or_default()
        .into_iter()
        .filter(|(pid, name)| *pid != me && NAMES.iter().any(|n| name.eq_ignore_ascii_case(n)))
        .map(|(pid, _)| pid)
        .collect()
}

// 只對名稱符合本程式的 pid 開 handle
fn kill(pid: u32) -> bool {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) else { return false };
        let ok = TerminateProcess(h, 1).is_ok();
        let _ = CloseHandle(h);
        ok
    }
}

pub fn take_over() {
    // 1. 新版舊個體：發通知讓它自己放開滑鼠後結束
    unsafe {
        if let Ok(e) = OpenEventW(EVENT_MODIFY_STATE, false, w!("RuoRuo.GameHelper.quit")) {
            let _ = SetEvent(e);
            let _ = CloseHandle(e);
        }
    }
    let t0 = Instant::now();
    while alive() && t0.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(100));
    }
    // 2. 還在的（沒回應或舊名稱的版本）直接關閉
    let mut killed = false;
    for pid in others() {
        killed |= kill(pid);
    }
    let t0 = Instant::now();
    while killed && !others().is_empty() && t0.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(100));
    }
    if killed {
        // 被強制關閉的程式可能還沒放開滑鼠限制
        unsafe {
            let _ = ClipCursor(None);
        }
    }
    // 3. 接手，並等下一個新個體的通知
    unsafe {
        // 兩個 handle 都持有到程式結束
        let _ = CreateMutexW(None, false, w!("RuoRuo.GameHelper.mutex"));
        if let Ok(e) = CreateEventW(None, false, false, w!("RuoRuo.GameHelper.quit")) {
            let raw = e.0 as isize;
            std::thread::spawn(move || {
                WaitForSingleObject(windows::Win32::Foundation::HANDLE(raw as *mut _), INFINITE);
                crate::mouse::release_clip();
                std::process::exit(0);
            });
        }
    }
}
