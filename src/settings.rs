//! Настройки в HKCU\Software\OutlookWidget. Тексты писем на диск не пишутся.
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::System::Registry::*;

const KEY: PCWSTR = w!("Software\\OutlookWidget");
const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_NAME: PCWSTR = w!("OutlookWidget");

fn read_dword(key: PCWSTR, name: &str) -> Option<u32> {
    let (mut v, mut len) = (0u32, 4u32);
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key, &HSTRING::from(name), RRF_RT_REG_DWORD, None,
            Some(&mut v as *mut u32 as *mut _), Some(&mut len))
    };
    r.is_ok().then_some(v)
}

pub fn get(name: &str) -> Option<i32> {
    read_dword(KEY, name).map(|v| v as i32)
}

pub fn set(name: &str, value: i32) {
    unsafe {
        let _ = RegSetKeyValueW(HKEY_CURRENT_USER, KEY, &HSTRING::from(name), REG_DWORD.0,
            Some(&value as *const i32 as *const _), 4);
    }
}

fn read_string(key: PCWSTR, name: PCWSTR) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key, name, RRF_RT_REG_SZ, None,
            Some(buf.as_mut_ptr() as *mut _), Some(&mut len))
    };
    r.is_ok().then(|| String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]))
}

fn write_string(key: PCWSTR, name: PCWSTR, value: &str) -> bool {
    let wide: Vec<u16> = value.encode_utf16().chain([0]).collect();
    unsafe {
        RegSetKeyValueW(HKEY_CURRENT_USER, key, name, REG_SZ.0,
            Some(wide.as_ptr() as *const _), (wide.len() * 2) as u32).is_ok()
    }
}

/// Окна, спрятанные прошлым запуском: нужны, чтобы вернуть их после сбоя виджета.
pub fn hidden_windows() -> Vec<isize> {
    read_string(KEY, w!("Hidden")).unwrap_or_default()
        .split(',').filter_map(|s| s.parse().ok()).collect()
}

pub fn set_hidden_windows(list: &[isize]) {
    let s = list.iter().map(|h| h.to_string()).collect::<Vec<_>>().join(",");
    write_string(KEY, w!("Hidden"), &s);
}

fn run_command() -> Option<String> {
    Some(format!("\"{}\"", std::env::current_exe().ok()?.display()))
}

pub fn autostart() -> bool {
    read_string(RUN, RUN_NAME).is_some_and(|v| Some(v) == run_command())
}

pub fn set_autostart(on: bool) {
    if !on {
        unsafe { let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, RUN_NAME); }
    } else if let Some(cmd) = run_command() {
        write_string(RUN, RUN_NAME, &cmd);
    }
}
