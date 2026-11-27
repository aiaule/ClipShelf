use crate::{as_message, store::Result};
use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicU32, Ordering},
    Mutex,
};
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, PhysicalSize, State, WebviewWindow,
};

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub(crate) enum Content {
    Text {
        text: String,
    },
    Image {
        id: uuid::Uuid,
        favorite: bool,
        name: String,
    },
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Preview {
    token: u32,
    content: Content,
    max_width: f64,
    max_height: f64,
    #[serde(skip)]
    owner: String,
    #[serde(skip)]
    placement: Placement,
}

#[derive(Clone)]
struct Placement {
    left: f64,
    right: f64,
    top: f64,
    bottom: f64,
    owner_left: f64,
    owner_right: f64,
    owner_top: f64,
    owner_bottom: f64,
    anchor_top: f64,
    gap: f64,
    scale: f64,
}

impl Placement {
    fn limits(&self) -> Option<(f64, f64)> {
        let side_room = (self.right - self.owner_right).max(self.owner_left - self.left) - self.gap;
        let vertical_room =
            (self.bottom - self.owner_bottom).max(self.owner_top - self.top) - self.gap;
        let (width, height) = if side_room >= 160.0 * self.scale {
            (side_room, self.bottom - self.top)
        } else if vertical_room >= 50.0 * self.scale {
            (self.right - self.left, vertical_room)
        } else if side_room >= 80.0 * self.scale {
            (side_room, self.bottom - self.top)
        } else {
            return None;
        };
        Some((
            (width / self.scale).min(500.0),
            (height / self.scale).min(720.0),
        ))
    }

    fn position(&self, width: f64, height: f64) -> PhysicalPosition<i32> {
        let width = width * self.scale;
        let height = height * self.scale;
        let right = self.owner_right + self.gap;
        let left = self.owner_left - self.gap - width;
        let aligned_y = self.anchor_top.max(self.top).min(self.bottom - height);
        let (x, y) = if right + width <= self.right {
            (right, aligned_y)
        } else if left >= self.left {
            (left, aligned_y)
        } else {
            let x = self.owner_left.max(self.left).min(self.right - width);
            let below = self.owner_bottom + self.gap;
            let y = if below + height <= self.bottom {
                below
            } else {
                self.owner_top - self.gap - height
            };
            (x, y)
        };
        PhysicalPosition::new(x.round() as i32, y.round() as i32)
    }
}

#[derive(Default)]
pub(crate) struct Hover(Mutex<Option<Preview>>, AtomicU32);

fn panel(app: &AppHandle) -> WebviewWindow {
    app.get_webview_window("clip-preview")
        .expect("clip preview window is configured")
}

fn changed(app: &AppHandle) -> tauri::Result<()> {
    app.emit_to("clip-preview", "clip-hover-changed", ())
}

pub(crate) fn dismiss(app: &AppHandle, owner: &str) -> tauri::Result<()> {
    let hover = app.state::<Hover>();
    let mut current = hover.0.lock().expect("clip preview state lock poisoned");
    if !current
        .as_ref()
        .is_some_and(|preview| preview.owner == owner)
    {
        return Ok(());
    }
    *current = None;
    drop(current);
    panel(app).hide()?;
    changed(app)
}

#[tauri::command]
pub(crate) fn show_clip_hover(
    window: WebviewWindow,
    anchor_top: f64,
    content: Content,
) -> std::result::Result<(), String> {
    let show = || -> Result<()> {
        if !matches!(window.label(), "main" | "history" | "search") || !anchor_top.is_finite() {
            return Err("无效的剪贴板预览位置".into());
        }
        if !window.is_focused()? || !window.is_visible()? {
            return Ok(());
        }
        let app = window.app_handle();
        let scale = window.scale_factor()?;
        let outer = window.outer_position()?;
        let inner = window.inner_position()?;
        let PhysicalSize { width, height } = window.outer_size()?;
        let Some(monitor) = window.current_monitor()? else {
            return Ok(());
        };
        let work = monitor.work_area();
        let margin = 8.0 * scale;
        let placement = Placement {
            left: f64::from(work.position.x) + margin,
            right: f64::from(work.position.x) + f64::from(work.size.width) - margin,
            top: f64::from(work.position.y) + margin,
            bottom: f64::from(work.position.y) + f64::from(work.size.height) - margin,
            owner_left: f64::from(outer.x),
            owner_right: f64::from(outer.x) + f64::from(width),
            owner_top: f64::from(outer.y),
            owner_bottom: f64::from(outer.y) + f64::from(height),
            anchor_top: f64::from(inner.y) + anchor_top * scale,
            gap: 10.0 * scale,
            scale,
        };
        let Some((max_width, max_height)) = placement.limits() else {
            return Ok(());
        };
        let hover = app.state::<Hover>();
        let token = hover.1.fetch_add(1, Ordering::Relaxed) + 1;
        *hover.0.lock().expect("clip preview state lock poisoned") = Some(Preview {
            token,
            content,
            max_width: max_width.floor(),
            max_height: max_height.floor(),
            owner: window.label().into(),
            placement,
        });
        panel(app).hide()?;
        changed(app)?;
        Ok(())
    };
    show().map_err(as_message)
}

#[tauri::command]
pub(crate) fn hide_clip_hover(window: WebviewWindow) -> std::result::Result<(), String> {
    dismiss(window.app_handle(), window.label()).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn clip_hover_content(
    window: WebviewWindow,
    hover: State<'_, Hover>,
) -> std::result::Result<Option<Preview>, String> {
    if window.label() != "clip-preview" {
        return Err("这不是预览窗口".into());
    }
    Ok(hover
        .0
        .lock()
        .expect("clip preview state lock poisoned")
        .clone())
}

#[tauri::command]
pub(crate) fn present_clip_hover(
    window: WebviewWindow,
    hover: State<'_, Hover>,
    token: u32,
    width: f64,
    height: f64,
) -> std::result::Result<(), String> {
    if window.label() != "clip-preview"
        || !width.is_finite()
        || !height.is_finite()
        || width < 1.0
        || height < 1.0
    {
        return Err("无效的剪贴板预览尺寸".into());
    }
    let Some(preview) = hover
        .0
        .lock()
        .expect("clip preview state lock poisoned")
        .clone()
        .filter(|preview| preview.token == token)
    else {
        return Ok(());
    };
    let fit = || -> tauri::Result<()> {
        let width = width.min(preview.max_width);
        let height = height.min(preview.max_height);
        window.set_position(preview.placement.position(width, height))?;
        window.set_size(LogicalSize::new(width, height))?;
        window.set_position(preview.placement.position(width, height))?;
        window.show()
    };
    fit().map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hovers_outside_either_edge_and_stays_on_display() {
        let mut placement = Placement {
            left: -1920.0,
            top: 40.0,
            right: 0.0,
            bottom: 1080.0,
            owner_left: -1550.0,
            owner_right: -700.0,
            owner_top: 360.0,
            owner_bottom: 850.0,
            anchor_top: 1000.0,
            gap: 20.0,
            scale: 2.0,
        };
        assert_eq!(placement.limits(), Some((340.0, 520.0)));
        assert_eq!(
            placement.position(300.0, 140.0),
            PhysicalPosition::new(-680, 800)
        );
        placement.owner_left = -1100.0;
        placement.owner_right = -200.0;
        assert_eq!(
            placement.position(300.0, 140.0),
            PhysicalPosition::new(-1720, 800)
        );
        placement.owner_left = -1910.0;
        assert_eq!(placement.limits(), Some((500.0, 150.0)));
        assert_eq!(
            placement.position(300.0, 140.0),
            PhysicalPosition::new(-1910, 60)
        );
    }
}
