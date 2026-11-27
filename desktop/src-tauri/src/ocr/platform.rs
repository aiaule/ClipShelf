use image::RgbImage;
use tauri::{AppHandle, WebviewWindow};

#[cfg(target_os = "macos")]
#[path = "platform/macos.rs"]
mod system;
#[cfg(target_os = "windows")]
#[path = "platform/windows.rs"]
mod system;

pub(super) use system::{capture, place, target};

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod system {
    use super::*;

    pub(crate) fn target(_: &AppHandle) -> Result<(), String> {
        Err("当前系统不支持框选取字".into())
    }

    pub(crate) fn place(_: &WebviewWindow, _: &()) -> Result<(), String> {
        unreachable!()
    }

    pub(crate) fn capture(_: &()) -> Result<RgbImage, String> {
        unreachable!()
    }
}
