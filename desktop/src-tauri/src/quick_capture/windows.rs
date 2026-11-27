use super::Capture;
use windows::{
    core::{Interface, GUID, PWSTR},
    Win32::{
        Foundation::{CloseHandle, HWND},
        System::{
            Com::{
                CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
                COINIT_MULTITHREADED,
            },
            Threading::{
                OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
                PROCESS_QUERY_LIMITED_INFORMATION,
            },
            Variant::VARIANT,
        },
        UI::{
            Accessibility::*,
            WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
        },
    },
};

const WEB_CONTENT_ROOT: GUID = GUID::from_u128(0xc5fdc049_4eec_4299_87bb_ca9fc718a681);
const UNKNOWN_CHROME_PAGE: &str = "无法确认 Chrome 当前显示的网页";

pub(crate) struct Foreground(isize);

pub(crate) fn foreground() -> Foreground {
    Foreground(unsafe { GetForegroundWindow() }.0 as isize)
}

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn is_chrome(pid: u32) -> windows::core::Result<bool> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
        let mut buffer = [0u16; 1024];
        let mut length = buffer.len() as u32;
        let queried = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        );
        CloseHandle(process)?;
        queried?;
        let path = String::from_utf16_lossy(&buffer[..length as usize]);
        Ok(path
            .rsplit('\\')
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case("chrome.exe")))
    }
}

unsafe fn selected_text(
    pattern: &IUIAutomationTextPattern,
) -> crate::store::Result<Option<String>> {
    let ranges = pattern.GetSelection()?;
    let mut parts = Vec::new();
    let mut length = 0;
    for index in 0..ranges.Length()? {
        let range = ranges.GetElement(index)?;
        if range.CompareEndpoints(
            TextPatternRangeEndpoint_Start,
            &range,
            TextPatternRangeEndpoint_End,
        )? == 0
        {
            continue;
        }
        let text = range.GetText(16385)?.to_string();
        length += text.encode_utf16().count() + usize::from(!parts.is_empty());
        if length > 16384 {
            return Err("选中文字过长，请缩短后重试".into());
        }
        parts.push(text);
    }
    Ok((!parts.is_empty()).then(|| parts.join("\n")))
}

pub(crate) fn capture(expected: Foreground) -> Result<Capture, String> {
    unsafe { capture_native(expected) }.map_err(|error| format!("无法快捷收藏：{error}"))
}

unsafe fn active_chrome_document(
    automation: &IUIAutomation,
    root: &IUIAutomationElement,
    walker: &IUIAutomationTreeWalker,
    web_root: i32,
) -> crate::store::Result<IUIAutomationElement> {
    let visible =
        automation.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &VARIANT::from(false))?;
    if web_root != 0 {
        let marker =
            automation.CreatePropertyCondition(UIA_PROPERTY_ID(web_root), &VARIANT::from(true))?;
        let condition = automation.CreateAndCondition(&marker, &visible)?;
        let documents = root.FindAll(TreeScope_Descendants, &condition)?;
        if documents.Length()? != 1 {
            return Err(UNKNOWN_CHROME_PAGE.into());
        }
        return Ok(documents.GetElement(0)?);
    }

    let main_view = automation
        .CreatePropertyCondition(UIA_ClassNamePropertyId, &VARIANT::from("MultiContentsView"))?;
    let views = root.FindAll(TreeScope_Descendants, &main_view)?;
    if views.Length()? != 1 {
        return Err(UNKNOWN_CHROME_PAGE.into());
    }
    let main_view = views.GetElement(0)?;
    let document = automation.CreatePropertyCondition(
        UIA_ControlTypePropertyId,
        &VARIANT::from(UIA_DocumentControlTypeId.0),
    )?;
    let web_area = automation
        .CreatePropertyCondition(UIA_AutomationIdPropertyId, &VARIANT::from("RootWebArea"))?;
    let document = automation.CreateAndCondition(&document, &web_area)?;
    let condition = automation.CreateAndCondition(&document, &visible)?;
    let documents = main_view.FindAll(TreeScope_Descendants, &condition)?;
    let mut active = None;
    for index in 0..documents.Length()? {
        let document = documents.GetElement(index)?;
        let parent = walker.GetParentElement(&document)?;
        if parent.CurrentClassName()?.to_string() != "Chrome_RenderWidgetHostHWND" {
            continue;
        }
        if active.replace(document).is_some() {
            return Err(UNKNOWN_CHROME_PAGE.into());
        }
    }
    active.ok_or_else(|| UNKNOWN_CHROME_PAGE.into())
}

