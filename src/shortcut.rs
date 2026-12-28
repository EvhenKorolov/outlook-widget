//! Ярлык виджета на рабочем столе.
use crate::settings;
use std::path::{Path, PathBuf};
use windows::core::{w, Interface, Result, HSTRING};
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::*;

fn path() -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Desktop, KNOWN_FOLDER_FLAG(0), None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        Some(PathBuf::from(s?).join("Outlook Widget.lnk"))
    }
}

pub fn exists() -> bool { path().is_some_and(|p| p.exists()) }

fn create(at: &Path) -> Result<()> {
    let exe = std::env::current_exe().unwrap_or_default();
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let r = (|| {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            link.SetPath(&HSTRING::from(exe.as_path()))?;
            if let Some(dir) = exe.parent() { link.SetWorkingDirectory(&HSTRING::from(dir))?; }
            link.SetDescription(w!("Виджет писем Outlook"))?;
            link.cast::<IPersistFile>()?.Save(&HSTRING::from(at), true)
        })();
        CoUninitialize();
        r
    }
}

pub fn set(on: bool) {
    let Some(p) = path() else { return };
    if on {
        // Свой поток, чтобы не менять режим COM у потока окна.
        let _ = std::thread::spawn(move || create(&p)).join();
    } else {
        let _ = std::fs::remove_file(p);
    }
}

/// При первом запуске ярлык появляется сам. Удалённый пользователем больше не создаётся.
pub fn first_run() {
    if settings::get("Shortcut").is_none() {
        settings::set("Shortcut", 1);
        if !exists() { set(true); }
    }
}
