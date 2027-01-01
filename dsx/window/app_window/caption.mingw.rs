//! The title bar of a task window: transparent, with the app's content running underneath.
//!
//! The window keeps its standard frame, so Windows still gives it its resize borders, its
//! shadow, its rounded corners, its system menu, snapping and the animations of a normal
//! window. Only the caption is taken away: `WM_NCCALCSIZE` makes the client area reach the
//! window's top edge, the app's frames fill it from there, and the window draws its caption
//! buttons over the app's top right corner in a visual of their own
//! ([`WindowPresenter::show_caption`]).
//!
//! The title bar is the guest's status bar. It keeps the height Windows gives a caption at the
//! window's DPI. The window reports it (`FromHost::Caption`) when it opens and whenever it
//! changes, and the guest gives the task a status bar inset of exactly that height, in the
//! task's pixels, as a phone gives an app the height of its status bar. An app that draws
//! edge to edge keeps its toolbar below the band and draws its own status bar background
//! under it; an app that does not gets the status bar background the guest draws in its status
//! bar colour there. Either way only what the app chooses to draw under the band is covered.
//! The guest image also sets its status bar height resources to this height at each
//! scale's density, for the apps that read those instead of their insets.
//!
//! The band belongs to Windows, as the platform-neutral [`CaptionLayout`] decides:
//! `WM_NCHITTEST` answers a caption button's code over the buttons (the maximize button's
//! code is what shows the Windows 11 snap layouts), the top resize edge's codes along the
//! top, and `HTCAPTION` everywhere else in the band, so dragging moves the window and a double
//! click maximizes it, both done by Windows; a right click opens the window menu. The
//! buttons themselves are pressed here, on the non-client mouse messages, so Windows never
//! draws its classic buttons over them.
//!
//! UI Automation clients find the title bar in the window's own tree, as buttons named in the
//! display language ([`super::accessibility`]). The title bar's information the window answers
//! (`WM_GETTITLEBARINFOEX`) gives the buttons' real places and marks them invisible, so the
//! non-client proxy Windows adds to every window's tree does not describe them a second time
//! ([`withdraw_from_proxies`]).
//!
//! The glyphs are dark over a light band and light over a dark one. What the app asked its
//! status bar's icons to be (`ToHost::CaptionTone`, from the appearance the guest's window
//! manager reports as the app changes it) decides, as it does on the guest's own status bar.
//! Only when the app expressed nothing does the presenter's reading of how light the app's
//! pixels under the band are ([`WindowPresenter::on_band_colour`]) decide. A band the window
//! fills takes the tone of its fill. Under a high contrast theme
//! the buttons take the theme's colors.
//!
//! At the left of the band the window draws the app's icon (the program's icon, which the
//! taskbar shows too, read at the small icon size of the window's DPI so it stays sharp) and
//! the app's name (the window's title, in Segoe UI Variable at the caption text size, cut
//! with an ellipsis before the buttons), both in the glyphs' color and fainter while the
//! window is inactive. The icon is `HTSYSMENU`, the code of a standard caption icon; a click
//! on it opens the window menu, the Windows 11 menu that replaces the classic system menu, and
//! a double click closes the window, as Windows' own icon does ([`super::window_menu`]).
//!
//! An icon drawn with nothing behind it can vanish into a band of its own colour, as a white
//! logo on a white title bar. Core reads the icon once at each size, and for the band the
//! window draws over it tells whether the icon's picture stands out; when it does not, the
//! adaptive icon is drawn whole, its own background layer under its foreground as the guest
//! composed it, and an icon without a background of its own on a borderless pale plate at its
//! own size ([`caption_icon::TitleIcon`]).
//!
//! An app that draws nothing behind the band (an old theme draws no system bar background)
//! would leave it black. The presenter samples the band and the row under it from the app's
//! frames ([`WindowPresenter::on_band_colour`]), and the band is then filled with the app's
//! top color, with glyphs in the tone that color calls for.
//!
//! The icon is the one the title bar of an app's program carries: an adaptive icon's
//! foreground layer alone ([`ProgramIcons::caption`]), so no square plate stands over the app, else
//! the program's own icon. The foreground alone keeps the margin the plate had, so its logo
//! is cropped to what it draws and fitted to the box a whole icon fills; the program's own
//! icon, which the taskbar and Alt+Tab show too, has its plate and is drawn as it is. While the task can go back (`ToHost::CaptionBack`), the icon's cell
//! shows a back arrow instead, a button of the caption buttons' look whose click sends the task
//! Back; its hit test code is `HTHELP`, which a window without a help button never otherwise
//! answers, so Windows leaves the press to this window. After a Back the arrow waits for the
//! task's state to be told again ([`BACK_SETTLE_MS`] at most) before it sends another, so a
//! quick second click never sends Back past the first screen, which would close the app.
//!
//! An app that draws its own title bar (`ToHost::CaptionMode`) fills the band with its own
//! content. The window then draws only the icon's cell and the buttons over it, and the points
//! of the band on the app's controls are `HTCLIENT`, so they reach the app as any point of the
//! client area does; the rest still drags the window. The core sets the band's height for such
//! an app and leaves out the icon's cell of an app with the title bar contract forced
//! ([`CaptionLayout::for_app`]); the window only passes it what it knows.

use std::cell::{Cell, RefCell};

use std::sync::mpsc::Sender;

use crate::compositor::caption::{
    below_title_bar_sample, own_frame_hit, scaled, shown_band_fill, shown_tone, title_bar_hit,
    tone_reason, window_band, AppTitleBar, BackButton, BandSample, CaptionBand, CaptionButton,
    CaptionHit, CaptionLayout, CaptionPalette, CaptionState, CaptionTone, TitleBarContent,
    TitleBarHit, TitleBarMode, TITLE_TEXT_AT_100,
};
use crate::compositor::caption_icon::{self, IconLook, TitleIcon};
use crate::compositor::caption_pieces::{buttons_slot, paint_caption_image};
use crate::compositor::window_hosts::FromHost;
use crate::compositor::window_sizing::{maximize_command, MaximizeCommand};
use crate::input::InputEvent;
#[cfg(test)]
use crate::keys::KeyAction;
use crate::tasks::Bounds;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE,
};
use windows_sys::Win32::Graphics::Gdi::{
    ClientToScreen, CreateCompatibleDC, CreateDIBSection, CreateFontIndirectW, DeleteDC,
    DeleteObject, DrawTextW, GdiFlush, GetSysColor, GetTextFaceW, ScreenToClient, SelectObject,
    SetBkMode, SetTextColor, ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    COLOR_BTNFACE, COLOR_BTNTEXT, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT,
    DEFAULT_CHARSET, DIB_RGB_COLORS, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE,
    DT_VCENTER, HDC, HFONT, LOGFONTW, SYS_COLOR_INDEX, TRANSPARENT,
};
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::Controls::MARGINS;
use windows_sys::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GetClientRect, GetMessageTime, IsZoomed, PostMessageW, SystemParametersInfoW,
    HTCAPTION, HTCLIENT, HTCLOSE, HTHELP, HTMAXBUTTON, HTMINBUTTON, HTSYSMENU, HTTOP, HTTOPLEFT,
    HTTOPRIGHT, NCCALCSIZE_PARAMS, SC_CLOSE, SC_MAXIMIZE, SC_MINIMIZE, SC_RESTORE,
    SPI_GETHIGHCONTRAST, TITLEBARINFOEX, WINDOW_EX_STYLE, WINDOW_STYLE, WM_GETTITLEBARINFOEX,
    WM_NCACTIVATE, WM_NCCALCSIZE, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN,
    WM_NCLBUTTONUP, WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_SYSCOMMAND,
};

use crate::app_window::splash::ProgramIcons;
use crate::app_window::AppWindowLooks;
use crate::compositor::present::WindowPresenter;
use crate::window_words::OwnFrame;

/// The borders Windows gives a window of `style` at `dpi`: how far its frame reaches past
/// its client area on the left, at the top (the caption with the top border), on the right
/// and at the bottom.
pub fn standard_frame(
    style: WINDOW_STYLE,
    ex_style: WINDOW_EX_STYLE,
    dpi: u32,
) -> (i32, i32, i32, i32) {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: the rectangle is a local the call only writes.
    unsafe { AdjustWindowRectExForDpi(&mut rect, style, 0, ex_style, dpi) };
    (-rect.left, -rect.top, rect.right, rect.bottom)
}

/// The height of the title bar at `dpi`: the caption and the top border of a standard
/// window, which is where a standard window's client area starts.
pub fn title_bar_height(style: WINDOW_STYLE, ex_style: WINDOW_EX_STYLE, dpi: u32) -> u32 {
    standard_frame(style, ex_style, dpi).1.max(0) as u32
}

/// The frame of a task window, whose client area reaches its top edge: the standard
/// window's borders without its caption. A maximized window keeps its top border too, which
/// Windows places off the screen, as it does the other three.
pub fn task_frame(
    style: WINDOW_STYLE,
    ex_style: WINDOW_EX_STYLE,
    dpi: u32,
    maximized: bool,
) -> (i32, i32, i32, i32) {
    let (left, _, right, bottom) = standard_frame(style, ex_style, dpi);
    (left, if maximized { bottom } else { 0 }, right, bottom)
}

/// Whether a high contrast theme is on.
unsafe fn high_contrast() -> bool {
    let mut contrast: HIGHCONTRASTW = std::mem::zeroed();
    contrast.cbSize = std::mem::size_of::<HIGHCONTRASTW>() as u32;
    SystemParametersInfoW(
        SPI_GETHIGHCONTRAST,
        contrast.cbSize,
        &mut contrast as *mut HIGHCONTRASTW as *mut std::ffi::c_void,
        0,
    ) != 0
        && contrast.dwFlags & HCF_HIGHCONTRASTON != 0
}

