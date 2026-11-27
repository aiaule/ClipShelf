pub(super) enum Capture {
    Text(String),
    Bookmark { title: String, url: String },
    Empty,
}

#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod native;

#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod native;

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(super) use native::{capture, foreground, Foreground};

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(super) struct Foreground;

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(super) fn foreground() -> Foreground {
    Foreground
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(super) fn capture(_: Foreground) -> Result<Capture, String> {
    Err("快捷收藏暂不支持此平台".into())
}
