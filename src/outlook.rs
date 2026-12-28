//! Прячет окна Outlook с панели задач и возвращает их обратно.
use crate::settings;
use windows::core::{w, BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

pub struct Outlook {
    processes: Vec<String>,
    hidden: Vec<isize>,
}

fn hwnd(h: isize) -> HWND { HWND(h as *mut _) }

fn process_name(h: HWND) -> Option<String> {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let r = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(p);
        r.ok()?;
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        Some(path.rsplit('\\').next()?.to_lowercase())
    }
}

fn top_level_windows() -> Vec<HWND> {
    unsafe extern "system" fn add(h: HWND, l: LPARAM) -> BOOL {
        (*(l.0 as *mut Vec<HWND>)).push(h);
        true.into()
    }
    let mut v: Vec<HWND> = Vec::new();
    unsafe { let _ = EnumWindows(Some(add), LPARAM(&mut v as *mut _ as isize)); }
    v
}

impl Outlook {
    pub fn new(processes: Vec<String>) -> Self {
        let mut o = Self { processes, hidden: vec![] };
        o.hidden = settings::hidden_windows().into_iter()
            .filter(|&h| o.is_hidden(h) && o.owns(hwnd(h))).collect();
        for h in top_level_windows() {
            if unsafe { IsIconic(h) }.as_bool() { o.hide(h); }
        }
        o
    }

    fn owns(&self, h: HWND) -> bool {
        process_name(h).is_some_and(|n| self.processes.contains(&n))
    }

    fn is_hidden(&self, h: isize) -> bool {
        unsafe { IsWindow(Some(hwnd(h))).as_bool() && !IsWindowVisible(hwnd(h)).as_bool() }
    }

    /// Обычное видимое окно Outlook, а не служебное или всплывающее.
    fn is_main(&self, h: HWND) -> bool {
        unsafe {
            IsWindowVisible(h).as_bool()
                && GetWindow(h, GW_OWNER).unwrap_or_default().is_invalid()
                && GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 == 0
                && GetWindowTextLengthW(h) > 0
                && self.owns(h)
        }
    }

    /// Пользователь сейчас работает в Outlook.
    pub fn in_front(&self) -> bool { self.owns(unsafe { GetForegroundWindow() }) }

    pub fn hide(&mut self, h: HWND) {
        if !self.is_main(h) { return; }
        self.hidden.retain(|&x| x != h.0 as isize);
        self.hidden.push(h.0 as isize);
        // Сначала запоминаем, потом прячем: после сбоя окно можно будет вернуть.
        settings::set_hidden_windows(&self.hidden);
        unsafe { let _ = ShowWindowAsync(h, SW_HIDE); }
    }

    pub fn hide_all(&mut self) {
        for h in top_level_windows() { self.hide(h); }
    }

    pub fn has_hidden(&self) -> bool {
        self.hidden.iter().any(|&h| self.is_hidden(h))
    }

    pub fn restore_hidden(&mut self) -> bool {
        let list: Vec<_> = std::mem::take(&mut self.hidden).into_iter()
            .filter(|&h| self.is_hidden(h)).collect();
        for &h in &list { show(hwnd(h)); }
        settings::set_hidden_windows(&[]);
        !list.is_empty()
    }

    /// Показывает Outlook: спрятанный, открытый за другими окнами или незапущенный.
    pub fn open(&mut self) {
        if self.restore_hidden() { return; }
        if let Some(h) = top_level_windows().into_iter().find(|&h| self.is_main(h)) {
            show(h);
            return;
        }
        unsafe {
            let r = ShellExecuteW(None, w!("open"),
                w!("shell:AppsFolder\\Microsoft.OutlookForWindows_8wekyb3d8bbwe!Microsoft.OutlookforWindows"),
                PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
            if r.0 as isize <= 32 {
                ShellExecuteW(None, w!("open"), w!("outlook.exe"), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
            }
        }
    }
}

fn show(h: HWND) {
    unsafe {
        let _ = ShowWindowAsync(h, if IsIconic(h).as_bool() { SW_RESTORE } else { SW_SHOW });
        let _ = SetForegroundWindow(h);
    }
}
