#![windows_subsystem = "windows"]
mod glass;
mod mail;
mod outlook;
mod settings;
mod ui;

use mail::{Mail, Status};
use outlook::Outlook;
use std::cell::RefCell;
use std::sync::{Mutex, OnceLock};
use ui::{hit, Button, Renderer, H, M, W};
use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS: PCWSTR = w!("OutlookWidgetWindow");
const MAX_MAILS: usize = 50;
const WM_MAIL: u32 = WM_APP + 1;
const WM_TRAY: u32 = WM_APP + 2;
const WM_SHOW_WIDGET: u32 = WM_APP + 3;

const CMD_OPEN: usize = 1;
const CMD_HIDE_OUTLOOK: usize = 2;
const CMD_WIDGET: usize = 3;
const CMD_TOPMOST: usize = 4;
const CMD_AUTOSTART: usize = 5;
const CMD_EXIT: usize = 6;
const CMD_LEVEL: usize = 10; // 10, 11, 12: уровни прозрачности

struct App {
    renderer: Renderer,
    outlook: Outlook,
    mails: Vec<Mail>, // от старых к новым
    index: usize,
    status: Status,
}

thread_local!(static APP: RefCell<Option<App>> = const { RefCell::new(None) });
static INBOX: Mutex<Vec<(Status, Vec<Mail>)>> = Mutex::new(Vec::new());
static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();

/// Не вызывать внутри замыкания функции, которые синхронно шлют сообщения окну.
fn app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.as_mut().map(f)))
}

fn arg(name: &str) -> Option<String> {
    std::env::args().skip_while(|a| a != name).nth(1).map(|s| s.to_lowercase())
}

fn main() -> Result<()> {
    unsafe {
        if let Ok(other) = FindWindowW(CLASS, None) {
            return PostMessageW(Some(other), WM_SHOW_WIDGET, WPARAM(0), LPARAM(0));
        }
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let inst: HINSTANCE = GetModuleHandleW(None)?.into();
        let _ = TASKBAR_CREATED.set(RegisterWindowMessageW(w!("TaskbarCreated")));
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: inst,
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: envelope_icon()?,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 { return Err(windows::core::Error::from_thread()); }

        let processes = arg("--process").map_or_else(
            || vec!["olk.exe".into(), "outlook.exe".into()], |p| vec![p]);
        let mut renderer = Renderer::new()?;
        renderer.level = level();
        APP.with(|a| *a.borrow_mut() = Some(App {
            renderer,
            outlook: Outlook::new(processes), mails: vec![], index: 0, status: Status::Ok,
        }));

        let top = if topmost() { WS_EX_TOPMOST } else { WINDOW_EX_STYLE(0) };
        let hwnd = CreateWindowExW(WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | top, CLASS,
            w!("Письма Outlook"), WS_POPUP, 0, 0, W + 2 * M, H + 2 * M, None, None, Some(inst), None)?;
        // Без этого виджет снимал бы сам себя вместо фона за ним.
        let see_through = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok();
        app(|a| a.renderer.see_through = see_through);
        place(hwnd);
        add_tray(hwnd);
        render(hwnd, true);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(Some(hwnd), 1, 33, None);

        let hook = SetWinEventHook(EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZESTART, None,
            Some(on_minimize), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);

        let target = hwnd.0 as isize;
        mail::watch(arg("--app").unwrap_or_else(|| "outlook".into()), move |status, mails| {
            INBOX.lock().unwrap().push((status, mails));
            let _ = PostMessageW(Some(HWND(target as *mut _)), WM_MAIL, WPARAM(0), LPARAM(0));
        });

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            DispatchMessageW(&msg);
        }
        let _ = UnhookWinEvent(hook);
        // Direct2D нужно освободить до завершения потока, иначе выход зависает на секунды.
        drop(APP.with(|a| a.borrow_mut().take()));
    }
    Ok(())
}

unsafe extern "system" fn on_minimize(_: HWINEVENTHOOK, _: u32, h: HWND, obj: i32, _: i32, _: u32, _: u32) {
    if obj == OBJID_WINDOW.0 { app(|a| a.outlook.hide(h)); }
}

fn topmost() -> bool { settings::get("Topmost").unwrap_or(1) != 0 }

fn level() -> usize { settings::get("Glass").unwrap_or(1).clamp(0, 2) as usize }

fn scale(hwnd: HWND, v: i32) -> i32 {
    v * unsafe { GetDpiForWindow(hwnd) } as i32 / 96
}

