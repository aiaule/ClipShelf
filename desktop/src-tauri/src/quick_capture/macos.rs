use super::Capture;
use core_foundation::{
    base::{CFType, CFTypeRef, TCFType},
    string::{CFString, CFStringRef},
};
use objc2_app_kit::NSWorkspace;
use std::{process::Command, ptr};

const AX_UNSUPPORTED: i32 = -25205;
const AX_NO_VALUE: i32 = -25212;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementGetTypeID() -> usize;
    fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
    fn AXUIElementSetMessagingTimeout(element: CFTypeRef, timeout: f32) -> i32;
    fn AXUIElementCopyAttributeValue(
        element: CFTypeRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> i32;
}

#[derive(PartialEq)]
pub(crate) struct Foreground(Option<(i32, bool)>);

pub(crate) fn foreground() -> Foreground {
    Foreground(
        NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .map(|app| {
                (
                    app.processIdentifier(),
                    app.bundleIdentifier()
                        .is_some_and(|id| id.to_string() == "com.google.Chrome"),
                )
            }),
    )
}

enum Attribute {
    Value(CFType),
    Empty,
    Unsupported,
}

fn attribute(element: &CFType, name: &str) -> Result<Attribute, String> {
    let mut value = ptr::null();
    let name = CFString::new(name);
    match unsafe {
        AXUIElementCopyAttributeValue(
            element.as_CFTypeRef(),
            name.as_concrete_TypeRef(),
            &mut value,
        )
    } {
        0 if !value.is_null() => Ok(Attribute::Value(unsafe {
            CFType::wrap_under_create_rule(value)
        })),
        0 | AX_NO_VALUE => Ok(Attribute::Empty),
        AX_UNSUPPORTED => Ok(Attribute::Unsupported),
        error => Err(format!("无法读取前台软件的辅助功能信息（{error}）")),
    }
}

fn as_element(value: Attribute) -> Option<CFType> {
    match value {
        Attribute::Value(value) if value.type_of() == unsafe { AXUIElementGetTypeID() } => {
            Some(value)
        }
        _ => None,
    }
}

fn attribute_text(value: Attribute) -> Result<Option<String>, String> {
    match value {
        Attribute::Value(value) => value
            .downcast::<CFString>()
            .map(|value| Some(value.to_string()))
            .ok_or_else(|| "前台软件没有返回文字".into()),
        _ => Ok(None),
    }
}

fn check_foreground(expected: &Foreground) -> Result<(), String> {
    if &foreground() == expected {
        Ok(())
    } else {
        Err("前台软件已切换，本次没有收藏".into())
    }
}

fn check_focus(app: &CFType, focus: &CFType, expected: &Foreground) -> Result<(), String> {
    check_foreground(expected)?;
    if as_element(attribute(app, "AXFocusedUIElement")?).as_ref() == Some(focus) {
        Ok(())
    } else {
        Err("前台选区焦点已切换，本次没有收藏".into())
    }
}

pub(crate) fn capture(expected: Foreground) -> Result<Capture, String> {
    let (pid, chrome) = expected.0.ok_or("找不到前台软件")?;
    if !unsafe { AXIsProcessTrusted() } {
        return Err("请在系统设置的辅助功能中授权 ClipShelf".into());
    }
    check_foreground(&expected)?;
    let app = unsafe { CFType::wrap_under_create_rule(AXUIElementCreateApplication(pid)) };
    let status = unsafe { AXUIElementSetMessagingTimeout(app.as_CFTypeRef(), 0.4) };
    if status != 0 {
        return Err(format!("无法设置辅助功能读取超时（{status}）"));
    }
    let focus =
        as_element(attribute(&app, "AXFocusedUIElement")?).ok_or("无法确认前台软件的文字选区")?;
    let mut element = focus.clone();
    let mut confirmed_empty = false;
    for _ in 0..16 {
        let role = attribute_text(attribute(&element, "AXRole")?)?;
        let subrole = attribute_text(attribute(&element, "AXSubrole")?)?;
        if subrole.as_deref() == Some("AXSecureTextField")
            || role.as_deref() == Some("AXSecureTextField")
        {
            return Err("不会收藏密码输入内容".into());
        }
        match attribute(&element, "AXSelectedText")? {
            Attribute::Unsupported => (),
            value => {
                if let Some(text) = attribute_text(value)?.filter(|text| !text.is_empty()) {
                    check_focus(&app, &focus, &expected)?;
                    return Ok(Capture::Text(text));
                }
                confirmed_empty = true;
            }
        }
        if matches!(
            role.as_deref(),
            Some("AXWebArea" | "AXWindow" | "AXApplication")
        ) {
            break;
        }
        let Some(parent) = as_element(attribute(&element, "AXParent")?) else {
            break;
        };
        element = parent;
    }
    check_focus(&app, &focus, &expected)?;
    if !confirmed_empty {
        return Err("无法确认前台软件的文字选区".into());
    }
    if !chrome {
        return Ok(Capture::Empty);
    }
    let output = Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(
            r#"
        with timeout of 3 seconds
            tell application id "com.google.Chrome"
                set currentTab to active tab of front window
                return (title of currentTab as text) & linefeed & (URL of currentTab as text)
            end tell
        end timeout
    "#,
        )
        .output()
        .map_err(|error| format!("无法读取 Chrome 当前标签页：{error}"))?;
    check_focus(&app, &focus, &expected)?;
    if !output.status.success() {
        if String::from_utf8_lossy(&output.stderr).contains("(-1743)") {
            return Err("请在系统设置的自动化中允许 ClipShelf 读取 Chrome".into());
        }
        return Err("Chrome 没有返回当前标签页".into());
    }
    let output =
        String::from_utf8(output.stdout).map_err(|_| "Chrome 返回了无法读取的标签页信息")?;
    let (title, url) = output
        .trim_end_matches(['\r', '\n'])
        .rsplit_once('\n')
        .ok_or("Chrome 没有返回可用的网址")?;
    Ok(Capture::Bookmark {
        title: title.into(),
        url: url.into(),
    })
}
