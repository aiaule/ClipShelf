use super::*;
use block2::RcBlock;
use core_graphics::display::CGDisplay;
use objc2::{rc::autoreleasepool, AllocAnyThread, MainThreadMarker};
use objc2_app_kit::{
    NSEvent, NSPopUpMenuWindowLevel, NSScreen, NSWindow, NSWindowCollectionBehavior,
};
use objc2_core_graphics::{CGDataProvider, CGImage};
use objc2_foundation::{NSArray, NSError, NSNumber, NSProcessInfo, NSRect, NSSize, NSString};
use objc2_screen_capture_kit::{
    SCContentFilter, SCScreenshotManager, SCShareableContent, SCStreamConfiguration,
};
use std::{sync::mpsc, time::Duration};

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
}

pub(crate) struct Target {
    id: u32,
    frame: NSRect,
    width: usize,
    height: usize,
}

pub(crate) fn target(_: &AppHandle) -> Result<Target, String> {
    let main = MainThreadMarker::new().expect("OCR target is selected on the main thread");
    if NSProcessInfo::processInfo()
        .operatingSystemVersion()
        .majorVersion
        < 14
    {
        return Err("框选取字需要 macOS 14 或更新版本".into());
    }
    if !unsafe { CGPreflightScreenCaptureAccess() || CGRequestScreenCaptureAccess() } {
        return Err("请在系统设置的隐私与安全性中允许 ClipShelf 录制屏幕，再试一次".into());
    }
    let point = NSEvent::mouseLocation();
    let screens = NSScreen::screens(main);
    let screen = screens
        .iter()
        .find(|screen| {
            let frame = screen.frame();
            point.x >= frame.origin.x
                && point.x < frame.origin.x + frame.size.width
                && point.y >= frame.origin.y
                && point.y < frame.origin.y + frame.size.height
        })
        .ok_or("找不到鼠标所在的屏幕")?;
    let key = NSString::from_str("NSScreenNumber");
    let id = screen
        .deviceDescription()
        .objectForKey(&key)
        .and_then(|number| number.downcast::<NSNumber>().ok())
        .ok_or("无法读取屏幕编号")?
        .unsignedIntValue();
    let frame = screen.frame();
    let scale = screen.backingScaleFactor();
    let display = CGDisplay::new(id);
    let bounds = display.bounds();
    let width = (bounds.size.width * scale).round() as usize;
    let height = (bounds.size.height * scale).round() as usize;
    Ok(Target {
        id,
        frame,
        width,
        height,
    })
}

pub(crate) fn place(window: &WebviewWindow, target: &Target) -> Result<(), String> {
    let native = window.ns_window().map_err(|error| error.to_string())?;
    let native = unsafe { &*native.cast::<NSWindow>() };
    native.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary,
    );
    native.setLevel(NSPopUpMenuWindowLevel);
    native.setContentSize(NSSize::new(
        target.frame.size.width,
        target.frame.size.height,
    ));
    native.setFrame_display(target.frame, false);
    Ok(())
}

pub(crate) fn capture(target: &Target) -> Result<RgbImage, String> {
    let (sender, receiver) = mpsc::channel();
    let Target {
        id, width, height, ..
    } = *target;
    let list = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            autoreleasepool(|_| unsafe {
                let Some(content) = content.as_ref() else {
                    let _ = sender.send(Err(error_text(error)));
                    return;
                };
                let Some(display) = content
                    .displays()
                    .iter()
                    .find(|display| display.displayID() == id)
                else {
                    let _ = sender.send(Err("屏幕已断开，请重新框选".into()));
                    return;
                };
                let config = SCStreamConfiguration::new();
                config.setWidth(width);
                config.setHeight(height);
                config.setShowsCursor(false);
                let filter = SCContentFilter::initWithDisplay_excludingWindows(
                    SCContentFilter::alloc(),
                    &display,
                    &NSArray::new(),
                );
                let sender = sender.clone();
                let screenshot = RcBlock::new(move |image: *mut CGImage, error: *mut NSError| {
                    let result = match image.as_ref() {
                        Some(image) => rgb(image),
                        None => Err(error_text(error)),
                    };
                    let _ = sender.send(result);
                });
                SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(
                    &filter,
                    &config,
                    Some(&screenshot),
                );
            });
        },
    );
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&list) };
    receiver
        .recv_timeout(Duration::from_secs(8))
        .map_err(|_| "获取屏幕图像超时".to_string())?
}

fn error_text(error: *mut NSError) -> String {
    unsafe { error.as_ref() }.map_or_else(
        || "无法获取屏幕图像".into(),
        |error| error.localizedDescription().to_string(),
    )
}

fn rgb(image: &CGImage) -> Result<RgbImage, String> {
    let width = CGImage::width(Some(image));
    let height = CGImage::height(Some(image));
    let stride = CGImage::bytes_per_row(Some(image));
    let provider = CGImage::data_provider(Some(image));
    let bytes = CGDataProvider::data(provider.as_deref())
        .ok_or("无法读取截图像素")?
        .to_vec();
    if CGImage::bits_per_pixel(Some(image)) != 32
        || stride < width * 4
        || bytes.len() < stride * height
    {
        return Err("截图像素格式不受支持".into());
    }
    let mut result = Vec::with_capacity(width * height * 3);
    for row in bytes.chunks_exact(stride).take(height) {
        for pixel in row[..width * 4].chunks_exact(4) {
            result.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        }
    }
    Ok(RgbImage::from_raw(width as u32, height as u32, result).expect("RGB frame size"))
}
