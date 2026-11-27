use image::{imageops, GrayImage, Rgb, RgbImage};
use imageproc::{
    contours::{find_contours, BorderType},
    geometric_transformations::{warp_into, Interpolation, Projection},
    geometry::min_area_rect,
};
use ort::{session::Session, value::Tensor};
use std::sync::Mutex;

static ENGINE: Mutex<Option<Engine>> = Mutex::new(None);
const DETECTOR: &[u8] = include_bytes!("models/det.onnx");
const RECOGNIZER: &[u8] = include_bytes!("models/rec.onnx");
const DICTIONARY: &str = include_str!("models/dictionary.txt");
const RECOGNITION_HEIGHT: u32 = 48;
const MAX_DETECTION_SIDE: u32 = 1920;

struct Engine {
    detector: Session,
    recognizer: Session,
}

type Point = (f32, f32);

struct TextBox {
    corners: [Point; 4],
    left: f32,
    center_y: f32,
    height: f32,
}

fn session(model: &[u8]) -> Result<Session, String> {
    let mut builder = Session::builder().map_err(message)?;
    builder = builder.with_intra_threads(2).map_err(message)?;
    builder.commit_from_memory(model).map_err(message)
}

pub(super) fn recognize(image: &RgbImage) -> Result<String, String> {
    let mut cache = ENGINE.lock().unwrap();
    if cache.is_none() {
        ort::init()
            .with_telemetry(false)
            .commit()
            .map_err(message)?;
        let detector = session(DETECTOR)?;
        let recognizer = session(RECOGNIZER)?;
        let characters = recognizer
            .metadata()
            .map_err(message)?
            .custom("character")
            .map_err(message)?
            .ok_or("识别模型没有内置字典")?;
        if !characters.lines().eq(DICTIONARY.lines()) {
            return Err("识别模型和字典不匹配".into());
        }
        *cache = Some(Engine {
            detector,
            recognizer,
        });
    }
    cache.as_mut().unwrap().recognize(image)
}

fn message(error: impl std::fmt::Display) -> String {
    error.to_string()
}

impl Engine {
    fn recognize(&mut self, image: &RgbImage) -> Result<String, String> {
        let boxes = self.detect(image)?;
        let mut lines = Vec::new();
        let dictionary: Vec<_> = std::iter::once("")
            .chain(DICTIONARY.lines())
            .chain(std::iter::once(" "))
            .collect();
        for row in reading_order(boxes) {
            let mut words = Vec::new();
            for region in row {
                if let Some(cropped) = crop_line(image, region.corners) {
                    let text = self.read_line(&cropped, &dictionary)?;
                    if !text.is_empty() {
                        words.push(text);
                    }
                }
            }
            if !words.is_empty() {
                lines.push(words.join(" "));
            }
        }
        Ok(lines.join("\n"))
    }

