//! Windows taskbar operations. All entry points must run on the window's UI thread.

use std::{cell::Cell, panic::AssertUnwindSafe, rc::Rc};
use windows::{
    core::{w, Error, Result, PCWSTR},
    Win32::{
        Foundation::{E_FAIL, E_INVALIDARG, HWND, LPARAM, LRESULT, WPARAM},
        Graphics::Gdi::{
            CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
            DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
        },
        System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
        UI::{
            HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi},
            Shell::{
                DefSubclassProc, GetWindowSubclass, ITaskbarList3, RemoveWindowSubclass,
                SetWindowSubclass, TaskbarList,
            },
            WindowsAndMessaging::{
                CreateIconIndirect, DestroyIcon, RegisterWindowMessageW, HICON, ICONINFO,
                SM_CXSMICON, WM_DPICHANGED, WM_NCDESTROY, WM_SHOWWINDOW,
            },
        },
    },
};

struct Hook {
    message: u32,
    refresh: Rc<dyn Fn(TaskbarEvent)>,
    alive: Rc<Cell<bool>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TaskbarEvent {
    ButtonCreated,
    DpiChanged,
    VisibilityChanged,
}

struct Bitmap(HBITMAP);

impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(self.0 .0));
        }
    }
}

struct Icon(HICON);

impl Drop for Icon {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyIcon(self.0);
        }
    }
}

fn hwnd(window: &tauri::WebviewWindow) -> Result<HWND> {
    window
        .hwnd()
        .map(|hwnd| HWND(hwnd.0 as _))
        .map_err(|_| Error::new(E_FAIL, "Unable to obtain window handle"))
}

/// Install before first show. The callback must only enqueue genuinely deferred work;
/// `run_on_main_thread` alone may run inline and must not invoke COM from this callback.
pub(super) fn install(
    window: &tauri::WebviewWindow,
    request_refresh: impl Fn(TaskbarEvent) + 'static,
) -> Result<()> {
    let hwnd = hwnd(window)?;
    unsafe {
        let message = RegisterWindowMessageW(w!("TaskbarButtonCreated"));
        if message == 0 {
            return Err(Error::from_thread());
        }
        // One hook per window; replacing a subclass would orphan its owned state.
        if GetWindowSubclass(hwnd, Some(subclass), 0, None).as_bool() {
            return Err(Error::new(E_FAIL, "Taskbar hook already installed"));
        }
        let state = Box::new(Hook {
            message,
            refresh: Rc::new(request_refresh),
            alive: Rc::new(Cell::new(true)),
        });
        let state = Box::into_raw(state);
        if !SetWindowSubclass(hwnd, Some(subclass), 0, state as usize).as_bool() {
            drop(Box::from_raw(state));
            return Err(Error::new(E_FAIL, "Unable to install taskbar hook"));
        }
    }
    Ok(())
}

unsafe extern "system" fn subclass(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let state = &*(data as *const Hook);
    if message == WM_NCDESTROY {
        state.alive.set(false);
        if RemoveWindowSubclass(hwnd, Some(subclass), id).as_bool() {
            drop(Box::from_raw(data as *mut Hook));
        }
        return DefSubclassProc(hwnd, message, wparam, lparam);
    }
    let event = if message == state.message {
        Some(TaskbarEvent::ButtonCreated)
    } else if message == WM_DPICHANGED {
        Some(TaskbarEvent::DpiChanged)
    } else if message == WM_SHOWWINDOW {
        Some(TaskbarEvent::VisibilityChanged)
    } else {
        None
    };
    if let Some(event) = event {
        // Forwarding can destroy the window. Retain only independent owned state.
        let refresh = Rc::clone(&state.refresh);
        let alive = Rc::clone(&state.alive);
        let result = DefSubclassProc(hwnd, message, wparam, lparam);
        if alive.get() {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| refresh(event)));
        }
        return result;
    }
    DefSubclassProc(hwnd, message, wparam, lparam)
}

pub(super) fn icon_size(window: &tauri::WebviewWindow) -> Result<u32> {
    let hwnd = hwnd(window)?;
    let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForWindow(hwnd)) };
    u32::try_from(size)
        .ok()
        .filter(|size| *size > 0)
        .ok_or_else(|| Error::new(E_FAIL, "Unable to obtain taskbar icon size"))
}

