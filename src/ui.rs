//! Содержимое карточки (Direct2D) и вывод кадра на экран.
use crate::glass::{Glass, Wave};
use crate::mail::{Mail, Status};
use std::time::Instant;
use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_numerics::Vector2;

/// Размер карточки и поле под тень вокруг неё, в точках при 96 DPI.
/// Ширина та же, что у виджета MultiRDP, чтобы они ровно стояли рядом.
pub const W: i32 = 270;
pub const H: i32 = 232;
pub const M: i32 = 22;
const RADIUS: f32 = 30.0;

/// Плотность стекла для трёх уровней прозрачности: высокая, средняя, низкая.
const DENSITY: [f32; 3] = [0.42, 0.64, 0.84];

const WAVE_SECS: f32 = 1.9;
const FADE_SECS: f32 = 0.45;

#[derive(Clone, Copy, PartialEq)]
pub enum Button { Older, Newer, Open, Read, Done, Close }

const BUTTONS: [(Button, RECT); 6] = [
    (Button::Close, RECT { left: W - 42, top: 14, right: W - 14, bottom: 42 }),
    (Button::Older, RECT { left: W - 114, top: 44, right: W - 92, bottom: 66 }),
    (Button::Newer, RECT { left: W - 36, top: 44, right: W - 14, bottom: 66 }),
    (Button::Read, RECT { left: 14, top: H - 46, right: W / 2 - 4, bottom: H - 14 }),
    (Button::Done, RECT { left: W / 2 + 4, top: H - 46, right: W - 14, bottom: H - 14 }),
    (Button::Open, RECT { left: W - 140, top: H - 46, right: W - 14, bottom: H - 14 }),
];

/// Кнопки, которые есть на карточке при таком числе писем.
fn buttons(mails: usize) -> impl Iterator<Item = (Button, RECT)> {
    BUTTONS.into_iter().filter(move |(b, _)| match b {
        Button::Close => true,
        Button::Open => mails == 0,
        Button::Read | Button::Done => mails > 0,
        Button::Older | Button::Newer => mails > 1,
    })
}

pub fn hit(x: i32, y: i32, mails: usize) -> Option<Button> {
    buttons(mails).find(|(_, r)| x >= r.left && x < r.right && y >= r.top && y < r.bottom).map(|b| b.0)
}

pub struct View<'a> { pub mails: &'a [Mail], pub index: usize, pub status: Status }

/// Картинка в памяти, доступная и GDI, и напрямую как пиксели.
struct Canvas { dc: HDC, bmp: HBITMAP, old: HGDIOBJ, bits: *mut u32, len: usize }

impl Canvas {
    unsafe fn new(w: usize, h: usize) -> Result<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w as i32, biHeight: -(h as i32),
                biPlanes: 1, biBitCount: 32, ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bmp = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, bmp.into());
        Ok(Self { dc, bmp, old, bits: bits as *mut u32, len: w * h })
    }
    fn pixels(&mut self) -> &mut [u32] {
        unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, self.len)
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

struct Surface { dpi: u32, glass: Glass, back: Canvas, out: Canvas, bg: Vec<u32> }

impl Surface {
    unsafe fn new(dpi: u32) -> Result<Self> {
        let glass = Glass::new(W, H, M, RADIUS, dpi as f32 / 96.0);
        let (w, h) = (glass.w, glass.h);
        Ok(Self { dpi, glass, back: Canvas::new(w, h)?, out: Canvas::new(w, h)?, bg: vec![0; w * h] })
    }
}

pub struct Renderer {
    d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    surface: Option<Surface>,
    pub hover: Option<Button>,
    pub see_through: bool,
    /// Уровень прозрачности, индекс в DENSITY.
    pub level: usize,
    drawn_hover: Option<Button>,
    dark: f32,
    dark_goal: f32,
    wave: Option<Instant>,
    shown: Option<Mail>,
    shown_at: Instant,
    quiet: u32,
}

impl Renderer {
    pub fn new() -> Result<Self> {
        unsafe {
            Ok(Self {
                d2d: D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?,
                dwrite: DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?,
                surface: None, hover: None, see_through: false, level: 1, drawn_hover: None,
                dark: 0.0, dark_goal: 0.0, wave: None, shown: None, shown_at: Instant::now(), quiet: 0,
            })
        }
    }

    /// Запускает волну: пришло новое письмо.
    pub fn splash(&mut self) { self.wave = Some(Instant::now()); }

