#![windows_subsystem = "windows"]
mod glass;
mod mail;
mod outlook;
mod position;
mod settings;
mod shortcut;
mod ui;
mod update;

use mail::{Changes, Mail, Status};
use outlook::Outlook;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use ui::{hit, Button, Renderer, H, M, W};
use windows::core::{w, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS: PCWSTR = w!("OutlookWidgetWindow");
const MAX_MAILS: usize = 50;
const WM_MAIL: u32 = WM_APP + 1;
const WM_TRAY: u32 = WM_APP + 2;
const WM_SHOW_WIDGET: u32 = WM_APP + 3;
const WM_UPDATE: u32 = WM_APP + 4; // wParam 1: перезапустить сейчас, иначе в удобный момент

const CMD_OPEN: usize = 1;
const CMD_HIDE_OUTLOOK: usize = 2;
const CMD_WIDGET: usize = 3;
const CMD_TOPMOST: usize = 4;
const CMD_AUTOSTART: usize = 5;
const CMD_EXIT: usize = 6;
const CMD_LEVEL: usize = 10; // 10, 11, 12: уровни прозрачности
const CMD_PIN: usize = 20; // 20 — свободно, 21..=28 — места из position::NAMES
const CMD_LOCK: usize = 30;
const CMD_SHORTCUT: usize = 31;
const CMD_AUTOUPDATE: usize = 32;
const CMD_UPDATE: usize = 33;

/// После обновления виджет запускается без показа, если был скрыт.
const QUIET: &str = "--quiet";

struct App {
    renderer: Renderer,
    outlook: Outlook,
    mails: Vec<Mail>, // от старых к новым
    index: usize,
    status: Status,
}

thread_local!(static APP: RefCell<Option<App>> = const { RefCell::new(None) });
static INBOX: Mutex<Vec<(Status, Changes)>> = Mutex::new(Vec::new());
static RESTART: AtomicBool = AtomicBool::new(false);
static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();

/// Убирает письма и оставляет на экране то же самое, а если убрали его, то соседнее.
fn forget(mails: &mut Vec<Mail>, index: &mut usize, gone: impl Fn(&Mail) -> bool) {
    let before = mails.iter().take(*index).filter(|m| !gone(m)).count();
    mails.retain(|m| !gone(m));
    *index = before.min(mails.len().saturating_sub(1));
}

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
        position::restore(hwnd);
        add_tray(hwnd);
        render(hwnd, true);
        if !std::env::args().any(|a| a == QUIET) { let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE); }
        SetTimer(Some(hwnd), 1, 33, None);
        shortcut::first_run();

        let hook = SetWinEventHook(EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZESTART, None,
            Some(on_minimize), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);

        let target = hwnd.0 as isize;
        mail::watch(arg("--app").unwrap_or_else(|| "outlook".into()), move |status, changes| {
            INBOX.lock().unwrap().push((status, changes));
            let _ = PostMessageW(Some(HWND(target as *mut _)), WM_MAIL, WPARAM(0), LPARAM(0));
        });

        update::watch(move || {
            let _ = PostMessageW(Some(HWND(target as *mut _)), WM_UPDATE, WPARAM(0), LPARAM(0));
        });

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            DispatchMessageW(&msg);
        }
        let _ = UnhookWinEvent(hook);
        // Окна уже нет, поэтому новая версия не примет нас за второй экземпляр.
        if RESTART.load(Relaxed) && !relaunch() { app(|a| a.outlook.restore_hidden()); }
        // Direct2D нужно освободить до завершения потока, иначе выход зависает на секунды.
        drop(APP.with(|a| a.borrow_mut().take()));
    }
    Ok(())
}

static WAS_HIDDEN: AtomicBool = AtomicBool::new(false);

fn relaunch() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let mut c = std::process::Command::new(exe);
    c.args(std::env::args_os().skip(1).filter(|a| a != QUIET));
    if WAS_HIDDEN.load(Relaxed) { c.arg(QUIET); }
    c.spawn().is_ok()
}

/// Открыто меню виджета или его сейчас перетаскивают.
unsafe fn in_use() -> bool {
    let mut g = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    GetGUIThreadInfo(GetCurrentThreadId(), &mut g).is_ok()
        && g.flags.0 & (GUI_INMENUMODE.0 | GUI_INMOVESIZE.0 | GUI_POPUPMENUMODE.0) != 0
}