/// A system color as 0xAARRGGBB, opaque.
unsafe fn system_color(index: SYS_COLOR_INDEX) -> u32 {
    let bgr = GetSysColor(index);
    0xFF00_0000 | ((bgr & 0xff) << 16) | (bgr & 0xff00) | ((bgr >> 16) & 0xff)
}

/// The colors the buttons are drawn in: the theme's under high contrast, otherwise those of
/// Windows' own caption buttons for glyphs of `tone`.
///
/// # Safety
///
/// Reads the system's colours and high contrast setting; any thread may call it.
pub unsafe fn palette(tone: CaptionTone) -> CaptionPalette {
    if !high_contrast() {
        return CaptionPalette::of(tone);
    }
    let highlight = system_color(COLOR_HIGHLIGHT);
    let highlight_text = system_color(COLOR_HIGHLIGHTTEXT);
    CaptionPalette {
        rest: system_color(COLOR_BTNFACE),
        glyph: system_color(COLOR_BTNTEXT),
        glyph_highlighted: highlight_text,
        glyph_inactive: system_color(COLOR_GRAYTEXT),
        button_inactive: system_color(COLOR_GRAYTEXT),
        hover: highlight,
        pressed: highlight,
        close_hover: highlight,
        close_pressed: highlight,
        close_glyph: highlight_text,
    }
}

/// The button a hit test code names.
fn button_of(code: u32) -> Option<CaptionButton> {
    match code {
        HTMINBUTTON => Some(CaptionButton::Minimize),
        HTMAXBUTTON => Some(CaptionButton::Maximize),
        HTCLOSE => Some(CaptionButton::Close),
        _ => None,
    }
}

/// Whether a pointer move over the title bar part `code` goes on to Windows' default
/// handling. Over the minimise and close buttons and the back arrow it does not, so Windows
/// never hot-tracks a classic button there. Over the maximise button it does: Windows 11
/// starts the Snap Layouts flyout from the default handling of that move, and the window has
/// no classic caption left for it to draw over.
fn move_goes_to_windows(code: u32) -> bool {
    !matches!(code, HTMINBUTTON | HTCLOSE | HT_BACK)
}

/// The hit test code of what a point belongs to.
fn code_of(hit: CaptionHit) -> u32 {
    match hit {
        CaptionHit::Client => HTCLIENT,
        CaptionHit::Caption => HTCAPTION,
        CaptionHit::Button(CaptionButton::Minimize) => HTMINBUTTON,
        CaptionHit::Button(CaptionButton::Maximize) => HTMAXBUTTON,
        CaptionHit::Button(CaptionButton::Close) => HTCLOSE,
        CaptionHit::Top => HTTOP,
        CaptionHit::TopLeft => HTTOPLEFT,
        CaptionHit::TopRight => HTTOPRIGHT,
    }
}

/// The hit test code of the back arrow in the icon's cell. A window without a help button
/// never answers it otherwise, and this window presses it itself, as it does its buttons.
pub const HT_BACK: u32 = HTHELP;

/// The hit test code of the client point (`x`, `y`) of a window laid out as `layout`, its
/// title bar showing `mode`. The app's icon is `HTSYSMENU`, so a press on it opens the system
/// menu as a caption icon's does; the back arrow in its place is [`HT_BACK`]; an app's control
/// in a band it draws itself is `HTCLIENT`; the rest is as the layout says.
fn hit_code(layout: &CaptionLayout, x: i32, y: i32, mode: &TitleBarMode) -> u32 {
    match title_bar_hit(layout, x, y, mode) {
        TitleBarHit::SystemMenu => HTSYSMENU,
        TitleBarHit::Back => HT_BACK,
        TitleBarHit::Window(hit) => code_of(hit),
    }
}

/// The title bar and its minimize, maximize and close buttons, in screen pixels, of a window
/// laid out as `layout` whose client area's top left corner is at (`x`, `y`) on the screen:
/// what `WM_GETTITLEBARINFOEX` answers. Windows works them out from a standard caption, which
/// this window's client area has taken over, and so reported buttons one pixel high at the
/// window's top edge to UI Automation and a title bar below the real one.
pub fn title_bar_rects(layout: &CaptionLayout, x: i32, y: i32) -> (RECT, [RECT; 3]) {
    let rect = |(left, top, width, height): (i32, i32, u32, u32)| RECT {
        left: x + left,
        top: y + top,
        right: x + left + width as i32,
        bottom: y + top + height as i32,
    };
    let title = rect((0, 0, layout.width, layout.height));
    let buttons = CaptionButton::ALL.map(|button| rect(layout.button_rect(button)));
    (title, buttons)
}

/// `STATE_SYSTEM_INVISIBLE`, the state bit of a part of a title bar that is not there.
const STATE_INVISIBLE: u32 = 0x0000_8000;

/// Marks the title bar and its buttons invisible in the states `WM_GETTITLEBARINFOEX`
/// answers (`rgstate`: the title bar, a reserved one, minimize, maximize, help and close).
///
/// UI Automation's non-client proxy, which every client merges into a window's tree, and the
/// standard title bar object of Microsoft Active Accessibility build a caption's elements from
/// this answer. The window's own tree has the title bar the window draws, every button named
/// and placed, with the window menu Alt+Space opens, the back arrow, Restore in full screen,
/// and the buttons kept while a full screen window hides them ([`super::accessibility`]). Left
/// visible, the proxy's copy would stand beside them: a second set of buttons, without the
/// icon's back arrow, gone while the window fills its monitor, which clients would find first
/// at a point (the proxy answers the band's hit test codes before the window's own tree is
/// asked). Marked invisible, the proxy leaves them out, and clients find the window's own. The
/// rectangles stay the real ones, for any caller that reads where the buttons are.
fn withdraw_from_proxies(states: &mut [u32; 6]) {
    for (index, state) in states.iter_mut().enumerate() {
        // Index 1 is reserved and holds nothing.
        if index != 1 {
            *state |= STATE_INVISIBLE;
        }
    }
}

pub use crate::keys::back_keys;

/// How long after a Back the arrow sends no other, unless the task's state is told again
/// first, in milliseconds. The guest tells the new state once the screen has gone, which takes
/// about as long as its transition; until then the arrow's state is stale, and a second Back
/// on what is by then the first screen would close the app.
pub const BACK_SETTLE_MS: u32 = 700;

/// The faces the app's name is written in, the first one installed winning: Segoe UI
/// Variable at its optical size for caption text, then at its text size, then Segoe UI,
/// which Windows before 11 has.
const TITLE_FACES: [&str; 3] = [
    "Segoe UI Variable Small",
    "Segoe UI Variable Text",
    "Segoe UI",
];

/// The caption font at `dpi`, selected into nothing. Null when none could be made.
unsafe fn caption_font(dc: HDC, dpi: u32) -> HFONT {
    for (index, face) in TITLE_FACES.iter().enumerate() {
        let mut font: LOGFONTW = std::mem::zeroed();
        // A negative height is the characters' height, as a caption's text size is given.
        font.lfHeight = -(scaled(TITLE_TEXT_AT_100, dpi) as i32);
        font.lfWeight = 400;
        font.lfCharSet = DEFAULT_CHARSET as _;
        // Gray antialiasing: the text is drawn as coverage, on a transparent band.
        font.lfQuality = ANTIALIASED_QUALITY as _;
        let units = face.encode_utf16().take(31);
        for (slot, unit) in font.lfFaceName.iter_mut().zip(units) {
            *slot = unit;
        }
        let handle = CreateFontIndirectW(&font);
        if handle.is_null() {
            continue;
        }
        if index == TITLE_FACES.len() - 1 {
            return handle;
        }
        // GDI makes a font of another face when the one asked for is not installed.
        let old = SelectObject(dc, handle);
        let mut got = [0u16; 32];
        let length = GetTextFaceW(dc, 32, got.as_mut_ptr()).max(0) as usize;
        SelectObject(dc, old);
        let got = String::from_utf16_lossy(&got[..length.min(got.len())]);
        if got.trim_end_matches('\0').eq_ignore_ascii_case(face) {
            return handle;
        }
        DeleteObject(handle);
    }
    std::ptr::null_mut()
}

/// The processor draws the name. For any other kind of target Direct2D makes a Direct3D device, each
/// time the name or its room changes: the GPU's driver is loaded in every app window's program then, and
/// stays there.
const TITLE_DRAWN_BY: windows::Win32::Graphics::Direct2D::D2D1_RENDER_TARGET_TYPE =
    windows::Win32::Graphics::Direct2D::D2D1_RENDER_TARGET_TYPE_SOFTWARE;

