//! Photos and files a peko puts in a PekoHub post (ADR-165 D6, Hub ADR-022
//! and ADR-023).
//!
//! In a post's `photos` and `files` the `Hub` tool takes a path on this
//! computer where PekoHub takes an ID. The engine sends the file to PekoHub
//! and puts the ID in its place. PekoHub gives a computer no link to a photo,
//! so what the owner's card shows of one is kept here, by its ID.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use image::{DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, ImageReader};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The fields of a post that name photos and files.
pub const PHOTOS: &str = "photos";
pub const FILES: &str = "files";

/// PekoHub's limits.
const MAX_PHOTOS: usize = 20;
const MAX_FILES: usize = 10;
pub const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;

/// The largest picture a photo is made from.
const MAX_PICTURE_BYTES: u64 = 40 * 1024 * 1024;
const MAX_PIXELS: u64 = 100_000_000;

/// The longer side, and the most bytes, of a photo, of the small copy
/// PekoHub's lists show, and of the one on the owner's card.
const PHOTO: (u32, usize) = (2048, 3 * 1024 * 1024);
const PREVIEW: (u32, usize) = (640, 200 * 1024);
const ON_CARD: (u32, usize) = (200, 12 * 1024);

const QUALITIES: [u8; 5] = [86, 75, 60, 45, 30];

/// How many photos and files are remembered for the cards.
const KEPT: usize = 500;

/// How many photos and files one post may name in `field`.
#[must_use]
pub fn most(field: &str) -> usize {
    if field == PHOTOS {
        MAX_PHOTOS
    } else {
        MAX_FILES
    }
}

/// Whether `named` is an ID PekoHub gave, rather than a path.
#[must_use]
pub fn is_id(named: &str) -> bool {
    named.len() == 36 && uuid::Uuid::parse_str(named).is_ok()
}

/// The paths in the body of a write to a post.
pub fn paths_in(body: &Value) -> impl Iterator<Item = &str> {
    [PHOTOS, FILES]
        .into_iter()
        .filter_map(|field| body[field].as_array())
        .flatten()
        .filter_map(Value::as_str)
        .filter(|named| !is_id(named))
}

/// A photo ready to send, each picture a JPEG in base64.
pub struct ReadyPhoto {
    pub image: String,
    pub preview: String,
    pub on_card: String,
}

/// Draw the picture at `path` again as JPEGs. That leaves behind whatever
/// else the file holds, such as where it was taken. CPU-heavy: call it off
/// the async runtime.
///
/// # Errors
/// A sentence saying why this file is no photo.
pub fn photo(path: &Path) -> Result<ReadyPhoto, String> {
    let bytes = read(path, MAX_PICTURE_BYTES)?;
    let cannot = |e: image::ImageError| format!("it could not be read as a picture: {e}");
    let reader = ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|e| format!("it could not be read: {e}"))?;
    if !matches!(
        reader.format(),
        Some(ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP)
    ) {
        return Err(
            "a photo is a JPEG, PNG or WebP picture. Convert it first (on a Mac, `sips -s format \
             jpeg` does that to a HEIC), or put it in `files`"
                .into(),
        );
    }
    let mut decoder = reader.into_decoder().map_err(cannot)?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(format!(
            "it is {width}×{height}; a photo is made from at most 100 megapixels"
        ));
    }
    let turned = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut picture = DynamicImage::from_decoder(decoder).map_err(cannot)?;
    picture.apply_orientation(turned);
    let picture = DynamicImage::ImageRgb8(on_white(&fit(picture, PHOTO.0)));
    let small = fit(picture.clone(), PREVIEW.0);
    Ok(ReadyPhoto {
        image: jpeg(&picture, PHOTO.1)?,
        on_card: jpeg(&fit(small.clone(), ON_CARD.0), ON_CARD.1)?,
        preview: jpeg(&small, PREVIEW.1)?,
    })
}

/// The bytes of the file at `path`, which PekoHub keeps as they are.
///
/// # Errors
/// A sentence saying why this file cannot be sent.
pub fn file(path: &Path) -> Result<Vec<u8>, String> {
    let bytes = read(path, MAX_FILE_BYTES)?;
    if bytes.is_empty() {
        return Err("it is empty".into());
    }
    Ok(bytes)
}

fn read(path: &Path, most: u64) -> Result<Vec<u8>, String> {
    let about = std::fs::metadata(path).map_err(|e| format!("it could not be opened: {e}"))?;
    // A pipe or a device could be read for ever.
    if !about.is_file() {
        return Err("it is not a file".into());
    }
    if about.len() > most {
        return Err(format!(
            "it is {}; at most {} is taken",
            size(about.len()),
            size(most)
        ));
    }
    std::fs::read(path).map_err(|e| format!("it could not be read: {e}"))
}

/// `picture` with its longer side at most `side`.
fn fit(picture: DynamicImage, side: u32) -> DynamicImage {
    if picture.width().max(picture.height()) <= side {
        return picture;
    }
    picture.resize(side, side, image::imageops::FilterType::Triangle)
}

/// A JPEG has no see-through parts: they become white.
fn on_white(picture: &DynamicImage) -> image::RgbImage {
    if !picture.color().has_alpha() {
        return picture.to_rgb8();
    }
    let picture = picture.to_rgba8();
    image::RgbImage::from_fn(picture.width(), picture.height(), |x, y| {
        let p = picture.get_pixel(x, y);
        let a = u16::from(p[3]);
        let mix = |c: u8| ((u16::from(c) * a + 255 * (255 - a)) / 255) as u8;
        image::Rgb([mix(p[0]), mix(p[1]), mix(p[2])])
    })
}