    /// Рисует кадр при необходимости. Возвращает паузу до следующего в мс.
    pub unsafe fn frame(&mut self, hwnd: HWND, view: &View, force: bool) -> u32 {
        let dpi = GetDpiForWindow(hwnd).max(96);
        if self.surface.as_ref().is_none_or(|s| s.dpi != dpi) {
            self.surface = Surface::new(dpi).ok();
        }
        let Some(mut s) = self.surface.take() else { return 1000 };
        let mut r = RECT::default();
        let _ = GetWindowRect(hwnd, &mut r);

        if self.hover.is_some() {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            let z = 96.0 / dpi as f32;
            self.hover = hit(((p.x - r.left) as f32 * z) as i32 - M, ((p.y - r.top) as f32 * z) as i32 - M, view.mails.len());
        }

        let changed = self.grab(&mut s, r);
        self.quiet = if changed { 0 } else { self.quiet + 1 };
        let animating = self.wave.is_some() || self.dark != self.dark_goal
            || self.shown_at.elapsed().as_secs_f32() < FADE_SECS + 0.1;
        if force || changed || animating || self.hover != self.drawn_hover {
            self.compose(&mut s, view);
            let size = SIZE { cx: s.glass.w as i32, cy: s.glass.h as i32 };
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8, ..Default::default() };
            let _ = UpdateLayeredWindow(hwnd, None, None, Some(&size), Some(s.out.dc),
                Some(&POINT::default()), COLORREF(0), Some(&blend), ULW_ALPHA);
        }
        self.surface = Some(s);
        if animating || self.quiet < 15 || self.hover.is_some() { 33 } else { 200 }
    }

    /// Снимает экран за виджетом. Возвращает, изменился ли фон.
    unsafe fn grab(&mut self, s: &mut Surface, r: RECT) -> bool {
        let first = s.bg[0] == 0;
        if self.see_through {
            let screen = GetDC(None);
            let ok = BitBlt(s.back.dc, 0, 0, s.glass.w as i32, s.glass.h as i32, Some(screen), r.left, r.top, SRCCOPY);
            ReleaseDC(None, screen);
            // Экран может быть недоступен, например при блокировке: оставляем прошлый фон.
            if ok.is_err() && !first { return false; }
        } else if first {
            backdrop(s.back.pixels(), s.glass.w);
        }
        self.accept_background(s, first)
    }

    fn accept_background(&mut self, s: &mut Surface, first: bool) -> bool {
        let same = s.back.pixels().iter().zip(&s.bg).all(|(a, b)| a | 0xFF00_0000 == *b);
        if same { return false; }
        for (b, a) in s.bg.iter_mut().zip(s.back.pixels().iter()) { *b = a | 0xFF00_0000; }
        let light = s.glass.set_background(&s.bg);
        // Зазор между порогами, чтобы стекло не мигало на среднем по яркости фоне.
        if light > 0.55 { self.dark_goal = 0.0 } else if light < 0.45 { self.dark_goal = 1.0 }
        if first { self.dark = self.dark_goal; }
        true
    }

    unsafe fn compose(&mut self, s: &mut Surface, view: &View) {
        let step = 0.12;
        self.dark += (self.dark_goal - self.dark).clamp(-step, step);
        self.drawn_hover = self.hover;
        let mail = view.mails.get(view.index);
        if self.shown.as_ref() != mail {
            self.shown = mail.cloned();
            self.shown_at = Instant::now();
        }
        let wave = self.wave.map(|t| t.elapsed().as_secs_f32() / WAVE_SECS).filter(|t| *t < 1.0);
        if wave.is_none() { self.wave = None; }
        let wave = wave.map(|t| Wave {
            level: 1.0 - (1.0 - (t / 0.65).min(1.0)).powi(3),
            alpha: 0.75 * (1.0 - ((t - 0.45) / 0.55).max(0.0)),
            phase: t,
            color: palette(mail.map_or("", |m| &m.sender)).0.map(|v| v * 255.0),
        });
        s.glass.draw(&s.bg, s.out.pixels(), self.dark, DENSITY[self.level.min(2)], wave);
        let _ = self.content(s, view);
        s.glass.finish(s.out.pixels());
    }

    unsafe fn content(&self, s: &Surface, view: &View) -> Result<()> {
        let dpi = s.dpi as f32;
        let rt = self.d2d.CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
            dpiX: dpi, dpiY: dpi, ..Default::default()
        })?;
        rt.BindDC(s.out.dc, &RECT { left: 0, top: 0, right: s.glass.w as i32, bottom: s.glass.h as i32 })?;
        rt.BeginDraw();
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        let p = Painter { rt: &rt, dw: &self.dwrite, ink: if self.dark > 0.5 { 1.0 } else { 0.06 } };
        let drawn = self.items(&p, view);
        rt.EndDraw(None, None)?;
        drawn
    }

    unsafe fn items(&self, p: &Painter, view: &View) -> Result<()> {
        let (right, h) = (W as f32, H as f32);
        // Новое содержимое проявляется, слегка всплывая.
        let t = (self.shown_at.elapsed().as_secs_f32() / FADE_SECS).min(1.0);
        let a = 1.0 - (1.0 - t).powi(3);
        let dy = (1.0 - a) * 10.0;

        let sender = view.mails.get(view.index).map_or("", |m| &m.sender);
        p.avatar(sender, 16.0, 16.0, 42.0)?;
        if let Some(m) = view.mails.get(view.index) {
            p.text(&m.sender, [68.0, 16.0 + dy, right - 48.0, 37.0], 15.5, 650, a, LEFT)?;
            p.text(&m.time, [68.0, 37.0 + dy, right - 118.0, 55.0], 12.0, 400, 0.72 * a, LEFT)?;
            p.text(&m.subject, [18.0, 68.0 + dy, right - 18.0, 86.0], 13.5, 600, 0.88 * a, LEFT)?;
            p.paragraph(&m.body, [18.0, 87.0, right - 18.0, h - 52.0], dy, 13.5, 0.9 * a)?;
        } else {
            p.text("Письма Outlook", [68.0, 26.0, right - 48.0, 48.0], 15.5, 650, a, LEFT)?;
            p.paragraph(match view.status {
                Status::Ok => "Новых писем пока нет. Как только придёт письмо, оно появится здесь.",
                Status::NoAccess => "Нет доступа к уведомлениям. Разрешите его: Параметры Windows → Конфиденциальность и защита → Уведомления.",
                Status::Failed => "Не удалось прочитать уведомления Windows. Повторяю попытку…",
            }, [18.0, 74.0, right - 18.0, h - 56.0], 0.0, 13.5, 0.85 * a)?;
        }

        for (b, r) in buttons(view.mails.len()) {
            let on = match b {
                Button::Older => view.index > 0,
                Button::Newer => view.index + 1 < view.mails.len(),
                _ => true,
            };
            p.button(b, r, on, on && self.hover == Some(b))?;
        }
        if view.mails.len() > 1 {
            p.text(&format!("{} / {}", view.mails.len() - view.index, view.mails.len()),
                [right - 92.0, 44.0, right - 36.0, 66.0], 12.0, 500, 0.8, CENTER)?;
        }
        Ok(())
    }
}