/// Draws `text` white on transparent into the bitmap selected into `dc` (`size` pixels),
/// in the first of [`TITLE_FACES`] installed, `px` pixels to the em, vertically centred and
/// cut with an ellipsis: DirectWrite lays it out and Direct2D draws it with grayscale
/// antialiasing at the bitmap's own pixels. Returns false when it could not, and GDI draws
/// it instead.
///
/// GDI's grayscale text follows each font's smoothing table, which turns smoothing off at
/// the small sizes a caption has at 100% to 150%: the name came out in hard, stair-stepped
/// pixels on a monitor of those scales, while at 200% it was smooth. Direct2D smooths it at
/// every size, as Windows' own title bars do.
unsafe fn smooth_title(dc: HDC, text: &[u16], size: (u32, u32), px: u32) -> bool {
    use windows::core::BOOL;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::RECT as WinRect;
    use windows::Win32::Graphics::Direct2D::Common::{
        D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
    };
    use windows::Win32::Graphics::Direct2D::{
        D2D1CreateFactory, ID2D1Factory, D2D1_DRAW_TEXT_OPTIONS_NONE,
        D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
        D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_USAGE_NONE,
        D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
    };
    use windows::Win32::Graphics::DirectWrite::{
        DWriteCreateFactory, IDWriteFactory, IDWriteFontCollection, DWRITE_FACTORY_TYPE_SHARED,
        DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TRIMMING,
        DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Gdi::HDC as WinHdc;

    if text.is_empty() || px == 0 {
        return false;
    }
    let draw = || -> windows::core::Result<()> {
        let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let mut fonts: Option<IDWriteFontCollection> = None;
        write.GetSystemFontCollection(&mut fonts, false)?;
        let fonts = fonts.ok_or_else(windows::core::Error::empty)?;
        // The first face installed; DirectWrite would silently put another in its place.
        let face = TITLE_FACES
            .iter()
            .map(|face| face.encode_utf16().chain([0]).collect::<Vec<u16>>())
            .find(|face| {
                let (mut index, mut exists) = (0u32, BOOL(0));
                fonts
                    .FindFamilyName(PCWSTR(face.as_ptr()), &mut index, &mut exists)
                    .is_ok()
                    && exists.as_bool()
            })
            .ok_or_else(windows::core::Error::empty)?;
        let locale: Vec<u16> = "en-us".encode_utf16().chain([0]).collect();
        let format = write.CreateTextFormat(
            PCWSTR(face.as_ptr()),
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            px as f32,
            PCWSTR(locale.as_ptr()),
        )?;
        format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
        format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let ellipsis = write.CreateEllipsisTrimmingSign(&format)?;
        let trimming = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            delimiter: 0,
            delimiterCount: 0,
        };
        format.SetTrimming(&trimming, &ellipsis)?;
        let layout = write.CreateTextLayout(text, &format, size.0 as f32, size.1 as f32)?;
        let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        // 96 DPI: one unit is one of the bitmap's pixels, which are already the monitor's.
        let properties = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: TITLE_DRAWN_BY,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let target = factory.CreateDCRenderTarget(&properties)?;
        let bounds = WinRect {
            left: 0,
            top: 0,
            right: size.0 as i32,
            bottom: size.1 as i32,
        };
        target.BindDC(WinHdc(dc), &bounds)?;
        let white = D2D1_COLOR_F {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 1.0,
        };
        let brush = target.CreateSolidColorBrush(&white, None)?;
        target.BeginDraw();
        target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        target.Clear(Some(&D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        }));
        target.DrawTextLayout(
            windows_numerics::Vector2 { X: 0.0, Y: 0.0 },
            &layout,
            &brush,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
        );
        target.EndDraw(None, None)
    };
    draw().is_ok()
}

/// `title` laid out in the caption font at `dpi` in a box of `size` pixels, vertically
/// centred and cut with an ellipsis where it would run past the box, as one coverage byte
/// per pixel. `None` when there is nothing to draw or GDI cannot draw it.
///
/// # Safety
///
/// Draws with GDI objects of its own, made and freed here; any thread may call it.
pub unsafe fn title_mask(title: &str, size: (u32, u32), dpi: u32) -> Option<Vec<u8>> {
    if title.trim().is_empty() || size.0 == 0 || size.1 == 0 {
        return None;
    }
    let (width, height) = (size.0 as i32, size.1 as i32);
    let dc = CreateCompatibleDC(std::ptr::null_mut());
    if dc.is_null() {
        return None;
    }
    let mut info: BITMAPINFO = std::mem::zeroed();
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width,
        // Negative: the rows come top first.
        biHeight: -height,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        ..std::mem::zeroed()
    };
    let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
    let bitmap = CreateDIBSection(
        dc,
        &info,
        DIB_RGB_COLORS,
        &mut bits,
        std::ptr::null_mut(),
        0,
    );
    if bitmap.is_null() || bits.is_null() {
        if !bitmap.is_null() {
            DeleteObject(bitmap);
        }
        DeleteDC(dc);
        return None;
    }
    let old_bitmap = SelectObject(dc, bitmap);
    let font = caption_font(dc, dpi);
    let old_font = if font.is_null() {
        None
    } else {
        Some(SelectObject(dc, font))
    };
    SetBkMode(dc, TRANSPARENT as _);
    // White on the bitmap's black: each pixel's brightness is the text's coverage.
    SetTextColor(dc, 0x00FF_FFFF);
    let mut text: Vec<u16> = title.encode_utf16().collect();
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    };
    if !smooth_title(dc, &text, (size.0, size.1), scaled(TITLE_TEXT_AT_100, dpi)) {
        DrawTextW(
            dc,
            text.as_mut_ptr(),
            text.len() as i32,
            &mut rect,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
    }
    GdiFlush();
    let pixels = std::slice::from_raw_parts(bits as *const u8, (width * height * 4) as usize);
    let mask = pixels
        .chunks(4)
        .map(|pixel| pixel[0].max(pixel[1]).max(pixel[2]))
        .collect();
    if let Some(old) = old_font {
        SelectObject(dc, old);
        DeleteObject(font);
    }
    SelectObject(dc, old_bitmap);
    DeleteObject(bitmap);
    DeleteDC(dc);
    Some(mask)
}

/// What a title bar was drawn from, so a message that changes nothing draws nothing: the
/// layout, the buttons' state, the colors, the DPI, the name, the fill, whether the app draws
/// its own title bar, the back arrow, and how the icon is drawn.
type Drawn = (
    CaptionLayout,
    CaptionState,
    CaptionPalette,
    u32,
    String,
    Option<u32>,
    bool,
    Option<BackButton>,
    Option<IconLook>,
    Option<crate::key_map_hud::CaptionKeyMap>,
);

/// The hit test code of the title bar's key map cells: a press there is the window's, and
/// neither moves it nor reaches the app.
const HT_KEY_MAP: u32 = windows_sys::Win32::UI::WindowsAndMessaging::HTOBJECT;

/// The app's icon `side` pixels square, as a title bar draws it: an adaptive icon's logo
/// alone with the whole icon (its own background layer under the foreground, as the guest
/// composed it) for a band the logo would vanish into, else the whole icon alone. It is the
/// one the window manager sent since the program started, else the adaptive icon's foreground
/// the program carries with the program's own icon `icon_id`, else that icon alone.
pub fn title_icon(icons: &ProgramIcons, icon_id: usize, side: u32) -> Option<TitleIcon> {
    let program_icon = || {
        super::splash::icon_pixels(icon_id, side)
            .filter(|(_, size)| *size == (side, side))
            .map(|(pixels, _)| pixels)
    };
    if let Some(live) = super::live_icon::current() {
        let whole = super::live_icon::premultiplied(&live.icon_png, side);
        let logo = (!live.caption_icon_png.is_empty())
            .then(|| super::live_icon::caption_logo(&live.caption_icon_png, side))
            .flatten();
        let icon = match logo {
            Some(logo) => TitleIcon::adaptive(logo, whole, side),
            None => whole.and_then(|whole| TitleIcon::new(whole, side)),
        };
        if icon.is_some() {
            return icon;
        }
    }
    match super::splash::caption_icon_pixels(icons, side) {
        Some(logo) => TitleIcon::adaptive(logo, program_icon(), side),
        None => program_icon().and_then(|icon| TitleIcon::new(icon, side)),
    }
}

/// The title bar's icon at one side, read once for each side: the adaptive icon's logo with
/// its whole icon, else the whole icon; `icon` is `None` when there is neither.
struct IconPixels {
    side: u32,
    icon: Option<TitleIcon>,
}

/// A task window's title bar: the tone and state of its buttons, the app's icon and name,
/// and the height it last reported.
/// What the title was laid out for: the text, the box it fits in and the DPI.
type TitleKey = (String, (u32, u32), u32);

/// Where a title bar writes a line of the log.
pub type CaptionLog = Box<dyn Fn(&str)>;

pub struct CaptionWindow {
    /// What the window looks like: its display model and the program's icons.
    looks: &'static AppWindowLooks,
    task_id: i32,
    style: WINDOW_STYLE,
    ex_style: WINDOW_EX_STYLE,
    /// The program's icon resource: the app's, in an app's copy of the window host.
    icon_id: usize,
    /// The app's name: the window's title.
    title: RefCell<String>,
    /// What was last read from the app's frame under the band: the color the band is filled
    /// with while the app leaves it empty, and how light the band is.
    sample: Cell<BandSample>,
    /// The tone the glyphs, the name and the frame are drawn in now ([`shown_tone`]); `None`
    /// while neither a sample nor the app has decided it, when they are drawn in the default
    /// tone ([`CaptionWindow::shown`]).
    shown: Cell<Option<CaptionTone>>,
    /// The icon as last read, at the side it was read at.
    icon: RefCell<Option<IconPixels>>,
    /// How the icon was last drawn: bare, or on a plate over a band it would vanish into.
    icon_look: Cell<Option<IconLook>>,
    /// The name as last laid out, and what it was laid out for: text, box and DPI.
    text: RefCell<Option<(TitleKey, Option<Vec<u8>>)>>,
    /// The tone the app asked for; `None` while it expressed nothing, so the pixels decide.
    tone: Cell<Option<CaptionTone>>,
    hovered: Cell<Option<CaptionButton>>,
    pressed: Cell<Option<CaptionButton>>,
    active: Cell<bool>,
    /// The band last reported; all 0 before the first report.
    reported: Cell<CaptionBand>,
    /// Whether the app draws its own title bar, and where its controls are in the band.
    app_drawn: Cell<bool>,
    interactive: RefCell<Vec<Bounds>>,
    /// Whether the app has the title bar contract forced on it, so the band has no icon cell.
    forced: Cell<bool>,
    /// Whether the app starts below the title bar, so the window paints the band opaque, and
    /// the color it is painted with now.
    below: Cell<bool>,
    filled: Cell<Option<u32>>,
    /// Whether the icon's cell shows the back arrow, and whether the pointer is over it or
    /// presses it.
    back: Cell<bool>,
    back_hovered: Cell<bool>,
    back_pressed: Cell<bool>,
    /// When (the message clock, in milliseconds) the arrow last sent Back, until the task's
    /// state is told again.
    back_sent: Cell<Option<u32>>,
    /// Whether the window menu is open over this window, which keeps the title bar drawn as
    /// active while the menu has the foreground.
    menu_open: Cell<bool>,
    /// Where the back arrow's Back goes: the window host's input for the guest.
    input: Sender<InputEvent>,
    /// Whether Windows will say when the pointer leaves the non-client area.
    tracking: Cell<bool>,
    /// What was last drawn, so a message that changes nothing draws nothing.
    drawn: RefCell<Option<Drawn>>,
    /// Whether the window fills its monitor, where its title bar shows only while the pointer
    /// is at the top edge: it then has no resize edges, and its middle button leaves full
    /// screen, drawn as Restore.
    full_screen: Cell<bool>,
    /// Whether the title bar may be drawn now, as the window says from its mode and reveal
    /// (`caption_on_screen` in the core): off while a window that fills its monitor hides it,
    /// so a new title, tone, band colour or activation does not bring it back.
    on_screen: Cell<bool>,
    /// Where the window says which tone its glyphs take and why, once per change.
    log: RefCell<Option<CaptionLog>>,
    /// The highest scale of the desktop's monitors, read at the first paint and again after a
    /// change of the system's settings.
    highest_dpi: Cell<Option<u32>>,
    /// The width of the slot the buttons are drawn in, 0 before the first paint; it never
    /// narrows ([`buttons_slot`]).
    slot: Cell<u32>,
    /// The frame the app draws around its window itself, which then has no title bar here.
    own_frame: Cell<Option<OwnFrame>>,
}