unsafe fn check_updates(hwnd: HWND) {
    let target = hwnd.0 as isize;
    std::thread::spawn(move || {
        let (text, icon) = match update::run() {
            Ok(Some(_)) => {
                let _ = PostMessageW(Some(HWND(target as *mut _)), WM_UPDATE, WPARAM(1), LPARAM(0));
                return;
            }
            Ok(None) => (format!("У вас последняя версия: {}.", update::VERSION), MB_ICONINFORMATION),
            Err(e) => (format!("Не удалось обновить виджет.\n{}", e.message()), MB_ICONWARNING),
        };
        MessageBoxW(None, &HSTRING::from(text), w!("Outlook Widget"), MB_OK | MB_SETFOREGROUND | icon);
    });
}

unsafe extern "system" fn on_minimize(_: HWINEVENTHOOK, _: u32, h: HWND, obj: i32, _: i32, _: u32, _: u32) {
    if obj == OBJID_WINDOW.0 { app(|a| a.outlook.hide(h)); }
}

fn topmost() -> bool { settings::get("Topmost").unwrap_or(1) != 0 }

fn level() -> usize { settings::get("Glass").unwrap_or(1).clamp(0, 2) as usize }

/// Рисует кадр, если изменился фон, письмо или идёт анимация,
/// и назначает следующий: 30 к/с в движении, реже в покое.
unsafe fn render(hwnd: HWND, force: bool) {
    let next = app(|a| {
        let App { renderer, mails, index, status, .. } = a;
        renderer.frame(hwnd, &ui::View { mails, index: *index, status: *status }, force)
    });
    if let Some(ms) = next { SetTimer(Some(hwnd), 1, ms, None); }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let point = || (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
    let button_at = |x: i32, y: i32| {
        let dpi = GetDpiForWindow(hwnd) as i32;
        hit(x * 96 / dpi - M, y * 96 / dpi - M, app(|a| a.mails.len()).unwrap_or(0))
    };
    match msg {
        WM_TIMER => if IsWindowVisible(hwnd).as_bool() { render(hwnd, false) },
        WM_MOVE => render(hwnd, true),
        WM_MOUSEMOVE => {
            let (x, y) = point();
            let on = button_at(x, y);
            app(|a| a.renderer.hover = on);
            render(hwnd, false);
        }
        WM_NCMOUSEMOVE => { app(|a| a.renderer.hover = None); }
        WM_NCHITTEST => {
            let (x, y) = point();
            let mut p = POINT { x, y };
            let _ = ScreenToClient(hwnd, &mut p);
            // Вне кнопок виджет перетаскивается за любое место, если это не запрещено.
            return LRESULT(if position::locked() || button_at(p.x, p.y).is_some() { HTCLIENT } else { HTCAPTION } as isize);
        }
        WM_LBUTTONUP => {
            let (x, y) = point();
            match button_at(x, y) {
                Some(Button::Close) => { let _ = ShowWindow(hwnd, SW_HIDE); }
                Some(Button::Open) => { app(|a| a.outlook.open()); }
                Some(b @ (Button::Read | Button::Done)) => { app(|a| {
                    let Some(key) = a.mails.get(a.index).map(|m| m.key) else { return };
                    if b == Button::Read { a.outlook.open(); }
                    forget(&mut a.mails, &mut a.index, |m| m.key == key);
                    mail::dismiss(key);
                }); }
                Some(Button::Older) => { app(|a| a.index = a.index.saturating_sub(1)); }
                Some(Button::Newer) => { app(|a| if a.index + 1 < a.mails.len() { a.index += 1 }); }
                None => {}
            }
            render(hwnd, true);
        }
        WM_NCLBUTTONDBLCLK => { app(|a| a.outlook.open()); }
        WM_NCRBUTTONUP | WM_RBUTTONUP => menu(hwnd),
        WM_EXITSIZEMOVE => position::dropped(hwnd),
        // Сменились мониторы, разрешение или панель задач.
        WM_DISPLAYCHANGE => position::restore(hwnd),
        WM_SETTINGCHANGE if wp.0 as u32 == SPI_SETWORKAREA.0 => position::restore(hwnd),
        WM_COMMAND => command(hwnd, wp.0 & 0xFFFF),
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
                for (status, Changes { fresh, gone }) in batch {
                    a.status = status;
                    got |= !fresh.is_empty();
                    a.mails.extend(fresh);
                    // Письмо открыли из уведомления или уведомление убрали: в виджете оно тоже не нужно.
                    // Быстро погасшее оставляем, если только Outlook не открыт прямо сейчас.
                    let front = a.outlook.in_front();
                    forget(&mut a.mails, &mut a.index, |m| gone.iter().any(|g| g.key == m.key && (!g.short || front)));
                }
                if got {
                    let extra = a.mails.len().saturating_sub(MAX_MAILS);
                    a.mails.drain(..extra);
                    a.index = a.mails.len().saturating_sub(1);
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
        WM_UPDATE => {
            // Сами перезапускаемся, только когда на карточке нет писем: часть из них
            // могла остаться лишь в памяти. Иначе новая версия включится при следующем запуске.
            let empty = app(|a| a.mails.is_empty()) == Some(true);
            if wp.0 == 1 || (empty && !in_use()) {
                WAS_HIDDEN.store(!IsWindowVisible(hwnd).as_bool(), Relaxed);
                RESTART.store(true, Relaxed);
                let _ = DestroyWindow(hwnd);
            }
        }
        WM_DESTROY => {
            // Без виджета спрятанное окно было бы не достать, поэтому возвращаем его.
            // При перезапуске его подхватит новая версия.
            if !RESTART.load(Relaxed) { app(|a| a.outlook.restore_hidden()); }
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
        let now = position::anchor();
        for (i, name) in position::NAMES.iter().enumerate() {
            let _ = AppendMenuW(sub, check(now == i + 1), CMD_PIN + i + 1, &HSTRING::from(*name));
        }
        let _ = AppendMenuW(sub, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(sub, check(now == 0), CMD_PIN, w!("Свободно"));
        let _ = AppendMenuW(m, MF_POPUP, sub.0 as usize, w!("Закрепить"));
    }
    let _ = AppendMenuW(m, check(position::locked()), CMD_LOCK, w!("Запретить перетаскивание"));
    if let Ok(sub) = CreatePopupMenu() {
        for (i, name) in [w!("Высокая"), w!("Средняя"), w!("Низкая")].into_iter().enumerate() {
            let _ = AppendMenuW(sub, check(i == level()), CMD_LEVEL + i, name);
        }
        let _ = AppendMenuW(m, MF_POPUP, sub.0 as usize, w!("Прозрачность"));
    }
    let _ = AppendMenuW(m, check(settings::autostart()), CMD_AUTOSTART, w!("Запускать с Windows"));
    let _ = AppendMenuW(m, check(shortcut::exists()), CMD_SHORTCUT, w!("Ярлык на рабочем столе"));
    let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(m, check(update::auto()), CMD_AUTOUPDATE, w!("Обновлять автоматически"));
    let _ = AppendMenuW(m, MF_STRING, CMD_UPDATE, &HSTRING::from(format!("Проверить обновления (сейчас {})", update::VERSION)));
    let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(m, MF_STRING, CMD_EXIT, w!("Выход"));
    let mut p = POINT::default();
    let _ = GetCursorPos(&mut p);
    let _ = SetForegroundWindow(hwnd); // иначе меню не закроется по клику мимо
    let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, None, hwnd, None);
    let _ = DestroyMenu(m);
    command(hwnd, cmd.0 as usize);
}

unsafe fn command(hwnd: HWND, cmd: usize) {
    match cmd {
        CMD_OPEN => { app(|a| a.outlook.open()); }
        CMD_HIDE_OUTLOOK => { app(|a| a.outlook.hide_all()); }
        CMD_WIDGET => { let _ = ShowWindow(hwnd, if IsWindowVisible(hwnd).as_bool() { SW_HIDE } else { SW_SHOWNOACTIVATE }); }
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
        c @ CMD_PIN..=28 => position::pin(hwnd, c - CMD_PIN),
        CMD_LOCK => settings::set("Locked", !position::locked() as i32),
        CMD_SHORTCUT => shortcut::set(!shortcut::exists()),
        CMD_AUTOUPDATE => settings::set("AutoUpdate", !update::auto() as i32),
        CMD_UPDATE => check_updates(hwnd),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forgetting_keeps_place() {
        let list = || (0..4).map(|i| { let mut m = mail::sample("A", "B", "C"); m.key.0 = i; m }).collect::<Vec<_>>();
        let run = |at: usize, gone: &[u32]| {
            let (mut m, mut i) = (list(), at);
            forget(&mut m, &mut i, |m| gone.contains(&m.key.0));
            m.get(i).map(|m| m.key.0)
        };
        assert_eq!(run(2, &[0, 1]), Some(2)); // показанное осталось
        assert_eq!(run(1, &[1]), Some(2)); // вместо убранного следующее
        assert_eq!(run(3, &[3]), Some(2)); // убрали самое новое
        assert_eq!(run(1, &[0, 1, 2, 3]), None);
    }
}