/// Рисует кадр, если изменился фон, письмо или идёт анимация,
/// и назначает следующий: 30 к/с в движении, реже в покое.
unsafe fn render(hwnd: HWND, force: bool) {
    let next = app(|a| {
        let App { renderer, mails, index, status, .. } = a;
        renderer.frame(hwnd, &ui::View { mails, index: *index, status: *status }, force)
    });
    if let Some(ms) = next { SetTimer(Some(hwnd), 1, ms, None); }
}

/// Ставит карточку в точку (x, y); вокруг неё в окне есть поля для тени.
unsafe fn move_card(hwnd: HWND, x: i32, y: i32) {
    // Перенос на другой монитор может сменить DPI, поэтому размер задаём вторым вызовом.
    for flags in [SWP_NOSIZE, SET_WINDOW_POS_FLAGS(0)] {
        let m = scale(hwnd, M);
        let _ = SetWindowPos(hwnd, None, x - m, y - m, scale(hwnd, W + 2 * M), scale(hwnd, H + 2 * M),
            flags | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// Сохранённое место, если оно ещё на экране, иначе правый нижний угол.
unsafe fn place(hwnd: HWND) {
    if let (Some(x), Some(y)) = (settings::get("X"), settings::get("Y")) {
        if !MonitorFromPoint(POINT { x: x + 40, y: y + 40 }, MONITOR_DEFAULTTONULL).is_invalid() {
            return move_card(hwnd, x, y);
        }
    }
    let mut area = RECT::default();
    let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut area as *mut _ as *mut _), Default::default());
    let gap = scale(hwnd, 16);
    move_card(hwnd, area.right - scale(hwnd, W) - gap, area.bottom - scale(hwnd, H) - gap);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let point = || (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
    let button_at = |x: i32, y: i32| {
        let dpi = GetDpiForWindow(hwnd) as i32;
        hit(x * 96 / dpi - M, y * 96 / dpi - M)
    };
    match msg {
        WM_TIMER => if IsWindowVisible(hwnd).as_bool() { render(hwnd, false) },
        WM_MOVE => render(hwnd, true),
        WM_MOUSEMOVE => {
            let (x, y) = point();
            app(|a| a.renderer.hover = button_at(x, y));
            render(hwnd, false);
        }
        WM_NCMOUSEMOVE => { app(|a| a.renderer.hover = None); }
        WM_NCHITTEST => {
            let (x, y) = point();
            let mut p = POINT { x, y };
            let _ = ScreenToClient(hwnd, &mut p);
            // Вне кнопок виджет перетаскивается за любое место.
            return LRESULT(if button_at(p.x, p.y).is_some() { HTCLIENT } else { HTCAPTION } as isize);
        }
        WM_LBUTTONUP => {
            let (x, y) = point();
            match button_at(x, y) {
                Some(Button::Close) => { let _ = ShowWindow(hwnd, SW_HIDE); }
                Some(Button::Open) => { app(|a| a.outlook.open()); }
                Some(Button::Older) => { app(|a| a.index = a.index.saturating_sub(1)); }
                Some(Button::Newer) => { app(|a| if a.index + 1 < a.mails.len() { a.index += 1 }); }
                None => {}
            }
            render(hwnd, true);
        }
        WM_NCLBUTTONDBLCLK => { app(|a| a.outlook.open()); }
        WM_NCRBUTTONUP | WM_RBUTTONUP => menu(hwnd),
        WM_EXITSIZEMOVE => {
            let mut r = RECT::default();
            if GetWindowRect(hwnd, &mut r).is_ok() {
                settings::set("X", r.left + scale(hwnd, M));
                settings::set("Y", r.top + scale(hwnd, M));
            }
        }
        WM_DPICHANGED => {
            let r = &*(lp.0 as *const RECT);
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top,
                SWP_NOZORDER | SWP_NOACTIVATE);
            render(hwnd, true);
        }
        WM_MAIL => {
            let batch = std::mem::take(&mut *INBOX.lock().unwrap());
            let got_mail = app(|a| {
                let mut got = false;
                for (status, mails) in batch {
                    a.status = status;
                    got |= !mails.is_empty();
                    a.mails.extend(mails);
                }
                if got {
                    let extra = a.mails.len().saturating_sub(MAX_MAILS);
                    a.mails.drain(..extra);
                    a.index = a.mails.len() - 1;
                    a.renderer.splash();
                }
                got
            });
            if got_mail == Some(true) { let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE); }
            render(hwnd, true);
        }
        WM_SHOW_WIDGET => { let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE); }
        WM_TRAY => match lp.0 as u32 {
            WM_LBUTTONUP => { app(|a| if a.outlook.has_hidden() { a.outlook.open() } else { a.outlook.hide_all() }); }
            WM_RBUTTONUP => menu(hwnd),
            _ => {}
        },
        WM_DESTROY => {
            // Без виджета спрятанное окно было бы не достать, поэтому возвращаем его.
            app(|a| a.outlook.restore_hidden());
            let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data(hwnd));
            PostQuitMessage(0);
        }
        m if Some(&m) == TASKBAR_CREATED.get() => add_tray(hwnd),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

