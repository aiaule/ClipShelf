use crate::{as_message, public_web, store, validated_url, AppState};
use base64::{engine::general_purpose::STANDARD, Engine};
use image::{ImageFormat, ImageReader, Limits};
use reqwest::{Client, Url};
use scraper::{Html, Selector};
use std::{io::Cursor, path::Path, time::Duration};
use tauri::State;
use uuid::Uuid;

pub(crate) fn device_secret(root: &Path) -> store::Result<String> {
    let path = root.join("favorite-device");
    let secret = match std::fs::read_to_string(&path) {
        Ok(value) => Uuid::parse_str(&value)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let value = Uuid::new_v4();
            let temporary = path.with_extension("tmp");
            std::fs::write(&temporary, value.to_string())?;
            std::fs::rename(temporary, path)?;
            value
        }
        Err(error) => return Err(error.into()),
    };
    Ok(secret.to_string())
}

#[tauri::command]
pub(crate) async fn open_favorite(state: State<'_, AppState>, id: Uuid) -> Result<(), String> {
    let database = state.database().await.map_err(as_message)?;
    let (kind, value) = store::launch_target(&database, id).map_err(as_message)?;
    if matches!(kind, store::Kind::Folder | store::Kind::File) {
        let path = Path::new(&value);
        let folder = kind == store::Kind::Folder;
        if !path.is_absolute()
            || if folder {
                !path.is_dir()
            } else {
                !path.is_file()
            }
        {
            return Err(if folder {
                "这台电脑上找不到该文件夹，请编辑路径"
            } else {
                "这台电脑上找不到该文件，请编辑路径"
            }
            .into());
        }
        return open::that(path).map_err(|error| error.to_string());
    }
    tauri::async_runtime::spawn_blocking(move || run_in_terminal(&value))
        .await
        .map_err(|error| error.to_string())?
        .map_err(as_message)
}

#[cfg(target_os = "macos")]
fn run_in_terminal(command: &str) -> store::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let directory = std::env::temp_dir().join(format!("ClipShelf-{}", Uuid::new_v4()));
    std::fs::DirBuilder::new().mode(0o700).create(&directory)?;
    let script = directory.join("ClipShelf.command");
    let result = (|| -> store::Result<_> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&script)?;
        file.write_all(terminal_script(command).as_bytes())?;
        drop(file);
        let output = std::process::Command::new("/usr/bin/open")
            .args(["-b", "com.apple.Terminal", "--"])
            .arg(&script)
            .output()?;
        if !output.status.success() {
            return Err(format!(
                "无法在终端运行：{}",
                String::from_utf8_lossy(&output.stderr).trim()
            )
            .into());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(directory);
    }
    result
}

#[cfg(target_os = "macos")]
fn terminal_script(command: &str) -> String {
    format!(
        "#!/bin/zsh\n/bin/rm -f -- \"$0\"\n/bin/rmdir -- \"${{0:h}}\"\n/bin/zsh -lc -- '{}'\n",
        command.replace('\'', "'\\''")
    )
}

#[cfg(target_os = "windows")]
fn run_in_terminal(command: &str) -> store::Result<()> {
    with_terminal_script(command, |script| {
        use std::os::windows::process::CommandExt;
        let windows = std::env::var_os("SystemRoot").ok_or("找不到 Windows 系统目录")?;
        let powershell = Path::new(&windows).join("System32/WindowsPowerShell/v1.0/powershell.exe");
        let quote = |path: &Path| format!("'{}'", path.to_string_lossy().replace('\'', "''"));
        let source = quote(script);
        let directory = quote(
            script
                .parent()
                .expect("temporary script has a parent directory"),
        );
        let bootstrap = format!("$source = [IO.File]::ReadAllText({source}); [IO.File]::Delete({source}); [IO.Directory]::Delete({directory}); . ([scriptblock]::Create($source))");
        let bytes = bootstrap
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        std::process::Command::new(powershell)
            .creation_flags(0x00000010)
            .args(["-NoExit", "-EncodedCommand", &STANDARD.encode(bytes)])
            .spawn()?;
        Ok(())
    })
}

