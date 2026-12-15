//! Window callbacks may nest inside COM, DefWindowProc and IMM calls. Copy
//! transient message data here and drain it in order without aliasing App.
use crate::{app, ime, input};
use gui_platform::{DpiScale, SizeU, WindowId};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
};
use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::ValidateRect,
    System::LibraryLoader::GetModuleHandleW,
    UI::{HiDpi::*, WindowsAndMessaging::*},
};
use windows_core::{Error, HSTRING, Result, w};

pub const WM_APP_REDRAW: u32 = WM_APP + 1;
/// The D3D11 worker thread finished creating the device.
pub const WM_APP_GPU_READY: u32 = WM_APP + 2;
/// The Resident Host's pipe server queued a client request.
pub const WM_APP_DAEMON_WAKE: u32 = WM_APP + 3;
/// The background worker finished creating the hardware D3D11 device that
/// replaces the WARP bootstrap device (`--gpu auto`).
pub const WM_APP_GPU_PROMOTE: u32 = WM_APP + 4;
const RESIZE_TIMER: usize = 1;

pub enum Event {
    Size,
    Move,
    Paint,
    Dpi(DpiScale),
    Close,
    Focus,
    Blur(HWND),
    Char(u16, u16),
    Mouse(input::MouseEvent),
    ImeStart,
    ImeUpdate(ime::ImeCompositionResult, u64),
    ImeEnd,
}
type Target = (WindowId, u64, u64);
thread_local! {
    static EVENTS:RefCell<VecDeque<(HWND,Event)>>=const{RefCell::new(VecDeque::new())};
    static TARGETS:RefCell<HashMap<isize,Target>>=RefCell::default();
    static DEFAULT_TARGETS:RefCell<HashMap<isize,Target>>=RefCell::default();
}
pub fn next_event() -> Option<(HWND, Event)> {
    EVENTS.with_borrow_mut(VecDeque::pop_front)
}
/// The oldest event for a window `owns` accepts, leaving the rest queued in
/// order (the Resident Host runs several sessions on one thread).
pub fn next_event_where(mut owns: impl FnMut(HWND) -> bool) -> Option<(HWND, Event)> {
    EVENTS.with_borrow_mut(|q| {
        let index = q.iter().position(|(hwnd, _)| owns(*hwnd))?;
        q.remove(index)
    })
}
fn push(hwnd: HWND, event: Event) {
    EVENTS.with_borrow_mut(|q| q.push_back((hwnd, event)));
}
pub fn set_target(hwnd: HWND, target: Option<Target>) {
    TARGETS.with_borrow_mut(|map| {
        if let Some(t) = target {
            map.insert(hwnd.0 as isize, t);
        } else {
            map.remove(&(hwnd.0 as isize));
        }
    });
}
pub fn set_default_target(hwnd: HWND, target: Option<Target>) {
    DEFAULT_TARGETS.with_borrow_mut(|map| {
        if let Some(t) = target {
            map.insert(hwnd.0 as isize, t);
        } else {
            map.remove(&(hwnd.0 as isize));
        }
    });
}