impl CaptionWindow {
    pub fn new(
        task_id: i32,
        style: WINDOW_STYLE,
        ex_style: WINDOW_EX_STYLE,
        icon_id: usize,
        input: Sender<InputEvent>,
        looks: &'static AppWindowLooks,
    ) -> CaptionWindow {
        CaptionWindow {
            looks,
            task_id,
            style,
            ex_style,
            icon_id,
            title: RefCell::new(String::new()),
            sample: Cell::new(BandSample::default()),
            shown: Cell::new(None),
            icon: RefCell::new(None),
            icon_look: Cell::new(None),
            text: RefCell::new(None),
            tone: Cell::new(None),
            hovered: Cell::new(None),
            pressed: Cell::new(None),
            active: Cell::new(true),
            reported: Cell::new(CaptionBand::default()),
            app_drawn: Cell::new(false),
            interactive: RefCell::new(Vec::new()),
            forced: Cell::new(false),
            below: Cell::new(false),
            filled: Cell::new(None),
            back: Cell::new(false),
            back_hovered: Cell::new(false),
            back_pressed: Cell::new(false),
            back_sent: Cell::new(None),
            menu_open: Cell::new(false),
            input,
            tracking: Cell::new(false),
            drawn: RefCell::new(None),
            full_screen: Cell::new(false),
            on_screen: Cell::new(true),
            log: RefCell::new(None),
            highest_dpi: Cell::new(None),
            slot: Cell::new(0),
            own_frame: Cell::new(None),
        }
    }

    /// Has `log` told, once per change, which tone the glyphs, the name and the back arrow
    /// take and why ([`tone_reason`]).
    pub fn set_log(&self, log: CaptionLog) {
        *self.log.borrow_mut() = Some(log);
    }

