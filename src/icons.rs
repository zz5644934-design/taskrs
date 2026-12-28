use std::sync::Arc;

use windows::Win32::Graphics::Direct2D::Common::{D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{D2D1_BITMAP_PROPERTIES, ID2D1Bitmap, ID2D1HwndRenderTarget};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Shell::ExtractIconExW;
use windows::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DestroyIcon, DrawIconEx, HICON, IDI_APPLICATION, LoadIconW};
use windows::core::PCWSTR;

/// Premultiplied BGRA pixels, produced off the UI thread.
pub struct Icon {
    size: u32,
    pixels: Vec<u32>,
}

fn handle(path: &str) -> Option<HICON> {
    if path.is_empty() {
        return None;
    }
    let file: Vec<u16> = path.encode_utf16().chain([0]).collect();
    let mut icon = HICON::default();
    let count = unsafe { ExtractIconExW(PCWSTR(file.as_ptr()), 0, None, Some(&mut icon), 1) };
    (count > 0 && !icon.is_invalid()).then_some(icon)
}

pub fn taskmgr_path() -> String {
    let root = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    format!("{root}\\System32\\Taskmgr.exe")
}

/// The icon of the installed Task Manager, read from the system at run time.
pub fn system_window_icon() -> HICON {
    handle(&taskmgr_path()).unwrap_or_default()
}

/// Icon of a file, or the generic application icon.
pub fn extract(path: &str, size: i32) -> Option<Arc<Icon>> {
    let own = handle(path);
    let icon = match own {
        Some(icon) => icon,
        None => unsafe { LoadIconW(None, IDI_APPLICATION).ok()? },
    };
    let result = rasterize(icon, size);
    if let Some(icon) = own {
        unsafe {
            let _ = DestroyIcon(icon);
        }
    }
    result.map(Arc::new)
}

fn rasterize(icon: HICON, size: i32) -> Option<Icon> {
    unsafe {
        let dc = CreateCompatibleDC(None);
        let header = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size,
                biHeight: -size,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let section = CreateDIBSection(Some(dc), &header, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let previous = SelectObject(dc, section.into());
        let drawn = DrawIconEx(dc, 0, 0, icon, size, size, 0, None, DI_NORMAL).is_ok();
        let _ = GdiFlush();
        let mut pixels = std::slice::from_raw_parts(bits as *const u32, (size * size) as usize).to_vec();
        // Icons without an alpha channel come out fully transparent.
        if pixels.iter().all(|p| p >> 24 == 0) {
            pixels.iter_mut().filter(|p| **p != 0).for_each(|p| *p |= 0xFF00_0000);
        }
        SelectObject(dc, previous);
        let _ = DeleteObject(section.into());
        let _ = DeleteDC(dc);
        drawn.then_some(Icon { size: size as u32, pixels })
    }
}

impl Icon {
    pub fn bitmap(&self, target: &ID2D1HwndRenderTarget) -> Option<ID2D1Bitmap> {
        let properties = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let extent = D2D_SIZE_U { width: self.size, height: self.size };
        unsafe { target.CreateBitmap(extent, Some(self.pixels.as_ptr() as _), self.size * 4, &properties).ok() }
    }
}