/// Фон на случай, если система не даёт снимать экран за окном.
fn backdrop(px: &mut [u32], w: usize) {
    let n = (px.len() / w + w) as f32;
    for (i, p) in px.iter_mut().enumerate() {
        let t = (i % w + i / w) as f32 / n;
        let c = |a: f32, b: f32| (a + (b - a) * t) as u32;
        *p = c(150.0, 226.0) << 16 | c(196.0, 188.0) << 8 | c(255.0, 240.0);
    }
}

/// Два цвета градиента, постоянные для отправителя.
fn palette(sender: &str) -> ([f32; 3], [f32; 3]) {
    const P: [([f32; 3], [f32; 3]); 6] = [
        ([0.36, 0.62, 1.00], [0.20, 0.33, 0.93]),
        ([0.35, 0.80, 0.78], [0.05, 0.50, 0.62]),
        ([0.78, 0.56, 1.00], [0.47, 0.27, 0.88]),
        ([1.00, 0.62, 0.50], [0.90, 0.30, 0.38]),
        ([1.00, 0.60, 0.80], [0.82, 0.25, 0.56]),
        ([0.50, 0.82, 0.55], [0.12, 0.55, 0.35]),
    ];
    P[sender.bytes().fold(0usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize)) % P.len()]
}

const LEFT: DWRITE_TEXT_ALIGNMENT = DWRITE_TEXT_ALIGNMENT_LEADING;
const CENTER: DWRITE_TEXT_ALIGNMENT = DWRITE_TEXT_ALIGNMENT_CENTER;
const FONT: PCWSTR = w!("Segoe UI Variable Text");

/// Рисует в координатах карточки; `ink` — яркость текста.
struct Painter<'a> { rt: &'a ID2D1DCRenderTarget, dw: &'a IDWriteFactory, ink: f32 }