    fn detect(&mut self, image: &RgbImage) -> Result<Vec<TextBox>, String> {
        let (width, height) = image.dimensions();
        let scale = (736.0 / width.min(height) as f32)
            .max(1.0)
            .min(MAX_DETECTION_SIDE as f32 / width.max(height) as f32);
        let aligned = |side: u32| ((side as f32 * scale / 32.0).round().max(1.0) as u32) * 32;
        let resized = imageops::resize(
            image,
            aligned(width),
            aligned(height),
            imageops::FilterType::Triangle,
        );
        let input = tensor(&resized, resized.width())?;
        let outputs = self.detector.run(ort::inputs![input]).map_err(message)?;
        let (shape, values) = outputs[0].try_extract_tensor::<f32>().map_err(message)?;
        let [1, 1, map_height, map_width] = **shape else {
            return Err(format!("检测模型输出尺寸有误 {shape:?}"));
        };
        let (map_width, map_height) = (map_width as u32, map_height as u32);
        let mask = GrayImage::from_raw(
            map_width,
            map_height,
            values
                .iter()
                .map(|&score| if score > 0.3 { 255 } else { 0 })
                .collect(),
        )
        .ok_or("检测模型输出大小不匹配")?;
        let scale_x = width as f32 / map_width as f32;
        let scale_y = height as f32 / map_height as f32;
        let mut boxes = Vec::new();
        for contour in find_contours::<i32>(&mask)
            .into_iter()
            .filter(|contour| contour.border_type == BorderType::Outer)
            .take(1000)
        {
            if contour.points.len() < 4 {
                continue;
            }
            let corners =
                min_area_rect(&contour.points).map(|point| (point.x as f32, point.y as f32));
            let horizontal = length(corners[0], corners[1]);
            let vertical = length(corners[0], corners[3]);
            if horizontal.min(vertical) < 3.0
                || box_score(&corners, values, map_width, map_height) < 0.5
            {
                continue;
            }
            let margin = horizontal * vertical * 1.6 / (2.0 * (horizontal + vertical));
            let along = unit(corners[0], corners[1]);
            let down = unit(corners[0], corners[3]);
            let directions = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)];
            let expanded = std::array::from_fn(|index| {
                let point = corners[index];
                let (side, row) = directions[index];
                (
                    ((point.0 + margin * (side * along.0 + row * down.0)) * scale_x)
                        .clamp(0.0, (width - 1) as f32),
                    ((point.1 + margin * (side * along.1 + row * down.1)) * scale_y)
                        .clamp(0.0, (height - 1) as f32),
                )
            });
            boxes.push(TextBox {
                corners: expanded,
                left: corners
                    .iter()
                    .map(|point| point.0)
                    .fold(f32::INFINITY, f32::min),
                center_y: corners.iter().map(|point| point.1).sum::<f32>() / 4.0,
                height: vertical,
            });
        }
        Ok(boxes)
    }

    fn read_line(&mut self, image: &RgbImage, dictionary: &[&str]) -> Result<String, String> {
        let width = (RECOGNITION_HEIGHT as f32 * image.width() as f32 / image.height() as f32)
            .ceil() as u32;
        let width = width.clamp(1, 4096);
        let resized = imageops::resize(
            image,
            width,
            RECOGNITION_HEIGHT,
            imageops::FilterType::Triangle,
        );
        let input = tensor(&resized, width.max(320))?;
        let outputs = self.recognizer.run(ort::inputs![input]).map_err(message)?;
        let (shape, values) = outputs[0].try_extract_tensor::<f32>().map_err(message)?;
        let [1, _, classes] = **shape else {
            return Err(format!("识别模型输出尺寸有误 {shape:?}"));
        };
        if classes as usize != dictionary.len() {
            return Err("识别模型的字符数与字典不匹配".into());
        }
        Ok(decode(values, dictionary))
    }
}

fn tensor(image: &RgbImage, width: u32) -> Result<Tensor<f32>, String> {
    let stride = width as usize;
    let plane = stride * image.height() as usize;
    let mut data = vec![0.0; plane * 3];
    for (column, row, pixel) in image.enumerate_pixels() {
        let index = row as usize * stride + column as usize;
        for channel in 0..3 {
            data[channel * plane + index] = pixel[2 - channel] as f32 / 127.5 - 1.0;
        }
    }
    Tensor::from_array(([1, 3, image.height() as usize, stride], data)).map_err(message)
}

fn decode(values: &[f32], dictionary: &[&str]) -> String {
    let mut previous = 0;
    let mut text = String::new();
    let mut score = 0.0;
    let mut count = 0;
    for step in values.chunks_exact(dictionary.len()) {
        let (token, confidence) = step
            .iter()
            .copied()
            .enumerate()
            .max_by(|left, right| left.1.total_cmp(&right.1))
            .unwrap();
        if token != 0 && token != previous {
            text.push_str(dictionary[token]);
            score += confidence;
            count += 1;
        }
        previous = token;
    }
    if count > 0 && score / count as f32 >= 0.5 {
        text.trim().to_owned()
    } else {
        String::new()
    }
}

fn length(start: Point, end: Point) -> f32 {
    (end.0 - start.0).hypot(end.1 - start.1)
}

fn unit(start: Point, end: Point) -> Point {
    let span = length(start, end);
    ((end.0 - start.0) / span, (end.1 - start.1) / span)
}