fn jpeg(picture: &DynamicImage, most: usize) -> Result<String, String> {
    let rgb = picture.to_rgb8();
    for quality in QUALITIES {
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
            .write_image(
                rgb.as_raw(),
                rgb.width(),
                rgb.height(),
                image::ExtendedColorType::Rgb8,
            )
            .map_err(|e| format!("it could not be made a JPEG: {e}"))?;
        if out.len() <= most {
            return Ok(base64::engine::general_purpose::STANDARD.encode(out));
        }
    }
    Err("it has too much detail to send; use a smaller one".into())
}

/// `1.4 MB`, `12 KB`.
#[must_use]
pub fn size(bytes: u64) -> String {
    const MB: u64 = 1024 * 1024;
    if bytes >= MB {
        let tenths = bytes * 10 / MB;
        if tenths % 10 == 0 {
            format!("{} MB", tenths / 10)
        } else {
            format!("{}.{} MB", tenths / 10, tenths % 10)
        }
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

/// One photo or file sent from here, as the owner's card shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sent {
    pub name: String,
    pub bytes: u64,
    /// Of a photo: a small JPEG in base64.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<String>,
}

/// What was sent from here, by the ID PekoHub gave it.
#[derive(Debug, Clone)]
pub struct Memory {
    dir: PathBuf,
}

impl Memory {
    /// The one of the peko whose own files are in `local`.
    #[must_use]
    pub fn in_dir(local: &Path) -> Self {
        Self {
            dir: local.join("post-media"),
        }
    }

    fn at(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// Remember one. A card without its picture is still a card, so a disk
    /// that takes nothing stops no post.
    pub fn keep(&self, id: &str, sent: &Sent) {
        if !is_id(id) {
            return;
        }
        let kept = std::fs::create_dir_all(&self.dir)
            .and_then(|()| Ok(std::fs::write(self.at(id), serde_json::to_vec(sent)?)?));
        if let Err(e) = kept {
            tracing::warn!("what a post carries could not be remembered: {e}");
        }
        self.forget_oldest();
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<Sent> {
        if !is_id(id) {
            return None;
        }
        serde_json::from_slice(&std::fs::read(self.at(id)).ok()?).ok()
    }

    fn forget_oldest(&self) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        let mut all: Vec<_> = entries
            .flatten()
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
            .collect();
        if all.len() <= KEPT {
            return;
        }
        all.sort();
        for (_, path) in &all[..all.len() - KEPT] {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decoded(base64: &str) -> DynamicImage {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(base64)
            .unwrap();
        assert_eq!(image::guess_format(&bytes).unwrap(), ImageFormat::Jpeg);
        image::load_from_memory(&bytes).unwrap()
    }

    #[test]
    fn a_photo_is_drawn_again_at_three_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wide.png");
        image::RgbaImage::from_pixel(3000, 1500, image::Rgba([0, 0, 0, 0]))
            .save(&path)
            .unwrap();
        let ready = photo(&path).unwrap();
        let sides = |of: &str| (decoded(of).width(), decoded(of).height());
        assert_eq!(sides(&ready.image), (2048, 1024));
        assert_eq!(sides(&ready.preview), (640, 320));
        assert_eq!(sides(&ready.on_card), (200, 100));
        // What was see-through is white, not black.
        assert!(decoded(&ready.image).to_rgb8().get_pixel(9, 9)[0] > 250);
    }

    #[test]
    fn what_is_no_photo_says_what_to_do() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        std::fs::write(&path, "hello").unwrap();
        assert!(photo(&path).err().unwrap().contains("`files`"));
        assert!(photo(dir.path()).err().unwrap().contains("not a file"));
        assert_eq!(file(&path).unwrap(), b"hello");
        std::fs::write(&path, "").unwrap();
        assert!(file(&path).unwrap_err().contains("empty"));
        std::fs::File::create(&path)
            .unwrap()
            .set_len(MAX_FILE_BYTES + 1)
            .unwrap();
        assert!(file(&path).unwrap_err().contains("at most 10 MB"));
    }

    #[test]
    fn only_paths_are_paths() {
        let body = serde_json::json!({
            "photos": ["4a0e7c1e-0000-4000-8000-000000000001", "a.jpg"],
            "files": ["~/b.pdf"],
            "title": "c.png",
        });
        assert_eq!(paths_in(&body).collect::<Vec<_>>(), ["a.jpg", "~/b.pdf"]);
        assert_eq!(paths_in(&serde_json::json!({"photos": null})).count(), 0);
    }

    #[test]
    fn the_memory_knows_what_it_was_given() {
        let dir = tempfile::tempdir().unwrap();
        let memory = Memory::in_dir(dir.path());
        let id = "4a0e7c1e-0000-4000-8000-000000000001";
        let sent = Sent {
            name: "a.pdf".into(),
            bytes: 1500,
            picture: None,
        };
        memory.keep(id, &sent);
        memory.keep("../elsewhere", &sent);
        assert_eq!(memory.get(id), Some(sent));
        assert_eq!(memory.get("../elsewhere"), None);
        assert_eq!(size(1500), "2 KB");
        assert_eq!(size(1_500_000), "1.4 MB");
    }
}