unsafe fn capture_native(expected: Foreground) -> crate::store::Result<Capture> {
    let window = GetForegroundWindow();
    if window.0 as isize != expected.0 || window.0.is_null() {
        return Err("前台窗口已切换，本次没有收藏".into());
    }
    let mut pid = 0;
    GetWindowThreadProcessId(window, Some(&mut pid));
    CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
    let _apartment = Apartment;
    let automation: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
    let timeouts = automation.cast::<IUIAutomation2>()?;
    timeouts.SetConnectionTimeout(400)?;
    timeouts.SetTransactionTimeout(400)?;
    let focus = automation.GetFocusedElement()?;
    if focus.CurrentProcessId()? != pid as i32 {
        return Err("无法确认前台软件的文字选区".into());
    }
    let root = automation.ElementFromHandle(HWND(expected.0 as *mut _))?;
    let walker = automation.RawViewWalker()?;
    let mut element = focus.clone();
    let chrome = is_chrome(pid)?;
    let web_root = if chrome {
        UiaLookupId(AutomationIdentifierType_Property, &WEB_CONTENT_ROOT)
    } else {
        0
    };
    let mut active_document = None;
    let mut confirmed_empty = false;
    for _ in 0..16 {
        if element.CurrentIsPassword()?.as_bool() {
            return Err("不会收藏密码输入内容".into());
        }
        if bool::try_from(&element.GetCurrentPropertyValue(UIA_IsTextPatternAvailablePropertyId)?)?
        {
            let pattern =
                element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)?;
            if pattern.SupportedTextSelection()? != SupportedTextSelection_None {
                if let Some(text) = selected_text(&pattern)? {
                    verify(&automation, &focus, expected.0)?;
                    return Ok(Capture::Text(text));
                }
                confirmed_empty = true;
            }
        }
        if web_root != 0 {
            let marker = element.GetCurrentPropertyValue(UIA_PROPERTY_ID(web_root))?;
            if bool::try_from(&marker).unwrap_or(false) {
                active_document = Some(element.clone());
                break;
            }
        }
        if automation.CompareElements(&element, &root)?.as_bool() {
            break;
        }
        element = walker.GetParentElement(&element)?;
    }
    if !confirmed_empty {
        return Err("无法确认前台软件的文字选区".into());
    }
    verify(&automation, &focus, expected.0)?;
    if !chrome {
        return Ok(Capture::Empty);
    }
    let web_root = if web_root == 0 {
        UiaLookupId(AutomationIdentifierType_Property, &WEB_CONTENT_ROOT)
    } else {
        web_root
    };
    let from_focus = active_document.is_some();
    let document = match active_document {
        Some(document) => document,
        None => active_chrome_document(&automation, &root, &walker, web_root)?,
    };
    let title = document.CurrentName()?.to_string();
    let url = document
        .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)?
        .CurrentValue()?
        .to_string();
    if !from_focus {
        let current_document = active_chrome_document(&automation, &root, &walker, web_root)?;
        if !automation
            .CompareElements(&document, &current_document)?
            .as_bool()
        {
            return Err(UNKNOWN_CHROME_PAGE.into());
        }
    }
    verify(&automation, &focus, expected.0)?;
    Ok(Capture::Bookmark { title, url })
}

unsafe fn verify(
    automation: &IUIAutomation,
    focus: &IUIAutomationElement,
    window: isize,
) -> crate::store::Result<()> {
    if GetForegroundWindow().0 as isize == window
        && automation
            .CompareElements(focus, &automation.GetFocusedElement()?)?
            .as_bool()
    {
        Ok(())
    } else {
        Err("前台窗口或选区焦点已切换，本次没有收藏".into())
    }
}
