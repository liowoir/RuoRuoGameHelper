// 以系統管理員權限執行（選項）。
// 為什麼需要：Windows 不會把「系統管理員視窗在最前面時」的按鍵與滑鼠輸入給一般權限的程式，
// 例如 Hyper-V 的 vmconnect 在最前面時，一般權限的助手看不到 Win 鍵與解鎖快捷鍵。
// 做法：用「工作排程器・最高權限」的隨選工作（沒有觸發條件）啟動，只在第一次設定時跳一次系統管理員確認，
// 之後開機自動執行（登錄檔 Run）啟動的一般權限個體，會用 schtasks /run 轉交給管理員版本，不再跳確認。
use std::os::windows::process::CommandExt;
use std::process::Command;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

const TASK_TRAY: &str = "RuoRuoGameHelper-tray";
const TASK_SHOW: &str = "RuoRuoGameHelper-show";
const NO_WINDOW: u32 = 0x0800_0000;

pub fn is_elevated() -> bool {
    static CACHE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CACHE.get_or_init(is_elevated_now)
}

fn is_elevated_now() -> bool {
    unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let mut e = TOKEN_ELEVATION::default();
        let mut ret = 0u32;
        let ok = GetTokenInformation(tok, TokenElevation, Some(&mut e as *mut _ as *mut _), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut ret).is_ok();
        let _ = CloseHandle(tok);
        ok && e.TokenIsElevated != 0
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn task_xml(exe: &str, args: &str, user: &str) -> String {
    let args = if args.is_empty() { String::new() } else { format!("<Arguments>{}</Arguments>", xml_escape(args)) };
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>若若通用遊戲助手（系統管理員權限，隨選啟動）</Description></RegistrationInfo>
  <Triggers/>
  <Principals><Principal id="A"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
  </Settings>
  <Actions Context="A"><Exec><Command>{exe}</Command>{args}</Exec></Actions>
</Task>"#,
        user = xml_escape(user),
        exe = xml_escape(exe),
        args = args
    )
}

// 建立（或更新）兩個隨選工作；需要系統管理員權限
pub fn install_tasks() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let user = format!("{}\\{}", std::env::var("USERDOMAIN").unwrap_or_default(), std::env::var("USERNAME").unwrap_or_default());
    for (name, args) in [(TASK_TRAY, "--tray"), (TASK_SHOW, "")] {
        let xml = task_xml(&exe.to_string_lossy(), args, &user);
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(xml.encode_utf16().flat_map(|u| u.to_le_bytes()));
        let path = std::env::temp_dir().join(format!("{}.xml", name));
        std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
        let st = Command::new("schtasks").args(["/create", "/tn", name, "/xml"]).arg(&path).arg("/f").creation_flags(NO_WINDOW).status();
        let _ = std::fs::remove_file(&path);
        match st {
            Ok(s) if s.success() => {}
            Ok(s) => return Err(format!("schtasks 建立失敗（{}）", s)),
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

// 啟動管理員版本；成功送出才回傳 true
pub fn run_task(tray: bool) -> bool {
    Command::new("schtasks")
        .args(["/run", "/tn", if tray { TASK_TRAY } else { TASK_SHOW }])
        .creation_flags(NO_WINDOW)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

// 一般權限時，跳出系統管理員確認，請提升後的自己建立工作並啟動；使用者按取消就回傳 false
pub fn launch_installer() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let wide: Vec<u16> = exe.to_string_lossy().encode_utf16().chain([0]).collect();
    unsafe {
        let r = ShellExecuteW(None, w!("runas"), PCWSTR(wide.as_ptr()), w!("--install-admin-task"), PCWSTR::null(), SW_HIDE);
        r.0 as isize > 32
    }
}

// 取消管理員模式：幾秒後用一般權限重開自己（目前這個個體隨後結束）
// 重新啟動自己：等舊的結束後再開新的（視窗會顯示）。設定為管理員時走排程工作，維持管理員權限。
pub fn restart_self(want_admin: bool) {
    let Ok(exe) = std::env::current_exe() else { return };
    let start = if want_admin && is_elevated() {
        format!("schtasks /run /tn {}", TASK_SHOW)
    } else if is_elevated() {
        format!("runas /trustlevel:0x20000 \"\\\"{}\\\" --no-deelevate\"", exe.display())
    } else {
        format!("start \"\" \"{}\"", exe.display())
    };
    let line = format!("/c ping -n 3 127.0.0.1 >nul & {}", start);
    let _ = Command::new("cmd").raw_arg(line).creation_flags(NO_WINDOW).spawn();
}
pub fn relaunch_normal(tray: bool) {
    let Ok(exe) = std::env::current_exe() else { return };
    let line = format!(
        "/c ping -n 3 127.0.0.1 >nul & runas /trustlevel:0x20000 \"\\\"{}\\\" {} --no-deelevate\"",
        exe.display(),
        if tray { "--tray" } else { "" }
    );
    let _ = Command::new("cmd").raw_arg(line).creation_flags(NO_WINDOW).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_has_highest_run_level_and_escapes() {
        let x = task_xml("C:\\A&B\\若若.exe", "--tray", "PC\\me");
        assert!(x.contains("HighestAvailable") && x.contains("<Triggers/>"));
        assert!(x.contains("C:\\A&amp;B\\若若.exe") && x.contains("<Arguments>--tray</Arguments>"));
        assert!(!task_xml("x.exe", "", "u").contains("<Arguments>"));
    }
}