pub fn register() -> Result<()> {
    unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: GetModuleHandleW(None)?.into(),
            hCursor: LoadCursorW(None, IDC_IBEAM)?,
            lpszClassName: w!("VimaWindow"),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            let error = Error::from_thread();
            if error.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
                return Err(error);
            }
        }
        Ok(())
    }
}
pub fn create(title: &str, size: SizeU, dpi: DpiScale) -> Result<HWND> {
    unsafe {
        let mut r = RECT {
            right: size.width.max(1) as i32,
            bottom: size.height.max(1) as i32,
            ..Default::default()
        };
        AdjustWindowRectExForDpi(
            &mut r,
            WS_OVERLAPPEDWINDOW,
            false,
            WS_EX_NOREDIRECTIONBITMAP,
            dpi.dpi,
        )?;
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            w!("VimaWindow"),
            &HSTRING::from(title),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            r.right - r.left,
            r.bottom - r.top,
            None,
            None,
            Some(GetModuleHandleW(None)?.into()),
            None,
        )?;
        let _ = ShowWindow(hwnd, SW_SHOW);
        Ok(hwnd)
    }
}
/// A hidden message-only window: the Resident Host's wake target while no
/// session window exists.
pub fn create_message_only() -> Result<HWND> {
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("VimaWindow"),
            w!("vima host"),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(GetModuleHandleW(None)?.into()),
            None,
        )
    }
}
pub fn client(hwnd: HWND) -> Result<SizeU> {
    let mut r = RECT::default();
    unsafe {
        GetClientRect(hwnd, &mut r)?;
    }
    Ok(SizeU {
        width: r.right.max(0) as u32,
        height: r.bottom.max(0) as u32,
    })
}
pub fn dpi(hwnd: HWND) -> DpiScale {
    DpiScale::from_dpi(unsafe { GetDpiForWindow(hwnd) })
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let _ = ValidateRect(Some(hwnd), None);
                push(hwnd, Event::Paint);
            }
            WM_APP_REDRAW | WM_APP_GPU_READY | WM_APP_DAEMON_WAKE | WM_APP_GPU_PROMOTE => {}
            WM_SIZE => push(hwnd, Event::Size),
            WM_MOVE => push(hwnd, Event::Move),
            WM_DPICHANGED => {
                let r = *(l.0 as *const RECT);
                push(hwnd, Event::Dpi(DpiScale::from_dpi(w.0 as u16 as u32)));
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            WM_ENTERSIZEMOVE => {
                SetTimer(Some(hwnd), RESIZE_TIMER, 16, None);
            }
            WM_TIMER if w.0 == RESIZE_TIMER => app::modal_tick(hwnd),
            WM_EXITSIZEMOVE => {
                let _ = KillTimer(Some(hwnd), RESIZE_TIMER);
                push(hwnd, Event::Size);
                app::modal_tick(hwnd);
            }
            WM_CLOSE => push(hwnd, Event::Close),
            WM_SETCURSOR if (l.0 & 0xffff) as u32 == HTCLIENT && app::browser_cursor(hwnd) => {
                return LRESULT(1);
            }
            WM_NCDESTROY => {
                set_target(hwnd, None);
                set_default_target(hwnd, None);
                return DefWindowProcW(hwnd, msg, w, l);
            }
            WM_SETFOCUS => push(hwnd, Event::Focus),
            WM_KILLFOCUS => push(hwnd, Event::Blur(HWND(w.0 as _))),
            WM_IME_SETCONTEXT => return ime::handle_ime_setcontext(hwnd, w, l),
            WM_IME_STARTCOMPOSITION => {
                push(hwnd, Event::ImeStart);
                app::drain_input();
            }
            WM_IME_COMPOSITION => {
                // Query the context before returning, even for synchronous CPS_COMPLETE
                // or direct GCS_RESULTSTR commits sent without WM_IME_STARTCOMPOSITION.
                let target = TARGETS
                    .with_borrow(|m| m.get(&(hwnd.0 as isize)).copied())
                    .or_else(|| {
                        DEFAULT_TARGETS.with_borrow(|m| m.get(&(hwnd.0 as isize)).copied())
                    });
                if let Some((id, grid, generation)) = target {
                    let result = ime::handle_ime_composition(hwnd, l, id, grid, generation);
                    push(hwnd, Event::ImeUpdate(result, generation));
                }
            }
            WM_IME_ENDCOMPOSITION => push(hwnd, Event::ImeEnd),
            WM_IME_CHAR | WM_SYSCHAR => {} // GCS_RESULTSTR / handled system chords are authoritative
            WM_CHAR => push(hwnd, Event::Char(w.0 as u16, (l.0 as u16).max(1))),
            WM_POINTERDOWN | WM_POINTERUP | WM_POINTERUPDATE | WM_POINTERWHEEL
            | WM_POINTERHWHEEL => {
                if !app::pointer(hwnd, msg, w, l) {
                    return DefWindowProcW(hwnd, msg, w, l);
                }
            }
            WM_MOUSEFIRST..=WM_MOUSELAST => {
                if let Some(mouse) = input::mouse(hwnd, msg, w, l) {
                    push(hwnd, Event::Mouse(mouse));
                } else {
                    return DefWindowProcW(hwnd, msg, w, l);
                }
            }
            _ => return DefWindowProcW(hwnd, msg, w, l),
        }
        LRESULT(0)
    }
}