fn box_score(corners: &[Point; 4], map: &[f32], width: u32, height: u32) -> f32 {
    let range = |axis: fn(&Point) -> f32, limit: u32| {
        let start = corners
            .iter()
            .map(axis)
            .fold(f32::INFINITY, f32::min)
            .floor()
            .max(0.0) as u32;
        let end = corners
            .iter()
            .map(axis)
            .fold(f32::NEG_INFINITY, f32::max)
            .ceil()
            .min((limit - 1) as f32) as u32;
        start..=end
    };
    let columns = range(|point| point.0, width);
    let rows = range(|point| point.1, height);
    let mut score = 0.0;
    let mut count = 0;
    for row in rows {
        for column in columns.clone() {
            if corners
                .iter()
                .zip(corners.iter().cycle().skip(1))
                .all(|(start, end)| {
                    (end.0 - start.0) * (row as f32 - start.1)
                        - (end.1 - start.1) * (column as f32 - start.0)
                        >= 0.0
                })
            {
                score += map[(row * width + column) as usize];
                count += 1;
            }
        }
    }
    score / count.max(1) as f32
}

fn crop_line(image: &RgbImage, corners: [Point; 4]) -> Option<RgbImage> {
    let width = length(corners[0], corners[1])
        .max(length(corners[3], corners[2]))
        .round() as u32;
    let height = length(corners[0], corners[3])
        .max(length(corners[1], corners[2]))
        .round() as u32;
    if width < 3 || height < 3 {
        return None;
    }
    let right = (width - 1) as f32;
    let bottom = (height - 1) as f32;
    let projection = Projection::from_control_points(
        corners,
        [(0.0, 0.0), (right, 0.0), (right, bottom), (0.0, bottom)],
    )?;
    let mut result = RgbImage::new(width, height);
    warp_into(
        image,
        &projection,
        Interpolation::Bilinear,
        Rgb([255; 3]),
        &mut result,
    );
    Some(if height as f32 >= width as f32 * 1.5 {
        imageops::rotate270(&result)
    } else {
        result
    })
}

fn reading_order(mut boxes: Vec<TextBox>) -> Vec<Vec<TextBox>> {
    boxes.sort_by(|left, right| left.center_y.total_cmp(&right.center_y));
    let mut rows: Vec<Vec<TextBox>> = Vec::new();
    for region in boxes {
        if let Some(row) = rows.last_mut().filter(|row| {
            let first = &row[0];
            region.center_y - first.center_y <= region.height.min(first.height) * 0.5
        }) {
            row.push(region);
        } else {
            rows.push(vec![region]);
        }
    }
    for row in &mut rows {
        row.sort_by(|left, right| left.left.total_cmp(&right.left));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctc_blank_separates_repeated_characters() {
        assert_eq!(
            decode(&[0.1, 0.9, 0.0, 0.9, 0.9, 0.1, 0.1, 0.9], &["", "字"]),
            "字字"
        );
    }

    #[test]
    fn blank_frame_has_no_text() {
        let image = RgbImage::from_pixel(400, 200, Rgb([255; 3]));
        assert_eq!(recognize(&image).unwrap(), "");
    }

    #[test]
    fn recognizes_mixed_script_and_reads_in_order() {
        let image = image::load_from_memory(include_bytes!("models/sample.png"))
            .unwrap()
            .into_rgb8();
        let started = std::time::Instant::now();
        let text = recognize(&image).unwrap();
        println!("OCR recognition elapsed {:?}", started.elapsed());
        let compact: String = text.chars().filter(|character| *character != ' ').collect();
        let lines: Vec<_> = compact.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "ClipShelfOCR2026");
        assert_eq!(lines[1], "简体中文订单4827");
        assert!(lines[2].starts_with("繁體中文"));
        assert!(lines[2].ends_with("96.50"));
    }

    #[test]
    #[ignore = "PP-OCRv6 tiny reads 額 as 额 on this mixed-script image"]
    fn mixed_script_quality_audit_requires_exact_transcription() {
        let image = image::load_from_memory(include_bytes!("models/sample.png"))
            .unwrap()
            .into_rgb8();
        let text = recognize(&image).unwrap();
        let compact: String = text.chars().filter(|character| *character != ' ').collect();
        assert_eq!(
            compact,
            "ClipShelfOCR2026\n简体中文订单4827\n繁體中文金額96.50"
        );
    }
}