unsafe fn menu(hwnd: HWND) {
    let Ok(m) = CreatePopupMenu() else { return };
    let check = |on: bool| if on { MF_CHECKED } else { MF_UNCHECKED };
    let visible = IsWindowVisible(hwnd).as_bool();
    let _ = AppendMenuW(m, MF_STRING, CMD_OPEN, w!("Открыть Outlook"));
    let _ = AppendMenuW(m, MF_STRING, CMD_HIDE_OUTLOOK, w!("Убрать Outlook в трей"));
    let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(m, check(visible), CMD_WIDGET, w!("Показывать виджет"));
    let _ = AppendMenuW(m, check(topmost()), CMD_TOPMOST, w!("Поверх всех окон"));
    if let Ok(sub) = CreatePopupMenu() {
        for (i, name) in [w!("Высокая"), w!("Средняя"), w!("Низкая")].into_iter().enumerate() {
            let _ = AppendMenuW(sub, check(i == level()), CMD_LEVEL + i, name);
        }
        let _ = AppendMenuW(m, MF_POPUP, sub.0 as usize, w!("Прозрачность"));
    }
    let _ = AppendMenuW(m, check(settings::autostart()), CMD_AUTOSTART, w!("Запускать с Windows"));
    let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(m, MF_STRING, CMD_EXIT, w!("Выход"));
    let mut p = POINT::default();
    let _ = GetCursorPos(&mut p);
    let _ = SetForegroundWindow(hwnd); // иначе меню не закроется по клику мимо
    let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, None, hwnd, None);
    let _ = DestroyMenu(m);
    match cmd.0 as usize {
        CMD_OPEN => { app(|a| a.outlook.open()); }
        CMD_HIDE_OUTLOOK => { app(|a| a.outlook.hide_all()); }
        CMD_WIDGET => { let _ = ShowWindow(hwnd, if visible { SW_HIDE } else { SW_SHOWNOACTIVATE }); }
        CMD_TOPMOST => {
            let on = !topmost();
            settings::set("Topmost", on as i32);
            let _ = SetWindowPos(hwnd, Some(if on { HWND_TOPMOST } else { HWND_NOTOPMOST }),
                0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        CMD_AUTOSTART => settings::set_autostart(!settings::autostart()),
        c @ CMD_LEVEL..=12 => {
            settings::set("Glass", (c - CMD_LEVEL) as i32);
            app(|a| a.renderer.level = level());
            render(hwnd, true);
        }
        CMD_EXIT => { let _ = DestroyWindow(hwnd); }
        _ => {}
    }
}

fn tray_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() }
}

unsafe fn add_tray(hwnd: HWND) {
    let mut d = tray_data(hwnd);
    d.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    d.uCallbackMessage = WM_TRAY;
    d.hIcon = HICON(GetClassLongPtrW(hwnd, GCLP_HICON) as *mut _);
    for (dst, src) in d.szTip.iter_mut().zip("Outlook: показать или убрать в трей".encode_utf16()) { *dst = src; }
    let _ = Shell_NotifyIconW(NIM_ADD, &d);
}

/// Белый конверт на синем фоне, 32x32.
unsafe fn envelope_icon() -> Result<HICON> {
    let mut bgra = Vec::with_capacity(32 * 32 * 4);
    for y in 0..32i32 {
        for x in 0..32i32 {
            let inside = (4..28).contains(&x) && (8..24).contains(&y);
            let flap = (y - 8) - (12 - (x * 2 - 31).abs() / 2).max(0);
            let white = inside && !(0..2).contains(&flap);
            bgra.extend_from_slice(if white { &[255, 255, 255, 255] } else { &[0xD4, 0x78, 0x00, 255] });
        }
    }
    CreateIcon(None, 32, 32, 1, 32, [0u8; 128].as_ptr(), bgra.as_ptr())
}