fn color(c: [f32; 3], a: f32) -> D2D1_COLOR_F { D2D1_COLOR_F { r: c[0], g: c[1], b: c[2], a } }
fn at(x: f32, y: f32) -> Vector2 { Vector2 { X: x + M as f32, Y: y + M as f32 } }

impl Painter<'_> {
    unsafe fn brush(&self, c: [f32; 3], a: f32) -> Result<ID2D1SolidColorBrush> {
        self.rt.CreateSolidColorBrush(&color(c, a), None)
    }

    unsafe fn format(&self, size: f32, weight: i32) -> Result<IDWriteTextFormat> {
        self.dw.CreateTextFormat(FONT, None, DWRITE_FONT_WEIGHT(weight), DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL, size, w!("ru-ru"))
    }

    /// Одна строка с многоточием, по центру высоты.
    unsafe fn text(&self, t: &str, r: [f32; 4], size: f32, weight: i32, a: f32, align: DWRITE_TEXT_ALIGNMENT) -> Result<()> {
        self.text_in(t, r, size, weight, [self.ink; 3], a, align)
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn text_in(&self, t: &str, r: [f32; 4], size: f32, weight: i32, c: [f32; 3], a: f32, align: DWRITE_TEXT_ALIGNMENT) -> Result<()> {
        let f = self.format(size, weight)?;
        f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        f.SetTextAlignment(align)?;
        f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let sign = self.dw.CreateEllipsisTrimmingSign(&f)?;
        f.SetTrimming(&DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() }, &sign)?;
        let wide: Vec<u16> = t.encode_utf16().collect();
        let layout = self.dw.CreateTextLayout(&wide, &f, r[2] - r[0], r[3] - r[1])?;
        self.rt.DrawTextLayout(at(r[0], r[1]), &layout, &self.brush(c, a)?, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
        Ok(())
    }

    /// Текст с переносами; что не влезло по высоте, заменяется многоточием. `dy` — сдвиг анимации.
    unsafe fn paragraph(&self, t: &str, r: [f32; 4], dy: f32, size: f32, a: f32) -> Result<()> {
        let f = self.format(size, 400)?;
        let chars: Vec<char> = t.chars().collect();
        let (w, h) = (r[2] - r[0], r[3] - r[1]);
        let build = |n: usize| -> Result<(IDWriteTextLayout, bool)> {
            let mut s: String = chars[..n].iter().collect();
            if n < chars.len() { s.truncate(s.trim_end().len()); s.push('…'); }
            let wide: Vec<u16> = s.encode_utf16().collect();
            let l = self.dw.CreateTextLayout(&wide, &f, w, h)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            l.GetMetrics(&mut m)?;
            Ok((l, m.height <= h))
        };
        let (mut layout, fits) = build(chars.len())?;
        if !fits {
            let (mut lo, mut hi) = (0, chars.len());
            while hi - lo > 1 {
                let mid = (lo + hi) / 2;
                if build(mid)?.1 { lo = mid } else { hi = mid }
            }
            layout = build(lo)?.0;
        }
        self.rt.DrawTextLayout(at(r[0], r[1] + dy), &layout, &self.brush([self.ink; 3], a)?, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
        Ok(())
    }

    /// Стеклянный шарик с первой буквой отправителя или конвертом.
    unsafe fn avatar(&self, sender: &str, x: f32, y: f32, d: f32) -> Result<()> {
        let (top, bottom) = palette(sender);
        let stops = |a: D2D1_COLOR_F, b: D2D1_COLOR_F| self.rt.CreateGradientStopCollection(&[
            D2D1_GRADIENT_STOP { position: 0.0, color: a }, D2D1_GRADIENT_STOP { position: 1.0, color: b },
        ], D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP);
        let gradient = |a, b, y0, y1| -> Result<ID2D1LinearGradientBrush> {
            self.rt.CreateLinearGradientBrush(&D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: at(x, y0), endPoint: at(x, y1) }, None, &stops(a, b)?)
        };
        let ball = |cy: f32, rx: f32, ry: f32| D2D1_ELLIPSE { point: at(x + d / 2.0, cy), radiusX: rx, radiusY: ry };
        let r = d / 2.0;
        self.rt.FillEllipse(&ball(y + r, r, r), &gradient(color(top, 1.0), color(bottom, 1.0), y, y + d)?);
        let white = [1.0; 3];
        self.rt.FillEllipse(&ball(y + r * 0.56, r * 0.72, r * 0.44),
            &gradient(color(white, 0.5), color(white, 0.0), y + r * 0.1, y + r)?);
        self.rt.DrawEllipse(&ball(y + r, r - 0.5, r - 0.5),
            &gradient(color(white, 0.85), color(white, 0.15), y, y + d)?, 1.0, None);
        match sender.chars().find(|c| c.is_alphanumeric()) {
            Some(c) => self.text_in(&c.to_uppercase().to_string(), [x, y, x + d, y + d], 18.0, 650, white, 1.0, CENTER),
            None => {
                let b = self.brush(white, 1.0)?;
                let (l, t, rr, bt) = (x + 11.5, y + 14.5, x + d - 11.5, y + d - 14.0);
                self.rt.DrawRoundedRectangle(&rounded([l, t, rr, bt], 2.5), &b, 1.6, None);
                self.rt.DrawLine(at(l + 1.0, t + 1.5), at(x + r, y + r + 1.5), &b, 1.6, None);
                self.rt.DrawLine(at(rr - 1.0, t + 1.5), at(x + r, y + r + 1.5), &b, 1.6, None);
                Ok(())
            }
        }
    }

    unsafe fn button(&self, b: Button, r: RECT, on: bool, hover: bool) -> Result<()> {
        let e = [r.left as f32, r.top as f32, r.right as f32, r.bottom as f32];
        let light = self.ink < 0.5;
        let base = if light { 0.55 } else { 0.13 };
        let fill = if hover { base + 0.24 } else if on { base } else { base * 0.5 };
        let rad = (e[3] - e[1]) / 2.0;
        self.rt.FillRoundedRectangle(&rounded(e, rad), &self.brush([1.0; 3], fill)?);
        let inner = [e[0] + 0.5, e[1] + 0.5, e[2] - 0.5, e[3] - 0.5];
        self.rt.DrawRoundedRectangle(&rounded(inner, rad - 0.5),
            &self.brush([if light { 0.1 } else { 1.0 }; 3], if light { 0.13 } else { 0.24 } * if on { 1.0 } else { 0.5 })?, 1.0, None);
        let a = if on { 0.92 } else { 0.35 };
        let name = match b { Button::Open => "Открыть Outlook", Button::Read => "Прочитать", Button::Done => "Закрыть", _ => "" };
        if !name.is_empty() { return self.text(name, e, 13.0, 600, a, CENTER); }
        let ink = self.brush([self.ink; 3], a)?;
        let (cx, cy) = ((e[0] + e[2]) / 2.0, (e[1] + e[3]) / 2.0);
        let line = |x0, y0, x1, y1| self.rt.DrawLine(at(cx + x0, cy + y0), at(cx + x1, cy + y1), &ink, 1.7, None);
        match b {
            Button::Close => { line(-4.0, -4.0, 4.0, 4.0); line(4.0, -4.0, -4.0, 4.0); }
            Button::Older => { line(2.0, -5.0, -3.0, 0.3); line(-3.0, -0.3, 2.0, 5.0); }
            _ => { line(-2.0, -5.0, 3.0, 0.3); line(3.0, -0.3, -2.0, 5.0); }
        }
        Ok(())
    }
}