fn premultiplied_bgra(rgba: &[u8], size: u32) -> Option<Vec<u8>> {
    let size = usize::try_from(size).ok()?;
    let length = size.checked_mul(size)?.checked_mul(4)?;
    if size == 0 || size > 1024 || rgba.len() != length {
        return None;
    }
    let mut output = Vec::with_capacity(length);
    for pixel in rgba.chunks_exact(4) {
        let alpha = u16::from(pixel[3]);
        let premultiply = |channel: u8| ((u16::from(channel) * alpha + 127) / 255) as u8;
        output.extend_from_slice(&[
            premultiply(pixel[2]),
            premultiply(pixel[1]),
            premultiply(pixel[0]),
            pixel[3],
        ]);
    }
    Some(output)
}

fn and_mask(rgba: &[u8], size: usize) -> Vec<u8> {
    let stride = ((size + 15) / 16) * 2;
    let mut mask = vec![0; stride * size];
    for y in 0..size {
        for x in 0..size {
            if rgba[(y * size + x) * 4 + 3] == 0 {
                mask[y * stride + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    mask
}

fn make_icon(rgba: &[u8], size: u32) -> Result<Icon> {
    let pixels = premultiplied_bgra(rgba, size)
        .ok_or_else(|| Error::new(E_INVALIDARG, "Invalid taskbar icon pixels"))?;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size as i32,
            biHeight: -(size as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let mut bits = std::ptr::null_mut();
        let color = Bitmap(CreateDIBSection(
            None,
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        )?);
        if bits.is_null() {
            return Err(Error::new(E_FAIL, "Unable to access taskbar icon pixels"));
        }
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u8>(), pixels.len());
        // CreateBitmap takes top-down, word-aligned monochrome rows.
        let mask_bits = and_mask(rgba, size as usize);
        let mask = Bitmap(CreateBitmap(
            size as i32,
            size as i32,
            1,
            1,
            Some(mask_bits.as_ptr().cast()),
        ));
        if mask.0.is_invalid() {
            return Err(Error::new(E_FAIL, "Unable to create taskbar icon mask"));
        }
        let icon = CreateIconIndirect(&ICONINFO {
            fIcon: true.into(),
            hbmMask: mask.0,
            hbmColor: color.0,
            ..Default::default()
        })?;
        Ok(Icon(icon))
    }
}

pub(super) fn apply(
    window: &tauri::WebviewWindow,
    overlay: Option<(&[u8], u32, &str)>,
) -> Result<()> {
    let (icon, description) = match overlay {
        Some((rgba, size, text)) => {
            if text.contains('\0') {
                return Err(Error::new(E_INVALIDARG, "Invalid taskbar description"));
            }
            (
                Some(make_icon(rgba, size)?),
                text.encode_utf16().chain(Some(0)).collect::<Vec<_>>(),
            )
        }
        None => (None, vec![0]),
    };
    unsafe {
        let taskbar: ITaskbarList3 = CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)?;
        taskbar.HrInit()?;
        let hwnd = hwnd(window)?;
        taskbar.SetOverlayIcon(
            hwnd,
            icon.as_ref().map_or(HICON::default(), |icon| icon.0),
            PCWSTR(description.as_ptr()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{and_mask, premultiplied_bgra};

    #[test]
    fn mask_is_top_down_word_aligned_and_msb_first() {
        let size = 17usize;
        let mut rgba = vec![255; size * size * 4];
        for (x, y) in [(0, 0), (8, 0), (16, 0), (1, 16)] {
            rgba[(y * size + x) * 4 + 3] = 0;
        }
        rgba[(16 * size + 2) * 4 + 3] = 1;
        let mask = and_mask(&rgba, size);
        assert_eq!(&mask[..4], &[0x80, 0x80, 0x80, 0]);
        assert_eq!(&mask[64..68], &[0x40, 0, 0, 0]);
        assert!(mask[4..64].iter().all(|byte| *byte == 0));
    }

    #[test]
    fn converts_rgba_to_premultiplied_bgra() {
        assert_eq!(
            premultiplied_bgra(&[200, 100, 50, 128], 1),
            Some(vec![25, 50, 100, 128])
        );
    }

    #[test]
    fn rejects_invalid_dimensions_and_pixel_lengths() {
        assert_eq!(premultiplied_bgra(&[], 0), None);
        assert_eq!(premultiplied_bgra(&[0; 3], 1), None);
        assert_eq!(premultiplied_bgra(&[], u32::MAX), None);
    }
}
