// 查執行中的程式名稱：只用系統快照，不對任何程式開 handle、不讀別人的記憶體。
// 不要換回 sysinfo 或對別的程式 OpenProcess：Vanguard (vgk.sys) 會記錄碰到它保護程式的一方，
// 來源是中文檔名的 exe 時它會寫爆緩衝區，整台電腦藍屏 0x50（2026-12-13、12-17 實際發生）。
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};

/// (pid, 執行檔名稱)；快照失敗回傳 None
pub fn list() -> Option<Vec<(u32, String)>> {
    let mut out = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let n = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
            out.push((e.th32ProcessID, String::from_utf16_lossy(&e.szExeFile[..n])));
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    if out.is_empty() { None } else { Some(out) }
}

pub fn name_of(pid: u32) -> Option<String> {
    list()?.into_iter().find(|(p, _)| *p == pid).map(|(_, n)| n)
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_self() {
        let me = std::process::id();
        let exe = std::env::current_exe().unwrap();
        let want = exe.file_name().unwrap().to_string_lossy().to_string();
        assert!(super::name_of(me).unwrap().eq_ignore_ascii_case(&want));
    }
}
