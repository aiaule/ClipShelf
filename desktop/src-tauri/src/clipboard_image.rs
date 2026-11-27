use crate::store::Result;
use arboard::ImageData;
use base64::{engine::general_purpose::STANDARD, Engine};
use image::{codecs::png::PngEncoder, ExtendedColorType, ImageEncoder, ImageFormat, ImageReader};
use std::{
    io::{self, Cursor, Read, Write},
    path::Path,
};

const MAX_PIXELS: usize = 64_000_000;

fn byte_limit(mb: u8) -> usize {
    usize::from(mb) * 1024 * 1024
}

fn too_large(mb: u8) -> String {
    format!("图片转为 PNG 后超过 {mb} MB，未记录或发送")
}

struct LimitedPng {
    bytes: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

impl Write for LimitedPng {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.bytes.len() + bytes.len() > self.limit {
            self.exceeded = true;
            return Err(io::Error::other("PNG size limit exceeded"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) fn encode(image: ImageData<'_>, mb: u8) -> Result<Vec<u8>> {
    let pixels = image.width.saturating_mul(image.height);
    if pixels == 0 || pixels > MAX_PIXELS || image.bytes.len() != pixels * 4 {
        return Err("剪贴板图片尺寸无效或过大".into());
    }
    let mut output = LimitedPng {
        bytes: Vec::new(),
        limit: byte_limit(mb),
        exceeded: false,
    };
    let result = PngEncoder::new(&mut output).write_image(
        &image.bytes,
        image.width as u32,
        image.height as u32,
        ExtendedColorType::Rgba8,
    );
    if output.exceeded {
        return Err(too_large(mb).into());
    }
    result?;
    Ok(output.bytes)
}

pub(crate) fn read(clipboard: &mut arboard::Clipboard, mb: u8) -> Result<Option<Vec<u8>>> {
    #[cfg(target_os = "macos")]
    if let Some(png) = objc2::rc::autoreleasepool(|_| {
        native_png(&objc2_app_kit::NSPasteboard::generalPasteboard(), mb)
    })? {
        return Ok(Some(png));
    }
    match clipboard.get_image() {
        Ok(image) => Ok(Some(encode(image, mb)?)),
        Err(arboard::Error::ContentNotAvailable) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(target_os = "macos")]
fn native_png(pasteboard: &objc2_app_kit::NSPasteboard, mb: u8) -> Result<Option<Vec<u8>>> {
    let Some(data) = pasteboard.dataForType(unsafe { objc2_app_kit::NSPasteboardTypePNG }) else {
        return Ok(None);
    };
    if data.length() > byte_limit(mb) {
        return Err(too_large(mb).into());
    }
    let png = data.to_vec();
    dimensions(&png)?;
    Ok(Some(png))
}

pub(crate) fn dimensions(png: &[u8]) -> Result<(u32, u32)> {
    let (width, height) =
        ImageReader::with_format(Cursor::new(png), ImageFormat::Png).into_dimensions()?;
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_PIXELS as u64 {
        return Err("PNG 图片尺寸无效或过大".into());
    }
    Ok((width, height))
}

pub(crate) fn preview(png: Vec<u8>, thumbnail: bool) -> Result<Vec<u8>> {
    let (width, height) = dimensions(&png)?;
    if !thumbnail || width.max(height) <= 320 {
        return Ok(png);
    }
    let pixels = decode(&png)?;
    let image = image::RgbaImage::from_raw(width, height, pixels.bytes.into_owned())
        .ok_or("图片像素与尺寸不一致")?;
    let scaled = image::DynamicImage::ImageRgba8(image)
        .thumbnail(320, 320)
        .into_rgba8();
    let mut preview = Vec::new();
    PngEncoder::new(&mut preview).write_image(
        scaled.as_raw(),
        scaled.width(),
        scaled.height(),
        ExtendedColorType::Rgba8,
    )?;
    Ok(preview)
}

pub(crate) fn decode(png: &[u8]) -> Result<ImageData<'static>> {
    let (width, height) = dimensions(png)?;
    let mut decoder = ImageReader::with_format(Cursor::new(png), ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_PIXELS as u64 * 8);
    decoder.limits(limits);
    Ok(ImageData {
        width: width as usize,
        height: height as usize,
        bytes: decoder.decode()?.into_rgba8().into_raw().into(),
    })
}

pub(crate) fn from_base64(value: &str, mb: u8) -> Result<Vec<u8>> {
    if value.len() > byte_limit(mb).div_ceil(3) * 4 {
        return Err(too_large(mb).into());
    }
    let png = STANDARD.decode(value)?;
    if png.len() > byte_limit(mb) {
        return Err(too_large(mb).into());
    }
    dimensions(&png)?;
    Ok(png)
}

pub(crate) fn import_png(path: &Path, mb: u8) -> Result<Vec<u8>> {
    const INPUT_LIMIT: u64 = 32 * 1024 * 1024;
    let mut input = Vec::new();
    std::fs::File::open(path)?
        .take(INPUT_LIMIT + 1)
        .read_to_end(&mut input)?;
    if input.len() as u64 > INPUT_LIMIT {
        return Err("所选图片文件过大".into());
    }
    let format = image::guess_format(&input)?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP
    ) {
        return Err("请选择 PNG、JPEG 或 WebP 图片".into());
    }
    let (width, height) =
        ImageReader::with_format(Cursor::new(&input), format).into_dimensions()?;
    if u64::from(width) * u64::from(height) > MAX_PIXELS as u64 {
        return Err("所选图片尺寸过大".into());
    }
    let mut reader = ImageReader::with_format(Cursor::new(&input), format);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_PIXELS as u64 * 8);
    reader.limits(limits);
    let image = reader.decode()?.into_rgba8();
    if format == ImageFormat::Png && input.len() <= byte_limit(mb) {
        return Ok(input);
    }
    encode(
        ImageData {
            width: width as usize,
            height: height as usize,
            bytes: image.into_raw().into(),
        },
        mb,
    )
    .map_err(|error| {
        if error.to_string() == too_large(mb) {
            format!("图片转为 PNG 后超过 {mb} MB，未导入").into()
        } else {
            error
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_roundtrip_and_bounds() {
        let pixels = vec![255, 10, 2, 127, 0, 5, 10, 255];
        let png = encode(
            ImageData {
                width: 2,
                height: 1,
                bytes: pixels.clone().into(),
            },
            3,
        )
        .unwrap();
        let decoded = decode(&from_base64(&STANDARD.encode(&png), 3).unwrap()).unwrap();
        assert_eq!((decoded.width, decoded.height), (2, 1));
        assert_eq!(decoded.bytes.as_ref(), pixels);
        assert!(from_base64("bad png", 3).is_err());
        let mut noise = 12345u32;
        let bytes = (0..4 * 1024 * 1024)
            .map(|_| {
                noise ^= noise << 13;
                noise ^= noise >> 17;
                noise ^= noise << 5;
                noise as u8
            })
            .collect::<Vec<_>>();
        let raw = ImageData {
            width: 1024,
            height: 1024,
            bytes: bytes.into(),
        };
        assert!(encode(raw.clone(), 3)
            .unwrap_err()
            .to_string()
            .contains("3 MB"));
        assert!(encode(raw, 5).unwrap().len() > byte_limit(3));
    }

    #[test]
    fn imports_supported_image_formats_at_original_dimensions() {
        let path =
            std::env::temp_dir().join(format!("clipshelf-image-test-{}", uuid::Uuid::new_v4()));
        let image = image::DynamicImage::new_rgb8(20, 12);
        for format in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::WebP] {
            image.save_with_format(&path, format).unwrap();
            let png = import_png(&path, 3).unwrap();
            assert_eq!(dimensions(&png).unwrap(), (20, 12));
            if format == ImageFormat::Png {
                assert_eq!(png, std::fs::read(&path).unwrap());
            }
        }
        std::fs::write(&path, b"not an image").unwrap();
        assert!(import_png(&path, 3).is_err());
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_reads_png_only_pasteboard_without_touching_the_system_clipboard() {
        use objc2_app_kit::{NSPasteboard, NSPasteboardTypePNG};
        use objc2_foundation::NSData;
        let png = encode(
            ImageData {
                width: 2,
                height: 1,
                bytes: vec![50; 8].into(),
            },
            3,
        )
        .unwrap();
        objc2::rc::autoreleasepool(|_| {
            let pasteboard = NSPasteboard::pasteboardWithUniqueName();
            assert!(native_png(&pasteboard, 3).unwrap().is_none());
            assert!(
                pasteboard.setData_forType(Some(&NSData::with_bytes(&png)), unsafe {
                    NSPasteboardTypePNG
                })
            );
            let result = native_png(&pasteboard, 3).unwrap();
            pasteboard.clearContents();
            assert_eq!(result.as_deref(), Some(png.as_slice()));
        });
    }
}
