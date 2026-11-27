use super::*;
use std::{mem::size_of, ptr::null_mut};
use tauri::{PhysicalPosition, PhysicalSize};
use windows_sys::Win32::{
    Foundation::{POINT, RECT},
    Graphics::Gdi::{
        BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC,
        GetMonitorInfoW, MonitorFromPoint, ReleaseDC, SelectObject, BITMAPINFO, CAPTUREBLT,
        DIB_RGB_COLORS, HBITMAP, HDC, MONITORINFO, MONITOR_DEFAULTTONULL, SRCCOPY,
    },
    UI::{
        HiDpi::{
            SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT,
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        },
        WindowsAndMessaging::GetCursorPos,
    },
};

pub(crate) struct Target(RECT);

struct Dpi(DPI_AWARENESS_CONTEXT);

impl Dpi {
    fn enter() -> Result<Self, String> {
        let previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if previous.is_null() {
            return Err("无法设置截图的显示缩放模式".into());
        }
        Ok(Self(previous))
    }
}

impl Drop for Dpi {
    fn drop(&mut self) {
        unsafe {
            SetThreadDpiAwarenessContext(self.0);
        }
    }
}

pub(crate) fn target(_: &AppHandle) -> Result<Target, String> {
    let _dpi = Dpi::enter()?;
    unsafe {
        let mut cursor = POINT::default();
        if GetCursorPos(&mut cursor) == 0 {
            return Err("无法读取鼠标位置".into());
        }
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTONULL);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if monitor.is_null() || GetMonitorInfoW(monitor, &mut info) == 0 {
            return Err("找不到鼠标所在的屏幕".into());
        }
        Ok(Target(info.rcMonitor))
    }
}

pub(crate) fn place(window: &WebviewWindow, target: &Target) -> Result<(), String> {
    let rect = &target.0;
    window
        .set_position(PhysicalPosition::new(rect.left, rect.top))
        .and_then(|_| {
            window.set_size(PhysicalSize::new(
                (rect.right - rect.left) as u32,
                (rect.bottom - rect.top) as u32,
            ))
        })
        .map_err(|error| error.to_string())
}

struct DesktopDc(HDC);
impl Drop for DesktopDc {
    fn drop(&mut self) {
        unsafe {
            ReleaseDC(null_mut(), self.0);
        }
    }
}

struct MemoryDc(HDC);
impl Drop for MemoryDc {
    fn drop(&mut self) {
        unsafe {
            DeleteDC(self.0);
        }
    }
}

struct Bitmap(HBITMAP);
impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.0);
        }
    }
}

pub(crate) fn capture(target: &Target) -> Result<RgbImage, String> {
    let _dpi = Dpi::enter()?;
    let rect = &target.0;
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    unsafe {
        let screen = DesktopDc(GetDC(null_mut()));
        if screen.0.is_null() {
            return Err("无法打开桌面截图句柄".into());
        }
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = size_of_val(&info.bmiHeader) as u32;
        info.bmiHeader.biWidth = width;
        info.bmiHeader.biHeight = -height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let mut pixels = null_mut();
        let bitmap = Bitmap(CreateDIBSection(
            screen.0,
            &info,
            DIB_RGB_COLORS,
            &mut pixels,
            null_mut(),
            0,
        ));
        if bitmap.0.is_null() {
            return Err("无法分配截图缓冲区".into());
        }
        let memory = MemoryDc(CreateCompatibleDC(screen.0));
        if memory.0.is_null() {
            return Err("无法创建截图设备上下文".into());
        }
        if SelectObject(memory.0, bitmap.0).is_null() {
            return Err("无法绑定截图缓冲区".into());
        }
        if BitBlt(
            memory.0,
            0,
            0,
            width,
            height,
            screen.0,
            rect.left,
            rect.top,
            SRCCOPY | CAPTUREBLT,
        ) == 0
            || windows_sys::Win32::Graphics::Gdi::GdiFlush() == 0
        {
            return Err("无法截取当前屏幕".into());
        }
        let bytes =
            std::slice::from_raw_parts(pixels.cast::<u8>(), width as usize * height as usize * 4);
        let mut result = Vec::with_capacity(bytes.len() / 4 * 3);
        for pixel in bytes.chunks_exact(4) {
            result.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        }
        Ok(RgbImage::from_raw(width as u32, height as u32, result).expect("RGB frame size"))
    }
}