    /// Whether the app draws its own title bar, and where its controls are in the band, in
    /// client pixels; or (`below`) that the app starts below the title bar, so the band is
    /// painted opaque in the color the app's frame has there, and is never the app's. `forced`,
    /// with `app_drawn`: the app has the title bar contract forced on it, so the band has no
    /// icon cell, and the band is reported again with none (`report`) once it was reported.
    ///
    /// # Safety
    ///
    /// `hwnd` is this window, a live window of the calling thread.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn set_mode(
        &self,
        hwnd: HWND,
        app_drawn: bool,
        interactive: Vec<Bounds>,
        below: bool,
        forced: bool,
        presenter: Option<&WindowPresenter>,
        report: &dyn Fn(FromHost),
    ) {
        let app_drawn = app_drawn && !below;
        self.app_drawn.set(app_drawn);
        *self.interactive.borrow_mut() = if app_drawn { interactive } else { Vec::new() };
        let forced = forced && app_drawn;
        // The icon's cell the task was told of goes, or comes back: the band is told again,
        // unless the window has no title bar now (it said 0 and says the band when it has).
        if self.forced.replace(forced) != forced && self.reported.get().height > 0 {
            self.report_height(hwnd, report);
        }
        if self.below.replace(below) != below {
            self.filled.set(None);
        }
        self.retone(hwnd);
        self.paint(hwnd, presenter);
    }

    /// The app draws the whole of its window from now on, or leaves the title bar to this one
    /// again (`None`). The band the task was told of goes, or comes back.
    ///
    /// # Safety
    ///
    /// `hwnd` is this window, a live window of the calling thread.
    pub unsafe fn set_own_frame(
        &self,
        hwnd: HWND,
        own_frame: Option<OwnFrame>,
        presenter: Option<&WindowPresenter>,
        report: &dyn Fn(FromHost),
    ) {
        let had = self.own_frame.replace(own_frame).is_some();
        if had == own_frame.is_some() {
            return;
        }
        if had {
            self.repaint(hwnd, presenter);
        } else {
            self.hide(presenter);
            if let Some(presenter) = presenter {
                presenter.set_title_bar_colour(None);
            }
        }
        if !self.full_screen.get() {
            self.report_height(hwnd, report);
        }
    }

    /// Whether the app draws the whole of its window, so there is no title bar here.
    pub fn is_the_apps(&self) -> bool {
        self.own_frame.get().is_some()
    }

    /// What the app does with the band, as the layout needs it.
    fn app_title_bar(&self) -> AppTitleBar {
        AppTitleBar {
            app_drawn: self.app_drawn.get(),
            forced: self.forced.get(),
        }
    }

    /// Whether the icon's cell shows the back arrow: the task has somewhere to go back to.
    ///
    /// # Safety
    ///
    /// `hwnd` is this window, a live window of the calling thread.
    pub unsafe fn set_back(&self, hwnd: HWND, back: bool, presenter: Option<&WindowPresenter>) {
        if self.back.replace(back) != back {
            self.back_hovered.set(false);
            self.back_pressed.set(false);
        }
        // The task's state is fresh again: the arrow may send the next Back.
        self.back_sent.set(None);
        self.paint(hwnd, presenter);
    }

    /// The window fills its monitor now, or no longer does.
    pub fn set_full_screen(&self, full_screen: bool) {
        self.full_screen.set(full_screen);
        self.drawn.replace(None);
    }

    /// Whether the title bar may be drawn now (`true`), or waits while the window hides it
    /// (`false`): every paint asked for meanwhile draws nothing, and the next one after it
    /// comes back draws it whole.
    /// The title bar's height over the top of the client area now; 0 while the window hides
    /// it.
    ///
    /// # Safety
    ///
    /// `hwnd` is this window, a live window of the calling thread.
    pub unsafe fn bar_height(&self, hwnd: HWND) -> u32 {
        if self.on_screen.get() {
            self.layout(hwnd).height
        } else {
            0
        }
    }

    pub fn set_on_screen(&self, on_screen: bool) {
        if self.on_screen.replace(on_screen) != on_screen {
            self.drawn.replace(None);
        }
    }

    /// Takes the title bar away, as a full screen window does once the pointer leaves it. The
    /// next paint draws it whole again.
    pub fn hide(&self, presenter: Option<&WindowPresenter>) {
        self.drawn.replace(None);
        self.hovered.set(None);
        self.pressed.set(None);
        if let Some(presenter) = presenter {
            presenter.hide_caption();
        }
    }

    /// Whether the icon's cell shows the back arrow now, for the window's accessibility.
    pub fn shows_back(&self) -> bool {
        self.back.get()
    }

    /// The pointer pressed the back arrow.
    pub fn press_back(&self) {
        self.back_pressed.set(true);
    }

    /// The pointer let go of the back arrow at `time_ms` of the message clock: the task is sent
    /// Back when the arrow was pressed, the task can go back, and its state has been told since
    /// the last Back (or that Back is [`BACK_SETTLE_MS`] old). Returns whether Back was sent.
    pub fn release_back(&self, time_ms: u32) -> bool {
        let pressed = self.back_pressed.replace(false);
        if !pressed || !self.back.get() {
            return false;
        }
        if let Some(sent) = self.back_sent.get() {
            if time_ms.wrapping_sub(sent) < BACK_SETTLE_MS {
                return false;
            }
        }
        self.back_sent.set(Some(time_ms));
        for key in back_keys(self.task_id, time_ms) {
            // The sender ends only when the window host stops; Back then has nowhere to go.
            let _ = self.input.send(InputEvent::Key(key));
        }
        true
    }

    /// The window menu opened over this window, or closed. While it is open the title bar
    /// stays drawn as active, as it does under Windows' own system menu.
    pub fn set_menu_open(&self, open: bool) {
        self.menu_open.set(open);
    }

    pub fn menu_open(&self) -> bool {
        self.menu_open.get()
    }

    /// What the title bar shows besides its layout, for its hit test.
    fn mode<'a>(&self, interactive: &'a [Bounds]) -> TitleBarMode<'a> {
        TitleBarMode {
            app_drawn: self.app_drawn.get(),
            interactive,
            back: self.back.get(),
        }
    }

    /// The back arrow as the icon's cell draws it now; `None` while it shows the icon.
    fn back_button(&self) -> Option<BackButton> {
        self.back.get().then(|| BackButton {
            hovered: self.back_hovered.get(),
            pressed: self.back_pressed.get(),
        })
    }

    /// Where the title bar and its buttons are in `hwnd` now, over an app that draws its own
    /// title bar or not.
    ///
    /// # Safety
    ///
    /// `hwnd` is this window, a live window of the calling thread.
    pub unsafe fn layout(&self, hwnd: HWND) -> CaptionLayout {
        let dpi = GetDpiForWindow(hwnd).max(96);
        let mut client: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut client);
        let maximized = IsZoomed(hwnd) != 0 || self.full_screen.get();
        let border = if maximized {
            0
        } else {
            standard_frame(self.style, self.ex_style, dpi).3.max(0) as u32
        };
        CaptionLayout::new(
            (client.right - client.left).max(0) as u32,
            title_bar_height(self.style, self.ex_style, dpi),
            dpi,
            border,
        )
        .for_app(self.app_title_bar(), dpi, self.looks.window.model)
    }

    /// Lets DWM draw the window's shadow and border around a client area that reaches the
    /// window's top edge. Called once the window exists.
    ///
    /// # Safety
    ///
    /// `hwnd` is this window, a live window of the calling thread.
    pub unsafe fn extend_frame(&self, hwnd: HWND) {
        let margins = MARGINS {
            cxLeftWidth: 0,
            cxRightWidth: 0,
            cyTopHeight: 1,
            cyBottomHeight: 0,
        };
        DwmExtendFrameIntoClientArea(hwnd, &margins);
        self.apply_tone(hwnd);
    }

    /// The app's status bar calls for `tone`, or for nothing (`None`). The buttons take the
    /// tone it calls for, and the window's frame the matching dark or light mode, unless the
    /// window fills the band; while it calls for nothing, the pixels under the band decide.
    ///
    /// # Safety
    ///
    /// `hwnd` is this window, a live window of the calling thread.
    pub unsafe fn set_tone(
        &self,
        hwnd: HWND,
        tone: Option<CaptionTone>,
        presenter: Option<&WindowPresenter>,
    ) {
        self.tone.set(tone);
        self.retone(hwnd);
        self.paint(hwnd, presenter);
    }

    /// What the presenter last read from the app's frame under the band: the band takes the
    /// fill (0xAARRGGBB), the app's top color, while the app leaves the band empty, or stays
    /// transparent without one; the glyphs take the tone the fill calls for, else the app's,
    /// else the one the band's lightness calls for.
    ///
    /// # Safety
    ///
    /// `hwnd` is this window, a live window of the calling thread.
    pub unsafe fn set_sample(
        &self,
        hwnd: HWND,
        sample: BandSample,
        presenter: Option<&WindowPresenter>,
    ) {
        self.sample.set(sample);
        self.retone(hwnd);
        self.paint(hwnd, presenter);
    }

    /// The app's name, which the title bar shows: the window's title.
    ///
    /// # Safety
    ///
    /// `hwnd` is this window, a live window of the calling thread.
    pub unsafe fn set_title(&self, hwnd: HWND, title: &str, presenter: Option<&WindowPresenter>) {
        *self.title.borrow_mut() = title.to_owned();
        self.paint(hwnd, presenter);
    }

    /// What the band shows under the title bar: what the presenter last read, with the fill
    /// of an app that starts below the title bar ([`below_title_bar_sample`]).
    fn band_sample(&self) -> BandSample {
        let sample = self.sample.get();
        if self.below.get() {
            below_title_bar_sample(sample, self.tone.get(), self.filled.get())
        } else {
            sample
        }
    }

    /// The color the band is filled with: the app's top color while it leaves the band
    /// empty, and always a color for an app that starts below the title bar. An app that
    /// draws its own title bar is never filled over.
    fn fill(&self) -> Option<u32> {
        shown_band_fill(self.band_sample(), self.app_drawn.get())
    }

    /// Settles the tone the glyphs, the name and the frame are drawn in, from the app's
    /// status bar and the pixels under the band ([`shown_tone`]), and gives the frame its
    /// mode when the tone changed.
    ///
    /// # Safety
    ///
    /// `hwnd` is this window, a live window of the calling thread.
    unsafe fn retone(&self, hwnd: HWND) {
        let before = self.shown();
        let decided_before = self.shown.get();
        let sample = self.band_sample();
        if self.below.get() {
            self.filled.set(sample.fill);
        }
        let decided = shown_tone(
            self.tone.get(),
            sample,
            self.app_drawn.get(),
            self.shown.get(),
        );
        self.shown.set(decided);
        if decided != decided_before {
            if let Some(log) = self.log.borrow().as_ref() {
                let reason = tone_reason(self.tone.get(), sample, self.app_drawn.get(), decided);
                log(&format!(
                    "task {}: the title bar's name, back arrow and buttons take {}: {reason}",
                    self.task_id,
                    self.shown().describe()
                ));
            }
        }
        if self.shown() != before {
            self.apply_tone(hwnd);
        }
    }

    /// The tone the glyphs, the name and the frame are drawn in now: the decided one, or the
    /// default while nothing has decided it.
    fn shown(&self) -> CaptionTone {
        self.shown.get().unwrap_or_default()
    }

    /// The tone the name, the back arrow and the buttons are drawn in now.
    pub fn glyph_tone(&self) -> CaptionTone {
        self.shown()
    }

    /// How the title bar's icon, `side` pixels square, is drawn over the band now: as it is
    /// while its picture stands out against the band, else whole or on a borderless plate
    /// ([`TitleIcon::look`]). The icon is read once for each side, and the look for a band is
    /// two searches in what was read then.
    fn choose_icon_look(&self, side: u32, palette: &CaptionPalette) -> Option<IconLook> {
        let mut cache = self.icon.borrow_mut();
        if cache.as_ref().map(|icon| icon.side) != Some(side) {
            *cache = Some(self.read_icon(side));
        }
        let icon = cache.as_ref()?.icon.as_ref()?;
        // Under high contrast the band is the theme's color.
        let background = if palette.rest >> 24 != 0 && !self.app_drawn.get() {
            let fill = BandSample {
                fill: Some(palette.rest),
                luminance: None,
                range: None,
                band: None,
            };
            caption_icon::background_luminance(fill, false, self.shown())
        } else {
            caption_icon::background_luminance(
                self.band_sample(),
                self.app_drawn.get(),
                self.shown(),
            )
        };
        let look = icon.look(background, self.icon_look.get());
        self.icon_look.set(Some(look));
        Some(look)
    }

    /// The title bar's icon `side` pixels square: the adaptive icon's logo alone when there is
    /// one, else the whole icon, from the ones the window manager sent since the program
    /// started, else from the ones the program carries.
    fn read_icon(&self, side: u32) -> IconPixels {
        let icon = title_icon(&self.looks.icons, self.icon_id, side);
        IconPixels { side, icon }
    }

    /// The app's name laid out for a box of `size` at `dpi`, laid out again only when one of
    /// them changes.
    unsafe fn title_pixels(&self, size: (u32, u32), dpi: u32) -> Option<Vec<u8>> {
        let key = (self.title.borrow().clone(), size, dpi);
        let mut cache = self.text.borrow_mut();
        if cache.as_ref().map(|(at, _)| at) != Some(&key) {
            let mask = title_mask(&key.0, size, dpi);
            *cache = Some((key, mask));
        }
        cache.as_ref().and_then(|(_, mask)| mask.clone())
    }

    unsafe fn apply_tone(&self, hwnd: HWND) {
        let dark: i32 = i32::from(self.shown() == CaptionTone::LightGlyphs);
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            &dark as *const i32 as *const std::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
    }

    /// Reports the title bar's band (its height and its height while the app draws its own
    /// title bar, and how far the icon's cell and the buttons reach in) when it differs from the
    /// one last reported.
    ///
    /// # Safety
    ///
    /// `hwnd` is this window, a live window of the calling thread.
    pub unsafe fn report_height(&self, hwnd: HWND, report: &dyn Fn(FromHost)) {
        if self.is_the_apps() {
            return self.report_none(report);
        }
        let dpi = GetDpiForWindow(hwnd).max(96);
        let height = title_bar_height(self.style, self.ex_style, dpi);
        self.report_band(
            window_band(height, dpi, self.forced.get(), self.looks.window.model),
            report,
        );
    }

    /// Reports `band` when it differs from the one last reported.
    fn report_band(&self, band: CaptionBand, report: &dyn Fn(FromHost)) {
        if self.reported.replace(band) != band {
            report(FromHost::Caption {
                task_id: self.task_id,
                band,
            });
        }
    }

    /// Reports that the window has no title bar (it fills the monitor), so the task has no top
    /// inset. The band is reported again when the title bar comes back
    /// ([`Self::report_height`]), even at the height it had before: the task's inset was 0 in
    /// between, and an app that reads its inset once kept its toolbar under the caption.
    pub fn report_none(&self, report: &dyn Fn(FromHost)) {
        self.report_band(CaptionBand::default(), report);
    }

    /// Draws the title bar as it is now, unless that is what was drawn last.
    ///
    /// # Safety
    ///
    /// `hwnd` is this window, a live window of the calling thread.
    pub unsafe fn paint(&self, hwnd: HWND, presenter: Option<&WindowPresenter>) {
        let Some(presenter) = presenter.filter(|_| !self.is_the_apps()) else {
            return;
        };
        let layout = self.layout(hwnd);
        let dpi = GetDpiForWindow(hwnd).max(96);
        let state = CaptionState {
            hovered: self.hovered.get(),
            pressed: self.pressed.get(),
            maximized: IsZoomed(hwnd) != 0 || self.full_screen.get(),
            active: self.active.get(),
        };
        let palette = palette(self.shown());
        // The colour the band shows for the app: its own top colour, or the theme's opaque
        // band (high contrast). A grown window fills around its last frame with it while the
        // app's own colour is not known yet.
        let opaque_rest = (palette.rest >> 24 != 0).then_some(palette.rest);
        presenter.set_title_bar_colour(self.fill().or(opaque_rest));
        // A full screen window that hides its title bar draws nothing until it comes out.
        if !self.on_screen.get() {
            return;
        }
        // How the icon is drawn follows the band, which may have changed under it. A band
        // without the icon's cell draws no icon, so none is read for it.
        let look = if layout.icon_cell {
            self.choose_icon_look(layout.icon, &palette)
        } else {
            None
        };
        // The app's key map shows its cells left of the buttons while the band has room.
        // An app that draws its own title bar has the band, and no cells go over it.
        let key_map = if self.app_drawn.get() {
            None
        } else {
            let look =
                crate::key_map_hud::TitleBarLook::of(self.shown(), self.active.get(), self.fill());
            super::key_mapping::caption_cells(hwnd as isize, &layout, dpi, &look)
        };
        let now = Some((
            layout,
            state,
            palette,
            dpi,
            self.title.borrow().clone(),
            self.fill(),
            self.app_drawn.get(),
            self.back_button(),
            look,
            key_map.as_ref().map(|(shown, _, _)| shown.clone()),
        ));
        if *self.drawn.borrow() == now {
            return;
        }
        let title = layout
            .title_rect()
            .and_then(|(_, _, width, height)| self.title_pixels((width, height), dpi));
        let cache = self.icon.borrow();
        let icon = cache
            .as_ref()
            .and_then(|read| read.icon.as_ref())
            .zip(look)
            .map(|(icon, look)| icon.pixels(look));
        let content = TitleBarContent {
            fill: self.fill(),
            icon,
            title: title.as_deref(),
            app_drawn: self.app_drawn.get(),
            back: self.back_button(),
        };
        // The buttons go in a slot of their own, as wide as they are at the highest scale of
        // the monitors, so the window moves them with its content in a resize and they stay at
        // its right edge when it moves to a monitor of another scale. They are drawn with
        // Maximize and with Restore in the middle, and the window shows the one its state calls
        // for from the commit that takes a maximise or a restore.
        let highest = match self.highest_dpi.get() {
            Some(highest) => highest,
            None => {
                let highest = crate::window_monitors::desktop_monitors()
                    .iter()
                    .map(|monitor| monitor.dpi)
                    .max()
                    .unwrap_or(dpi);
                self.highest_dpi.set(Some(highest));
                highest
            }
        };
        let slot = buttons_slot(&layout, highest.max(dpi), self.slot.get());
        self.slot.set(slot);
        let mut image = paint_caption_image(&layout, dpi, &palette, &state, &content, slot);
        if let Some((_, cover, cells)) = &key_map {
            let (width, height) = image.pieces.size();
            crate::key_map_hud::cells_onto_band(
                &mut image.pixels,
                width,
                image.pieces.band_start(),
                height,
                *cover,
                cells,
            );
        }
        if presenter
            .show_caption(image, layout.width, self.full_screen.get())
            .is_ok()
        {
            *self.drawn.borrow_mut() = now;
        }
    }

    /// Draws the title bar again even if nothing this window knows of changed, as after a
    /// change of theme or of the system's text settings.
    ///
    /// # Safety
    ///
    /// `hwnd` is this window, a live window of the calling thread.
    pub unsafe fn repaint(&self, hwnd: HWND, presenter: Option<&WindowPresenter>) {
        self.drawn.replace(None);
        self.text.replace(None);
        self.icon.replace(None);
        // A change of the system's settings may have changed a monitor's scale.
        self.highest_dpi.set(None);
        self.paint(hwnd, presenter);
    }

    /// The window became the active one, or stopped being it.
    ///
    /// # Safety
    ///
    /// `hwnd` is this window, a live window of the calling thread.
    pub unsafe fn activated(&self, hwnd: HWND, active: bool, presenter: Option<&WindowPresenter>) {
        self.active.set(active);
        self.paint(hwnd, presenter);
    }

    /// Has Windows say when the pointer leaves the part of the window it knows as the title
    /// bar, after `message` found it there.
    ///
    /// # Safety
    ///
    /// `hwnd` is this window, a live window of the calling thread.
    pub unsafe fn follow_leave(&self, hwnd: HWND, message: u32) {
        if message == WM_NCMOUSELEAVE {
            self.tracking.set(false);
        } else if message == WM_NCMOUSEMOVE && !self.tracking.get() {
            let mut track = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE | TME_NONCLIENT,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            if TrackMouseEvent(&mut track) != 0 {
                self.tracking.set(true);
            }
        }
    }

    fn hover(&self, button: Option<CaptionButton>) -> bool {
        self.hovered.replace(button) != button
    }

    /// Handles the window's non-client messages: its frame, its hit test and its buttons.
    /// `None` leaves the message to the window's other handlers.
    ///
    /// # Safety
    ///
    /// `hwnd` is this window, a live window of the calling thread, and `wparam` and
    /// `lparam` are what Windows sent with `message`.
    pub unsafe fn handle(
        &self,
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        presenter: Option<&WindowPresenter>,
    ) -> Option<LRESULT> {
        match message {
            WM_NCCALCSIZE => {
                // The first rectangle is the window's; Windows makes it the client area. Its
                // top is put back, so the client area reaches the window's top edge, except
                // in a maximized window, whose top border is off the screen.
                let rect: *mut RECT = if wparam != 0 {
                    std::ptr::addr_of_mut!((*(lparam as *mut NCCALCSIZE_PARAMS)).rgrc[0])
                } else {
                    lparam as *mut RECT
                };
                let top = (*rect).top;
                let result = DefWindowProcW(hwnd, message, wparam, lparam);
                let dpi = GetDpiForWindow(hwnd).max(96);
                let maximized = IsZoomed(hwnd) != 0;
                (*rect).top = top + task_frame(self.style, self.ex_style, dpi, maximized).1;
                Some(result)
            }
            WM_NCHITTEST => {
                // The side and bottom borders are Windows' own; the client area holds the
                // title bar.
                let standard = DefWindowProcW(hwnd, message, wparam, lparam);
                if standard as u32 != HTCLIENT {
                    return Some(standard);
                }
                let mut point = POINT {
                    x: (lparam & 0xffff) as i16 as i32,
                    y: ((lparam >> 16) & 0xffff) as i16 as i32,
                };
                ScreenToClient(hwnd, &mut point);
                let layout = self.layout(hwnd);
                if let Some(own) = self.own_frame.get() {
                    let hit = own_frame_hit(&layout, own.maximize, point.x, point.y);
                    return Some(code_of(hit) as LRESULT);
                }
                let dpi = GetDpiForWindow(hwnd).max(96);
                if !self.app_drawn.get()
                    && super::key_mapping::caption_cell_at(
                        hwnd as isize,
                        &layout,
                        dpi,
                        point.x,
                        point.y,
                    )
                    .is_some()
                {
                    return Some(HT_KEY_MAP as LRESULT);
                }
                let interactive = self.interactive.borrow();
                let mode = self.mode(&interactive);
                Some(hit_code(&layout, point.x, point.y, &mode) as LRESULT)
            }
            WM_NCMOUSEMOVE => {
                self.follow_leave(hwnd, message);
                let button = button_of(wparam as u32);
                let on_back = wparam as u32 == HT_BACK;
                let back_changed = self.back_hovered.replace(on_back) != on_back;
                if self.hover(button) | back_changed {
                    self.paint(hwnd, presenter);
                }
                if move_goes_to_windows(wparam as u32) {
                    Some(DefWindowProcW(hwnd, message, wparam, lparam))
                } else {
                    Some(0)
                }
            }
            WM_NCMOUSELEAVE => {
                self.tracking.set(false);
                let changed = self.hover(None)
                    | self.pressed.replace(None).is_some()
                    | self.back_hovered.replace(false)
                    | self.back_pressed.replace(false);
                if changed {
                    self.paint(hwnd, presenter);
                }
                Some(DefWindowProcW(hwnd, message, wparam, lparam))
            }
            // The key map cells act on the release, as the buttons do.
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if wparam as u32 == HT_KEY_MAP => Some(0),
            WM_NCLBUTTONUP if wparam as u32 == HT_KEY_MAP => {
                let mut point = POINT {
                    x: (lparam & 0xffff) as i16 as i32,
                    y: ((lparam >> 16) & 0xffff) as i16 as i32,
                };
                ScreenToClient(hwnd, &mut point);
                let dpi = GetDpiForWindow(hwnd).max(96);
                if let Some(cell) = super::key_mapping::caption_cell_at(
                    hwnd as isize,
                    &self.layout(hwnd),
                    dpi,
                    point.x,
                    point.y,
                ) {
                    super::key_mapping::caption_click(hwnd as isize, cell);
                }
                Some(0)
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if wparam as u32 == HT_BACK => {
                self.press_back();
                self.paint(hwnd, presenter);
                Some(0)
            }
            WM_NCLBUTTONUP if wparam as u32 == HT_BACK => {
                self.release_back(GetMessageTime() as u32);
                self.paint(hwnd, presenter);
                Some(0)
            }
            // A double click on the title bar maximises or restores the window the way the
            // maximise button does, by the same posted command, rather than through the
            // default handling, whose first click has already run a move loop.
            WM_NCLBUTTONDBLCLK if wparam as u32 == HTCAPTION => {
                let command = match maximize_command(IsZoomed(hwnd) != 0) {
                    MaximizeCommand::Restore => SC_RESTORE,
                    MaximizeCommand::Maximize => SC_MAXIMIZE,
                };
                PostMessageW(hwnd, WM_SYSCOMMAND, command as WPARAM, 0);
                Some(0)
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK => match button_of(wparam as u32) {
                Some(button) => {
                    self.pressed.set(Some(button));
                    self.paint(hwnd, presenter);
                    Some(0)
                }
                None => None,
            },
            WM_NCLBUTTONUP => match button_of(wparam as u32) {
                Some(button) => {
                    let pressed = self.pressed.replace(None);
                    self.paint(hwnd, presenter);
                    if pressed == Some(button) {
                        let command = match button {
                            CaptionButton::Minimize => SC_MINIMIZE,
                            CaptionButton::Maximize => {
                                match maximize_command(IsZoomed(hwnd) != 0) {
                                    MaximizeCommand::Restore => SC_RESTORE,
                                    MaximizeCommand::Maximize => SC_MAXIMIZE,
                                }
                            }
                            CaptionButton::Close => SC_CLOSE,
                        };
                        // Posted, as a click on Windows' own button does, so the window
                        // finishes this message before it changes.
                        PostMessageW(hwnd, WM_SYSCOMMAND, command as WPARAM, 0);
                    }
                    Some(0)
                }
                None => {
                    if self.pressed.replace(None).is_some() | self.back_pressed.replace(false) {
                        self.paint(hwnd, presenter);
                    }
                    None
                }
            },
            WM_GETTITLEBARINFOEX => {
                // Windows fills in which buttons the window has; where they are is this
                // window's to say, as its client area holds the title bar.
                let result = DefWindowProcW(hwnd, message, wparam, lparam);
                let info = lparam as *mut TITLEBARINFOEX;
                if info.is_null()
                    || (*info).cbSize as usize != std::mem::size_of::<TITLEBARINFOEX>()
                {
                    return Some(result);
                }
                let mut origin = POINT { x: 0, y: 0 };
                ClientToScreen(hwnd, &mut origin);
                let (title, [minimize, maximize, close]) =
                    title_bar_rects(&self.layout(hwnd), origin.x, origin.y);
                (*info).rcTitleBar = title;
                // The order Windows gives them: the title bar, a reserved one, minimize,
                // maximize, help and close.
                (*info).rgrect[2] = minimize;
                (*info).rgrect[3] = maximize;
                (*info).rgrect[5] = close;
                // The window's own tree describes them; Windows' proxy leaves them out.
                withdraw_from_proxies(&mut (*info).rgstate);
                Some(result)
            }
            WM_NCACTIVATE => {
                // Windows would paint its caption; there is none. -1 keeps it from painting
                // the frame, which DWM draws. The window menu taking the foreground leaves the
                // title bar active, as Windows' own menu does.
                let active = wparam != 0 || self.menu_open.get();
                self.activated(hwnd, active, presenter);
                Some(DefWindowProcW(hwnd, message, WPARAM::from(active), -1))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_window::test_looks::LOOKS;
    use windows_sys::Win32::UI::WindowsAndMessaging::WS_OVERLAPPEDWINDOW;

    #[test]
    fn fr22_the_title_text_is_smooth_at_every_monitor_scale() {
        // The owner's monitors: 100%, 125% (120 dpi), 150% and 200% (192 dpi).
        for dpi in [96u32, 120, 144, 192] {
            let layout =
                CaptionLayout::new(1200, title_bar_height(WS_OVERLAPPEDWINDOW, 0, dpi), dpi, 0);
            let (_, _, width, height) = layout.title_rect().expect("a title box");
            // SAFETY: GDI and Direct2D calls on objects the function makes and frees.
            let mask = unsafe { title_mask("Settings Files Calendar", (width, height), dpi) }
                .expect("the name is drawn");
            // Laid out at the monitor's own pixels, one coverage byte each.
            assert_eq!(mask.len(), (width * height) as usize, "at {dpi} dpi");
            let inked = mask.iter().filter(|&&c| c != 0).count();
            let partial = mask.iter().filter(|&&c| c != 0 && c != 255).count();
            assert!(inked > 0, "nothing drawn at {dpi} dpi");
            // Antialiased edges, not the hard pixels of unsmoothed text.
            assert!(
                partial * 3 >= inked,
                "at {dpi} dpi only {partial} of {inked} inked pixels are partly covered"
            );
        }
    }

    #[test]
    fn fr22_a_hover_on_the_maximise_button_reaches_windows_for_snap_layouts() {
        assert!(move_goes_to_windows(HTMAXBUTTON), "the maximise button");
        assert!(move_goes_to_windows(HTCAPTION), "the band");
        assert!(!move_goes_to_windows(HTMINBUTTON), "the minimise button");
        assert!(!move_goes_to_windows(HTCLOSE), "the close button");
        assert!(!move_goes_to_windows(HT_BACK), "the back arrow");
        assert_eq!(
            code_of(CaptionHit::Button(CaptionButton::Maximize)),
            HTMAXBUTTON
        );
    }

    #[test]
    fn fr22_a_hit_and_its_code_name_the_same_part_of_the_window() {
        for button in CaptionButton::ALL {
            assert_eq!(button_of(code_of(CaptionHit::Button(button))), Some(button));
        }
        assert_eq!(code_of(CaptionHit::Caption), HTCAPTION);
        assert_eq!(code_of(CaptionHit::Client), HTCLIENT);
        assert_eq!(button_of(HTCAPTION), None);
    }

    #[test]
    fn fr22_the_caption_buttons_report_where_they_are_drawn() {
        // A 200% window whose client area starts at (100, 59) on the screen.
        let layout = CaptionLayout::new(800, 58, 192, 16);
        let (title, buttons) = title_bar_rects(&layout, 100, 59);
        assert_eq!(
            (title.left, title.top, title.right, title.bottom),
            (100, 59, 900, 117)
        );
        // Each button is as high as the band, not a pixel, and they end at the right edge,
        // close rightmost.
        let width = layout.button_width as i32;
        for (index, button) in buttons.iter().enumerate() {
            let left = 900 - (3 - index as i32) * width;
            assert_eq!(
                (button.left, button.top, button.right, button.bottom),
                (left, 59, left + width, 117),
                "button {index}"
            );
        }
    }

    #[test]
    fn fr18_windows_proxy_leaves_the_drawn_title_bar_to_the_windows_own_tree() {
        // What DefWindowProc fills in for a window with a caption: the title bar and its
        // buttons there, the help button and the reserved slot not.
        let mut states = [0, STATE_INVISIBLE, 0, 0, STATE_INVISIBLE, 0];
        withdraw_from_proxies(&mut states);
        for index in [0, 2, 3, 4, 5] {
            assert_ne!(states[index] & STATE_INVISIBLE, 0, "part {index}");
        }
        // Nothing else Windows said about them changes.
        let mut pressed = [0x8 /* STATE_SYSTEM_PRESSED */, 0, 0x8, 0, 0, 0];
        withdraw_from_proxies(&mut pressed);
        assert_eq!(pressed[0] & 0x8, 0x8);
        assert_eq!(pressed[1], 0, "the reserved slot");
    }

    #[test]
    fn fr22_the_icon_opens_the_system_menu() {
        for dpi in [96, 144, 192] {
            let layout = CaptionLayout::new(scaled(800, dpi), scaled(31, dpi), dpi, 0);
            let (left, top, side, _) = layout.icon_rect().unwrap();
            let middle = (left + side as i32 / 2, top + side as i32 / 2);
            let icon = TitleBarMode::default();
            assert_eq!(
                hit_code(&layout, middle.0, middle.1, &icon),
                HTSYSMENU,
                "at {dpi}"
            );
            // The name and the rest of the band still drag the window, and the buttons
            // keep their codes, the maximize one showing the snap layouts.
            let (title_left, _, _, _) = layout.title_rect().unwrap();
            assert_eq!(
                hit_code(&layout, title_left + 4, middle.1, &icon),
                HTCAPTION
            );
            let (max_left, _, width, _) = layout.button_rect(CaptionButton::Maximize);
            let over_max = max_left + width as i32 / 2;
            assert_eq!(hit_code(&layout, over_max, middle.1, &icon), HTMAXBUTTON);
            assert_eq!(
                hit_code(&layout, middle.0, layout.height as i32, &icon),
                HTCLIENT
            );
        }
    }

    #[test]
    fn fr22_the_icon_becomes_a_back_button_when_the_task_can_go_back() {
        let layout = CaptionLayout::new(800, 31, 96, 0);
        let (left, top, side, _) = layout.icon_rect().unwrap();
        let middle = (left + side as i32 / 2, top + side as i32 / 2);
        let back = TitleBarMode {
            back: true,
            ..TitleBarMode::default()
        };
        // The arrow is pressed by this window, never by Windows, and the system menu stays
        // on the rest of the band (right click, Alt+Space).
        assert_eq!(hit_code(&layout, middle.0, middle.1, &back), HT_BACK);
        assert_eq!(button_of(HT_BACK), None);
        let (title_left, _, _, _) = layout.title_rect().unwrap();
        assert_eq!(
            hit_code(&layout, title_left + 4, middle.1, &back),
            HTCAPTION
        );
        // A click sends the task Back, pressed then released.
        let [down, up] = back_keys(7, 1234);
        assert_eq!((down.task_id, down.key_code), (7, 4));
        assert_eq!(down.action, KeyAction::Down);
        assert_eq!(up.action, KeyAction::Up);
        assert_eq!((up.key_code, up.event_time_ms), (4, 1234));
        assert!(!down.canceled && !up.canceled);
    }

    #[test]
    fn fr22_the_back_arrow_sends_back_only_while_the_task_can_go_back() {
        let (input, guest) = std::sync::mpsc::channel();
        let caption = CaptionWindow::new(7, WS_OVERLAPPEDWINDOW, 0, 1, input, &LOOKS);
        let sent = || {
            let keys: Vec<InputEvent> = guest.try_iter().collect();
            keys.len()
        };
        let none = std::ptr::null_mut();
        // On the first screen the cell is the icon: a click there opens the window menu and
        // sends the guest nothing, even a release over the cell.
        caption.press_back();
        assert!(!caption.release_back(1000));
        assert_eq!(sent(), 0);
        // SAFETY: with no presenter the window is never drawn, so no window is needed.
        unsafe { caption.set_back(none, true, None) };
        caption.press_back();
        assert!(caption.release_back(2000));
        assert_eq!(sent(), 2, "Back pressed and released");
        // A second click before the guest has told the task's new state sends nothing: that
        // state is stale, and a Back on what may be the first screen by now closes the app.
        caption.press_back();
        assert!(!caption.release_back(2000 + BACK_SETTLE_MS - 1));
        assert_eq!(sent(), 0);
        // Told again (still past the first screen), the arrow works again at once.
        // SAFETY: as above.
        unsafe { caption.set_back(none, true, None) };
        caption.press_back();
        assert!(caption.release_back(2100));
        assert_eq!(sent(), 2);
        // A state that never comes (the task stayed past its first screen) holds it no
        // longer than the settle time.
        caption.press_back();
        assert!(caption.release_back(2100 + BACK_SETTLE_MS));
        assert_eq!(sent(), 2);
        // Back on the first screen: the cell is the icon again and sends nothing.
        // SAFETY: as above.
        unsafe { caption.set_back(none, false, None) };
        caption.press_back();
        assert!(!caption.release_back(9000));
        assert_eq!(sent(), 0);
        // A release with no press on the arrow (the press began elsewhere) sends nothing.
        // SAFETY: as above.
        unsafe { caption.set_back(none, true, None) };
        assert!(!caption.release_back(9500));
        assert_eq!(sent(), 0);
    }

    #[test]
    fn fr22_the_title_bar_band_is_reported_again_when_full_screen_ends() {
        let (input, _guest) = std::sync::mpsc::channel();
        let caption = CaptionWindow::new(7, WS_OVERLAPPEDWINDOW, 0, 1, input, &LOOKS);
        let reports = std::cell::RefCell::new(Vec::new());
        let report = |message: FromHost| reports.borrow_mut().push(message);
        let band = CaptionBand {
            height: 58,
            start_width: 70,
            end_width: 276,
            app_drawn_height: 69,
        };
        caption.report_band(band, &report);
        // The same band again says nothing new.
        caption.report_band(band, &report);
        // Full screen takes the title bar away, and the task's inset with it.
        caption.report_none(&report);
        // Back in a window the band is reported again, though it is the one it had before:
        // the task was at 0 in between.
        caption.report_band(band, &report);
        let reported: Vec<CaptionBand> = reports
            .borrow()
            .iter()
            .map(|message| match message {
                FromHost::Caption { task_id: 7, band } => *band,
                other => panic!("unexpected report {other:?}"),
            })
            .collect();
        assert_eq!(reported, vec![band, CaptionBand::default(), band]);
    }

    #[test]
    fn fr22_an_app_drawn_title_bar_gives_the_app_its_controls_and_keeps_the_rest() {
        let layout = CaptionLayout::new(800, 31, 96, 8);
        let tabs = [Bounds {
            left: 48,
            top: 0,
            right: 500,
            bottom: 31,
        }];
        let app_drawn = TitleBarMode {
            app_drawn: true,
            interactive: &tabs,
            back: false,
        };
        assert_eq!(hit_code(&layout, 100, 20, &app_drawn), HTCLIENT, "a tab");
        assert_eq!(
            hit_code(&layout, 600, 20, &app_drawn),
            HTCAPTION,
            "between the tabs"
        );
        assert_eq!(hit_code(&layout, 708, 20, &app_drawn), HTMAXBUTTON);
        assert_eq!(hit_code(&layout, 20, 20, &app_drawn), HTSYSMENU);
        assert_eq!(
            hit_code(&layout, 100, 3, &app_drawn),
            HTTOP,
            "the top edge first"
        );
        let withdrawn = TitleBarMode {
            interactive: &tabs,
            ..TitleBarMode::default()
        };
        assert_eq!(hit_code(&layout, 100, 20, &withdrawn), HTCAPTION);
    }

    #[test]
    fn fr22_a_point_where_a_forced_windows_icon_would_be_goes_to_the_app_or_drags() {
        // Firefox at 200%: its first tab starts at the window's left edge, under where the icon
        // of an app drawing its own title bar is.
        let dpi = 192;
        let caption = title_bar_height(WS_OVERLAPPEDWINDOW, 0, dpi);
        let standard = CaptionLayout::new(1600, caption, dpi, 0);
        let (left, top, side, _) = standard
            .for_app(
                AppTitleBar {
                    app_drawn: true,
                    forced: false,
                },
                dpi,
                &crate::compositor::display_model::TRACED,
            )
            .icon_rect()
            .unwrap();
        let icon = (left + side as i32 / 2, top + side as i32 / 2);
        let forced = standard.for_app(
            AppTitleBar {
                app_drawn: true,
                forced: true,
            },
            dpi,
            &crate::compositor::display_model::TRACED,
        );
        let first_tab = [Bounds {
            left: 20,
            top: 14,
            right: 471,
            bottom: forced.height as i32,
        }];
        let tabs = TitleBarMode {
            app_drawn: true,
            interactive: &first_tab,
            back: false,
        };
        assert_eq!(
            hit_code(&forced, icon.0, icon.1, &tabs),
            HTCLIENT,
            "the tab"
        );
        assert_eq!(hit_code(&forced, 8, icon.1, &tabs), HTCAPTION, "left of it");
        // Even while the task could go back, there is no arrow to press.
        let back = TitleBarMode { back: true, ..tabs };
        assert_eq!(hit_code(&forced, icon.0, icon.1, &back), HTCLIENT);
        let no_tab = TitleBarMode {
            app_drawn: true,
            interactive: &[],
            back: true,
        };
        assert_eq!(hit_code(&forced, icon.0, icon.1, &no_tab), HTCAPTION);
    }

    #[test]
    fn fr22_a_forced_window_tells_the_guest_no_icon_cell() {
        let (input, _guest) = std::sync::mpsc::channel();
        let caption = CaptionWindow::new(7, WS_OVERLAPPEDWINDOW, 0, 1, input, &LOOKS);
        let reports = std::cell::RefCell::new(Vec::new());
        let report = |message: FromHost| reports.borrow_mut().push(message);
        let none = std::ptr::null_mut();
        // SAFETY: with no presenter the window is never drawn, and a null window reads as
        // 100%, so no window is needed.
        unsafe {
            caption.report_height(none, &report);
            // The task is told it draws its own title bar with the contract forced: the band is
            // told again, without the icon's cell, at the same heights.
            caption.set_mode(none, true, Vec::new(), false, true, None, &report);
            // Told the same again, it says nothing new.
            caption.set_mode(none, true, Vec::new(), false, true, None, &report);
        }
        let reported: Vec<CaptionBand> = reports
            .borrow()
            .iter()
            .map(|message| match message {
                FromHost::Caption { task_id: 7, band } => *band,
                other => panic!("unexpected report {other:?}"),
            })
            .collect();
        let height = title_bar_height(WS_OVERLAPPEDWINDOW, 0, 96);
        assert_eq!(
            reported,
            vec![
                window_band(height, 96, false, &crate::compositor::display_model::TRACED),
                window_band(height, 96, true, &crate::compositor::display_model::TRACED)
            ]
        );
        assert!(reported[0].start_width > 0);
        assert_eq!(reported[1].start_width, 0);
        assert_eq!(reported[1].end_width, reported[0].end_width);
        assert_eq!(reported[1].app_drawn_height, reported[0].app_drawn_height);
        // SAFETY: as above.
        assert!(unsafe { caption.layout(none) }.icon_cell().is_none());
    }

    /// Whether the GPU's driver is in the process shows only on a computer with one, where
    /// `examples/device_memory.rs` measures it, with how little the pictures differ.
    #[test]
    fn nfr1_the_apps_name_is_drawn_without_a_direct3d_device() {
        use windows::Win32::Graphics::Direct2D::D2D1_RENDER_TARGET_TYPE_SOFTWARE;
        assert_eq!(TITLE_DRAWN_BY, D2D1_RENDER_TARGET_TYPE_SOFTWARE);
    }

    #[test]
    fn fr22_the_apps_name_is_drawn_and_cut_before_its_box_ends() {
        // SAFETY: GDI calls on objects the function makes and releases itself.
        unsafe {
            let short = title_mask("Clock", (300, 31), 96).unwrap();
            assert_eq!(short.len(), 300 * 31);
            let inked = |mask: &[u8], from: usize, to: usize| {
                (0..31).any(|y| (from..to).any(|x| mask[y * 300 + x] > 16))
            };
            assert!(inked(&short, 0, 60), "the name starts at the left");
            assert!(!inked(&short, 100, 300), "a short name ends early");
            // Nothing above or below the line, which is centred in the band.
            assert!((0..300).all(|x| short[x] == 0 && short[30 * 300 + x] == 0));
            let long = "A name far too long to fit in the room the title bar leaves for it";
            let cut = title_mask(long, (300, 31), 96).unwrap();
            assert!(
                inked(&cut, 250, 300),
                "the ellipsis reaches the end of the box"
            );
            assert!(title_mask("", (300, 31), 96).is_none());
        }
    }

    #[test]
    fn fr22_the_title_bar_is_as_high_as_a_standard_windows_caption_at_every_scale() {
        for dpi in [96, 144, 192] {
            let height = title_bar_height(WS_OVERLAPPEDWINDOW, 0, dpi);
            let (_, top, _, bottom) = standard_frame(WS_OVERLAPPEDWINDOW, 0, dpi);
            assert_eq!(height as i32, top);
            // A caption is taller than a border, and grows with the scale.
            assert!(top > bottom, "at {dpi}: caption {top}, border {bottom}");
            assert!(
                height >= 20 * dpi / 96,
                "at {dpi} the title bar is {height} pixels"
            );
            let (_, task_top, _, task_bottom) = task_frame(WS_OVERLAPPEDWINDOW, 0, dpi, false);
            assert_eq!((task_top, task_bottom), (0, bottom));
            assert_eq!(task_frame(WS_OVERLAPPEDWINDOW, 0, dpi, true).1, bottom);
        }
    }
}