#[cfg(target_os = "windows")]
fn with_terminal_script(
    command: &str,
    launch: impl FnOnce(&Path) -> store::Result<()>,
) -> store::Result<()> {
    let directory = std::env::temp_dir().join(format!("ClipShelf-{}", Uuid::new_v4()));
    std::fs::create_dir(&directory)?;
    let script = directory.join("ClipShelf.ps1");
    let result = (|| -> store::Result<_> {
        std::fs::write(&script, command)?;
        launch(&script)
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(directory);
    }
    result
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn run_in_terminal(_: &str) -> store::Result<()> {
    Err("当前系统不支持终端收藏".into())
}

pub(crate) fn icon_url(value: &str) -> store::Result<Url> {
    let url = validated_url(value)?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(Box::from("图标网址不能包含凭据"));
    }
    Ok(url)
}

async fn download(client: &Client, mut url: Url, limit: usize) -> Option<Vec<u8>> {
    let mut response = client.get(url.clone()).send().await.ok()?;
    for _ in 0..3 {
        if !response.status().is_redirection() {
            break;
        }
        let next = url
            .join(
                response
                    .headers()
                    .get(reqwest::header::LOCATION)?
                    .to_str()
                    .ok()?,
            )
            .ok()?;
        if next.origin() != url.origin() || icon_url(next.as_str()).is_err() {
            return None;
        }
        url = next;
        response = client.get(url.clone()).send().await.ok()?;
    }
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|length| length > limit as u64)
    {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > limit {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    Some(bytes)
}

fn icon_png(bytes: &[u8]) -> Option<String> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    if reader.format().is_none() {
        return svg_png(bytes).map(png_url);
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(512);
    limits.max_image_height = Some(512);
    limits.max_alloc = Some(4 * 1024 * 1024);
    reader.limits(limits);
    let icon = reader.decode().ok()?.thumbnail(32, 32);
    let mut png = Cursor::new(Vec::new());
    icon.write_to(&mut png, ImageFormat::Png).ok()?;
    Some(png_url(png.into_inner()))
}

fn png_url(bytes: Vec<u8>) -> String {
    format!("data:image/png;base64,{}", STANDARD.encode(bytes))
}

fn svg_png(bytes: &[u8]) -> Option<Vec<u8>> {
    use resvg::{tiny_skia, usvg};
    let options = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(std::str::from_utf8(bytes).ok()?, &options).ok()?;
    if tree.root().children().is_empty() {
        return None;
    }
    let size = tree.size();
    let scale = 32.0 / size.width().max(size.height());
    let mut pixmap = tiny_skia::Pixmap::new(
        (size.width() * scale).ceil().clamp(1.0, 32.0) as u32,
        (size.height() * scale).ceil().clamp(1.0, 32.0) as u32,
    )?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    pixmap.encode_png().ok()
}

#[tauri::command]
pub(crate) async fn bookmark_icon(
    state: State<'_, AppState>,
    url: String,
    discover: bool,
) -> Result<Option<String>, String> {
    let mut url = icon_url(&url).map_err(as_message)?;
    if discover {
        url.set_query(None);
        url.set_fragment(None);
        return Ok(
            tokio::time::timeout(Duration::from_secs(8), discover_icon(url))
                .await
                .ok()
                .flatten(),
        );
    }
    Ok(tokio::time::timeout(
        Duration::from_secs(4),
        download(&state.http, url, 512 * 1024),
    )
    .await
    .ok()
    .flatten()
    .and_then(|bytes| icon_png(&bytes)))
}

fn declared_icons(html: &str, page: &Url) -> Vec<Url> {
    let document = Html::parse_document(html);
    let base = Selector::parse("head base[href]").unwrap();
    let base = document
        .select(&base)
        .next()
        .and_then(|element| page.join(element.attr("href")?).ok());
    let base = base.as_ref().unwrap_or(page);
    let links = Selector::parse("head link[rel][href]").unwrap();
    document
        .select(&links)
        .filter_map(|link| {
            let rel = link.attr("rel")?;
            let href = link.attr("href")?.trim();
            if !href.is_empty()
                && rel.split_ascii_whitespace().any(|rel| {
                    rel.eq_ignore_ascii_case("icon") || rel.eq_ignore_ascii_case("apple-touch-icon")
                })
            {
                let icon = base.join(href).ok()?;
                return icon_url(icon.as_str()).ok();
            }
            None
        })
        .take(3)
        .collect()
}

async fn discover_icon(page: Url) -> Option<String> {
    let default_icon = page.join("/favicon.ico").expect("absolute HTTP path");
    if let Ok(Some(image)) =
        tokio::time::timeout(Duration::from_secs(2), fetch_icon(default_icon.clone())).await
    {
        return Some(image);
    }
    let mut icons = Vec::new();
    let mut response =
        tokio::time::timeout(Duration::from_secs(3), public_web::fetch_for_icon(page))
            .await
            .ok()?
            .ok()?;
    let origin = response.url().clone();
    if response.status().is_success()
        && matches!(
            public_web::media_type(&response),
            "text/html" | "application/xhtml+xml"
        )
    {
        if let Ok(Ok(bytes)) = tokio::time::timeout(
            Duration::from_secs(1),
            public_web::limited_body(&mut response, 1024 * 1024),
        )
        .await
        {
            icons = declared_icons(&String::from_utf8_lossy(&bytes), &origin);
        }
    }
    icons.retain(|icon| icon != &default_icon);
    let fallback = origin.join("/favicon.ico").expect("absolute HTTP path");
    if fallback != default_icon && !icons.contains(&fallback) {
        icons.push(fallback);
    }
    for icon in icons {
        if let Ok(Some(image)) =
            tokio::time::timeout(Duration::from_secs(2), fetch_icon(icon)).await
        {
            return Some(image);
        }
    }
    None
}

async fn fetch_icon(url: Url) -> Option<String> {
    let mut response = public_web::fetch_for_icon(url).await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    icon_png(
        &public_web::limited_body(&mut response, 512 * 1024)
            .await
            .ok()?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires access to github.com"]
    fn resolves_github_favicon_over_the_current_network() {
        let page = Url::parse("https://github.com/").unwrap();
        let icon = tauri::async_runtime::block_on(discover_icon(page)).unwrap();
        let png = STANDARD
            .decode(icon.strip_prefix("data:image/png;base64,").unwrap())
            .unwrap();
        let image = image::load_from_memory(&png).unwrap();
        assert!(image.width() <= 32 && image.height() <= 32);
    }

    #[test]
    fn favicon_discovery_resolves_declared_icons() {
        let page = Url::parse("https://example.com/posts/page").unwrap();
        let html = r#"<head><base href="/assets/"><link rel="stylesheet" href="site.css"><link rel="SHORTCUT ICON" href="logo.svg"><link rel="apple-touch-icon" href="//cdn.example.com/touch.png"><link rel="icon" href="data:image/png;base64,test"></head>"#;
        let icons: Vec<_> = declared_icons(html, &page)
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(
            icons,
            [
                "https://example.com/assets/logo.svg",
                "https://cdn.example.com/touch.png"
            ]
        );
    }

    #[test]
    fn favicons_are_normalized_and_non_images_are_rejected() {
        let mut source = Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(64, 32)
            .write_to(&mut source, ImageFormat::Png)
            .unwrap();
        let icon = icon_png(&source.into_inner()).unwrap();
        let bytes = STANDARD
            .decode(icon.strip_prefix("data:image/png;base64,").unwrap())
            .unwrap();
        let decoded = image::load_from_memory(&bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (32, 16));
        assert!(icon_png(b"<svg onload='not an icon'></svg>").is_none());
    }

    #[test]
    fn custom_svg_is_rendered_without_loading_external_images() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="32"><rect width="64" height="32" fill="red"/></svg>"#;
        let icon = icon_png(svg).unwrap();
        let bytes = STANDARD
            .decode(icon.strip_prefix("data:image/png;base64,").unwrap())
            .unwrap();
        let decoded = image::load_from_memory(&bytes).unwrap().into_rgba8();
        assert_eq!(decoded.dimensions(), (32, 16));
        assert_eq!(decoded.get_pixel(16, 8).0, [255, 0, 0, 255]);
        assert!(svg_png(br#"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><image href="file:///tmp/site.png" width="32" height="32"/></svg>"#).is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn terminal_script_delivers_quoted_multiline_command_verbatim() {
        let directory =
            std::env::temp_dir().join(format!("clipshelf-command-test-{}", Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let script = directory.join("test.command");
        std::fs::write(
            &script,
            terminal_script("printf '%s\\n' \"it's a test\"\nprintf '%s\\n' '$(literal)'"),
        )
        .unwrap();
        let result = std::process::Command::new("/bin/zsh")
            .arg(&script)
            .output()
            .unwrap();
        assert!(result.status.success());
        assert_eq!(
            String::from_utf8(result.stdout).unwrap(),
            "it's a test\n$(literal)\n"
        );
        assert!(!directory.exists());
    }
}
