//! Место карточки на экране: свободное или закреплённое у края.
use crate::settings;
use crate::ui::{H, M, W};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;

/// Отступ от края экрана и расстояние, с которого карточка прилипает.
const GAP: i32 = 16;
const SNAP: i32 = 48;

/// Названия мест; номер места — индекс плюс один, 0 означает «свободно».
pub const NAMES: [&str; 8] = [
    "Слева вверху", "Вверху по центру", "Справа вверху",
    "Слева по центру", "Справа по центру",
    "Слева внизу", "Внизу по центру", "Справа внизу",
];
const BOTTOM_RIGHT: usize = 8;

/// Левый верхний угол карточки размером `size` для места `anchor` (1..=8).
fn spot(area: RECT, size: (i32, i32), gap: i32, anchor: usize) -> (i32, i32) {
    let cell = if anchor <= 4 { anchor - 1 } else { anchor }; // середина сетки 3x3 пропущена
    let along = |k: usize, lo: i32, hi: i32, len: i32| match k {
        0 => lo + gap,
        1 => lo + (hi - lo - len) / 2,
        _ => hi - len - gap,
    };
    (along(cell % 3, area.left, area.right, size.0), along(cell / 3, area.top, area.bottom, size.1))
}

fn nearest(area: RECT, size: (i32, i32), gap: i32, reach: i32, at: (i32, i32)) -> Option<usize> {
    (1..=8).map(|a| {
        let p = spot(area, size, gap, a);
        ((p.0 - at.0).abs().max((p.1 - at.1).abs()), a)
    }).min().filter(|(d, _)| *d <= reach).map(|(_, a)| a)
}

pub fn anchor() -> usize {
    // Без сохранённого места виджет встаёт справа внизу.
    let default = if settings::get("X").is_some() { 0 } else { BOTTOM_RIGHT as i32 };
    settings::get("Anchor").unwrap_or(default).clamp(0, 8) as usize
}

pub fn locked() -> bool { settings::get("Locked").unwrap_or(0) != 0 }

struct Place { area: RECT, size: (i32, i32), gap: i32, reach: i32 }

unsafe fn on_monitor(m: HMONITOR) -> Place {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = GetMonitorInfoW(m, &mut info);
    let (mut dpi, mut y) = (96, 96);
    let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dpi, &mut y);
    let s = |v: i32| v * dpi as i32 / 96;
    Place { area: info.rcWork, size: (s(W), s(H)), gap: s(GAP), reach: s(SNAP) }
}

fn scale(hwnd: HWND, v: i32) -> i32 { v * unsafe { GetDpiForWindow(hwnd) } as i32 / 96 }

/// Вокруг карточки в окне есть поля для тени.
unsafe fn move_card(hwnd: HWND, (x, y): (i32, i32)) {
    // Перенос на другой монитор может сменить DPI, поэтому размер задаём вторым вызовом.
    for flags in [SWP_NOSIZE, SET_WINDOW_POS_FLAGS(0)] {
        let m = scale(hwnd, M);
        let _ = SetWindowPos(hwnd, None, x - m, y - m, scale(hwnd, W + 2 * M), scale(hwnd, H + 2 * M),
            flags | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

fn save(anchor: usize, (x, y): (i32, i32)) {
    settings::set("X", x);
    settings::set("Y", y);
    settings::set("Anchor", anchor as i32);
}

/// Возвращает карточку на сохранённое место. Если монитор отключён, временно ставит
/// её на другой, а сохранённое место не трогает: оно пригодится, когда монитор вернётся.
pub unsafe fn restore(hwnd: HWND) {
    let saved = settings::get("X").zip(settings::get("Y"));
    let corner = saved.map_or(POINT::default(), |(x, y)| POINT { x: x + 40, y: y + 40 });
    let exact = MonitorFromPoint(corner, MONITOR_DEFAULTTONULL);
    match (anchor(), saved) {
        (0, Some(p)) if !exact.is_invalid() => move_card(hwnd, p),
        (a, _) => {
            let p = on_monitor(MonitorFromPoint(corner, MONITOR_DEFAULTTONEAREST));
            move_card(hwnd, spot(p.area, p.size, p.gap, if a == 0 { BOTTOM_RIGHT } else { a }));
        }
    }
}

/// Закрепляет карточку на текущем мониторе; 0 — открепляет, оставляя где стоит.
pub unsafe fn pin(hwnd: HWND, anchor: usize) {
    let p = on_monitor(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST));
    let to = if anchor == 0 { card(hwnd) } else { spot(p.area, p.size, p.gap, anchor) };
    save(anchor, to);
    move_card(hwnd, to);
}

/// После перетаскивания: рядом с краем прилипает, иначе остаётся где отпустили.
pub unsafe fn dropped(hwnd: HWND) {
    let p = on_monitor(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST));
    pin(hwnd, nearest(p.area, p.size, p.gap, p.reach, card(hwnd)).unwrap_or(0));
}

unsafe fn card(hwnd: HWND) -> (i32, i32) {
    let mut r = RECT::default();
    let _ = GetWindowRect(hwnd, &mut r);
    (r.left + scale(hwnd, M), r.top + scale(hwnd, M))
}

#[cfg(test)]
mod tests {
    use super::*;
    // Второй монитор слева: координаты отрицательные.
    const AREA: RECT = RECT { left: -1920, top: 0, right: 0, bottom: 1152 };

    #[test]
    fn spots_cover_edges_and_corners() {
        let all: Vec<_> = (1..=8).map(|a| spot(AREA, (380, 210), 16, a)).collect();
        assert_eq!(all, [
            (-1904, 16), (-1150, 16), (-396, 16),
            (-1904, 471), (-396, 471),
            (-1904, 926), (-1150, 926), (-396, 926),
        ]);
    }

    #[test]
    fn snaps_only_nearby() {
        let near = |x, y| nearest(AREA, (380, 210), 16, 48, (x, y));
        assert_eq!(near(-396, 926), Some(8));
        assert_eq!(near(-430, 900), Some(8));
        assert_eq!(near(-1120, 40), Some(2));
        assert_eq!(near(-460, 926), None);
        assert_eq!(near(-800, 500), None);
    }
}