fn rounded(e: [f32; 4], radius: f32) -> D2D1_ROUNDED_RECT {
    let (a, b) = (at(e[0], e[1]), at(e[2], e[3]));
    D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F { left: a.X, top: a.Y, right: b.X, bottom: b.Y }, radiusX: radius, radiusY: radius,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn buttons_hit_only_their_area() {
        for n in 0..3 { assert!(hit(W - 28, 28, n) == Some(Button::Close)); }
        assert!(hit(W - 80, H - 30, 0) == Some(Button::Open));
        assert!(hit(60, H - 30, 0).is_none());
        assert!(hit(60, H - 30, 1) == Some(Button::Read));
        assert!(hit(W - 60, H - 30, 1) == Some(Button::Done));
        assert!(hit(W - 25, 55, 1).is_none());
        assert!(hit(W - 25, 55, 2) == Some(Button::Newer));
        assert!(hit(W - 100, 55, 2) == Some(Button::Older));
        assert!(hit(W / 2, 120, 2).is_none());
    }

    /// Искусственные обои: цветные пятна и полосы, на которых видно преломление.
    fn wallpaper(px: &mut [u32], w: usize, dark: bool) {
        for (i, p) in px.iter_mut().enumerate() {
            let (x, y) = ((i % w) as f32 / w as f32, (i / w) as f32 / w as f32);
            let s = (x * 5.0 + (y * 7.0).sin()).sin() * 0.5 + 0.5;
            let mut c = if dark { [20.0 + 90.0 * s, 30.0 + 30.0 * y, 70.0 + 110.0 * (1.0 - s)] }
                else { [255.0 - 60.0 * s, 190.0 + 50.0 * y, 170.0 + 80.0 * s] };
            if ((x * 14.0 + y * 6.0) as i32) % 4 == 0 { c = c.map(|v| if dark { v + 70.0 } else { v - 75.0 }); }
            *p = (c[0].clamp(0.0, 255.0) as u32) << 16 | (c[1].clamp(0.0, 255.0) as u32) << 8 | c[2].clamp(0.0, 255.0) as u32;
        }
    }

    /// Окно со строками текста: самый трудный фон для читаемости.
    fn document(px: &mut [u32], w: usize, dark: bool) {
        for (i, p) in px.iter_mut().enumerate() {
            let (x, y) = (i % w, i / w);
            let ink = y % 18 < 9 && (x / 5 * 7 + y / 18 * 13) % 11 > 3 && x % 5 < 3 && x < w * (5 + y / 18 % 4) / 9;
            *p = match (dark, ink) { (true, false) => 0x1E1E1E, (true, true) => 0xC8C8C8, (false, false) => 0xFFFFFF, _ => 0x303030 };
        }
    }

    /// Проверяет рисование; с PREVIEW_DIR ещё и сохраняет картинки для просмотра.
    #[test]
    fn renders_all_states() {
        let mails = [
            crate::mail::sample("Анна Смирнова", "Макеты к пятнице", "Привет! Отправляю обновлённые макеты главной страницы. Посмотри, пожалуйста, до пятницы: особенно интересен второй вариант с крупным заголовком. Если всё в порядке, в понедельник отдаём в разработку, а я пока подготовлю мобильную версию и иконки, и ещё соберу список вопросов к команде."),
            crate::mail::sample("Bank", "Выписка за декабрь с очень длинной темой, которая не помещается", "Ваша выписка готова."),
        ];
        let states: [(&str, bool, &[Mail], usize, Option<f32>, u32); 8] = [
            ("light", false, &mails, 0, None, 96), ("dark", true, &mails, 1, None, 96),
            ("empty", false, &[], 0, None, 96), ("denied", true, &[], 0, None, 96), ("wave", false, &mails[..1], 0, Some(0.55), 96),
            ("hidpi", true, &mails, 0, None, 168),
            ("doc_light", false, &mails, 0, None, 96), ("doc_dark", true, &mails, 0, None, 96),
        ];
        for (name, dark, mails, index, wave, dpi) in states {
            unsafe {
                let mut r = Renderer::new().unwrap();
                let mut s = Surface::new(dpi).unwrap();
                let w = s.glass.w;
                let paper = if name.starts_with("doc") { document } else { wallpaper };
                paper(s.back.pixels(), w, dark);
                assert!(r.accept_background(&mut s, true));
                assert!(!r.accept_background(&mut s, false));
                assert_eq!(r.dark_goal, dark as i32 as f32);
                let view = View { mails, index, status: if name == "denied" { Status::NoAccess } else { Status::Ok } };
                r.compose(&mut s, &view);
                r.shown_at = Instant::now() - Duration::from_secs(5);
                r.wave = wave.map(|t| Instant::now() - Duration::from_secs_f32(t));
                let before = s.out.pixels().to_vec();
                r.compose(&mut s, &view);
                assert_ne!(before, s.out.pixels(), "текст должен проявиться");
                if let Ok(dir) = std::env::var("PREVIEW_DIR") {
                    let over: Vec<u8> = s.out.pixels().iter().zip(&s.bg).flat_map(|(f, b)| {
                        let k = 255 - (f >> 24);
                        [0, 8, 16, 24].map(|o| ((f >> o & 255) + (b >> o & 255) * k / 255).min(255) as u8)
                    }).collect();
                    let mut bmp = b"BM".to_vec();
                    for v in [54 + over.len() as u32, 0, 54, 40, w as u32, (-(s.glass.h as i32)) as u32, 32 << 16 | 1, 0, 0, 0, 0, 0, 0] {
                        bmp.extend(v.to_le_bytes());
                    }
                    bmp.extend(over);
                    std::fs::write(format!("{dir}/{name}.bmp"), bmp).unwrap();
                }
            }
        }
    }
}
