//! The pictures on a profile card (ADR-167 D2): a peko names files, and
//! this makes of them the WebP PekoHub takes.
//!
//! A peko draws with what it has: a photo, a GIF, an SVG it wrote, or one
//! file for each frame. [`make`] fits each to the part's size, times the
//! frames, and lowers the quality until the picture is small enough. PekoHub
//! checks the result again; what is checked only there is flashing.
//!
//! An SVG opens nothing: neither a file nor an address it names.

use std::io::Cursor;
use std::sync::LazyLock;

use image::{
    imageops, AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbaImage,
};
use resvg::{tiny_skia, usvg};

const KIB: usize = 1024;
/// The largest file, and the largest side of a picture, that is read.
pub(crate) const MAX_INPUT_BYTES: usize = 20 * 1024 * 1024;
const MAX_INPUT_SIDE: u32 = 8192;
/// Files a moving picture may be given as, and frames read from one.
pub(crate) const MAX_FILES: usize = 120;

const MAX_FRAMES: usize = 36;
const MAX_MS: f32 = 3000.0;
const MIN_FRAME_MS: f32 = 40.0;
/// How long a picture given as several files moves, unless it is said.
const DEFAULT_MS: f32 = 2000.0;

/// The qualities tried in turn until a picture fits.
const QUALITIES: [f32; 5] = [88.0, 75.0, 60.0, 45.0, 30.0];

/// What on a card is a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Part {
    Banner,
    Background,
    /// Around the face. One that moves comes with one that stands still.
    Frame,
    /// Plays once as the card opens.
    Effect,
    Nameplate,
}

impl Part {
    pub(crate) const ALL: [Self; 5] = [
        Self::Banner,
        Self::Background,
        Self::Frame,
        Self::Effect,
        Self::Nameplate,
    ];

    /// Its name in a card.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Banner => "banner",
            Self::Background => "background",
            Self::Frame => "frame",
            Self::Effect => "effect",
            Self::Nameplate => "nameplate",
        }
    }

    pub(crate) const fn size(self) -> (u32, u32) {
        match self {
            Self::Banner => (1200, 480),
            Self::Background => (720, 960),
            Self::Frame => (288, 288),
            Self::Effect => (360, 480),
            Self::Nameplate => (600, 112),
        }
    }

    const fn bytes(self, moves: bool) -> usize {
        match self {
            _ if moves => 400 * KIB,
            Self::Banner | Self::Background => 300 * KIB,
            _ => 60 * KIB,
        }
    }

    /// Whether all of the picture has to be seen: it is drawn around or
    /// over something. The others fill their place, and lose what is over.
    const fn whole(self) -> bool {
        matches!(self, Self::Frame | Self::Effect)
    }
}

/// A part's picture: standing still, moving, or both.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Made {
    pub(crate) still: Option<Vec<u8>>,
    pub(crate) moving: Option<Vec<u8>>,
}

struct Frame {
    image: RgbaImage,
    ms: f32,
}

/// Make `part` of `files`: one picture, one that moves (GIF, APNG, WebP), or
/// its frames in order. `seconds` is how long one that moves takes.
///
/// CPU-heavy: call it off the async runtime.
///
/// # Errors
/// A sentence for the peko, without the part's name.
pub(crate) fn make(part: Part, files: &[Vec<u8>], seconds: Option<f32>) -> Result<Made, String> {
    if let Some(seconds) = seconds {
        if !(seconds > 0.0 && seconds * 1000.0 <= MAX_MS) {
            return Err(format!(
                "`seconds` is more than 0 and at most {}",
                MAX_MS / 1000.0
            ));
        }
    }
    if files.is_empty() || files.len() > MAX_FILES {
        return Err(format!("give 1 to {MAX_FILES} files"));
    }
    let mut frames = Vec::new();
    for file in files {
        frames.extend(read(part, file)?);
        if frames.len() > MAX_FILES {
            return Err(format!("it has more than {MAX_FILES} frames"));
        }
    }
    let moves = frames.len() > 1;
    match part {
        Part::Effect if !moves => {
            return Err(
                "it has to move: give a GIF, or one file for each frame in order, such as \
                 SVGs you write"
                    .into(),
            )
        }
        Part::Banner | Part::Background | Part::Nameplate if moves => {
            return Err("it stands still, so it is one picture that does not move".into())
        }
        _ => {}
    }
    let still = (part != Part::Effect)
        .then(|| encode_still(&frames[0].image, part.bytes(false)))
        .transpose()?;
    let moving = moves
        .then(|| {
            if files.len() > 1 {
                let each = DEFAULT_MS / frames.len() as f32;
                for frame in &mut frames {
                    frame.ms = each;
                }
            }
            encode_moving(part, &frames, seconds.map(|s| s * 1000.0))
        })
        .transpose()?;
    Ok(Made { still, moving })
}

/// The frames in `file`, each at the size of `part`.
fn read(part: Part, file: &[u8]) -> Result<Vec<Frame>, String> {
    let bad = |e: &dyn std::fmt::Display| format!("the file could not be read as a picture: {e}");
    if file.len() > MAX_INPUT_BYTES {
        return Err(format!(
            "a file is at most {} MB",
            MAX_INPUT_BYTES / KIB / KIB
        ));
    }
    if is_svg(file) {
        return Ok(vec![Frame {
            image: draw_svg(part, file)?,
            ms: 0.0,
        }]);
    }
    let reader = ImageReader::new(Cursor::new(file))
        .with_guessed_format()
        .map_err(|e| bad(&e))?;
    let format = reader.format();
    let input = || Cursor::new(file);
    let small_enough = |(width, height): (u32, u32)| {
        if width == 0 || height == 0 || width > MAX_INPUT_SIDE || height > MAX_INPUT_SIDE {
            return Err(format!(
                "the picture is {width}×{height}; at most {MAX_INPUT_SIDE}×{MAX_INPUT_SIDE}"
            ));
        }
        Ok(())
    };
    let moving = match format {
        Some(ImageFormat::Gif) => {
            let decoder = image::codecs::gif::GifDecoder::new(input()).map_err(|e| bad(&e))?;
            small_enough(decoder.dimensions())?;
            Some(decoder.into_frames())
        }
        Some(ImageFormat::Png) => {
            let decoder = image::codecs::png::PngDecoder::new(input()).map_err(|e| bad(&e))?;
            small_enough(decoder.dimensions())?;
            if decoder.is_apng().map_err(|e| bad(&e))? {
                Some(decoder.apng().map_err(|e| bad(&e))?.into_frames())
            } else {
                None
            }
        }
        Some(ImageFormat::WebP) => {
            let decoder = image::codecs::webp::WebPDecoder::new(input()).map_err(|e| bad(&e))?;
            small_enough(decoder.dimensions())?;
            decoder.has_animation().then(|| decoder.into_frames())
        }
        Some(ImageFormat::Jpeg) => None,
        _ => return Err("use a PNG, JPEG, WebP, GIF or SVG file".into()),
    };
    if let Some(moving) = moving {
        let mut frames = Vec::new();
        for frame in moving.take(MAX_FILES + 1) {
            let frame = frame.map_err(|e| bad(&e))?;
            let (num, denom) = frame.delay().numer_denom_ms();
            let ms = num as f32 / denom.max(1) as f32;
            frames.push(Frame {
                image: fit(part, &frame.into_buffer()),
                // As browsers do with a GIF that gives no time.
                ms: if ms < 11.0 { 100.0 } else { ms },
            });
        }
        if frames.is_empty() {
            return Err("the file holds no picture".into());
        }
        return Ok(frames);
    }
    let mut decoder = reader.into_decoder().map_err(|e| bad(&e))?;
    small_enough(decoder.dimensions())?;
    let turned = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder).map_err(|e| bad(&e))?;
    image.apply_orientation(turned);
    Ok(vec![Frame {
        image: fit(part, &image.to_rgba8()),
        ms: 0.0,
    }])
}

/// Where a `from` picture lies on a part, and how much larger it is drawn.
fn placed(part: Part, from: (f32, f32)) -> (f32, f32, f32) {
    let (width, height) = part.size();
    let (width, height) = (width as f32, height as f32);
    let (across, down) = (width / from.0, height / from.1);
    let scale = if part.whole() {
        across.min(down)
    } else {
        across.max(down)
    };
    (
        scale,
        (width - from.0 * scale) / 2.0,
        (height - from.1 * scale) / 2.0,
    )
}

fn fit(part: Part, image: &RgbaImage) -> RgbaImage {
    let (width, height) = part.size();
    if image.dimensions() == (width, height) {
        return image.clone();
    }
    let (scale, x, y) = placed(part, (image.width() as f32, image.height() as f32));
    let side = |length: u32| ((length as f32 * scale).round() as u32).max(1);
    let scaled = imageops::resize(
        image,
        side(image.width()),
        side(image.height()),
        imageops::FilterType::Lanczos3,
    );
    let mut out = RgbaImage::new(width, height);
    imageops::replace(&mut out, &scaled, x.round() as i64, y.round() as i64);
    out
}

fn is_svg(file: &[u8]) -> bool {
    let start = String::from_utf8_lossy(&file[..file.len().min(1024)]);
    let start = start.trim_start_matches('\u{feff}').trim_start();
    start.starts_with('<') && (start.contains("<svg") || start.contains(":svg"))
}

/// The fonts of this computer, read once a drawing has words.
static FONTS: LazyLock<usvg::FontdbResolver> = LazyLock::new(usvg::FontdbResolver::system);

fn draw_svg(part: Part, file: &[u8]) -> Result<RgbaImage, String> {
    let text = std::str::from_utf8(file).map_err(|_| "the SVG is not UTF-8 text".to_string())?;
    let mut resolvers = usvg::Resolvers {
        font: &*FONTS,
        ..usvg::Resolvers::default()
    };
    // A picture inside it is read only when it is in the file itself.
    resolvers.image_href.resolve_string = Box::new(|_, _, _| None);
    let tree = usvg::Tree::from_str(text, &usvg::Options::default(), &resolvers)
        .map_err(|e| format!("the SVG could not be read: {e}"))?;
    let (width, height) = part.size();
    let (scale, x, y) = placed(part, (tree.size().width(), tree.size().height()));
    let mut canvas =
        tiny_skia::Pixmap::new(width, height).ok_or("the SVG could not be drawn".to_string())?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_row(scale, 0.0, 0.0, scale, x, y),
        &mut canvas.as_mut(),
    );
    let pixels = canvas
        .pixels()
        .iter()
        .flat_map(|pixel| {
            let c = pixel.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect();
    RgbaImage::from_raw(width, height, pixels).ok_or("the SVG could not be drawn".into())
}

const TOO_LARGE: &str = "it has too much detail to be small enough; use a simpler picture";

fn config(quality: f32, lossless: bool) -> Result<webp::WebPConfig, String> {
    let mut config = webp::WebPConfig::new().map_err(|()| "WebP is not available".to_string())?;
    config.quality = quality;
    config.lossless = i32::from(lossless);
    Ok(config)
}

fn encode_still(image: &RgbaImage, most: usize) -> Result<Vec<u8>, String> {
    let encoder = webp::Encoder::from_rgba(image.as_raw(), image.width(), image.height());
    // A drawing is often smaller, and always better, kept as it is.
    let tries = std::iter::once((75.0, true)).chain(QUALITIES.map(|quality| (quality, false)));
    for (quality, lossless) in tries {
        let made = encoder
            .encode_advanced(&config(quality, lossless)?)
            .map_err(|e| format!("the picture could not be made: {e:?}"))?;
        if made.len() <= most {
            return Ok(made.to_vec());
        }
    }
    Err(TOO_LARGE.into())
}

/// `count` frames at even times over `frames`.
fn even(frames: &[Frame], count: usize) -> Vec<&RgbaImage> {
    let total: f32 = frames.iter().map(|frame| frame.ms).sum();
    (0..count)
        .map(|k| {
            let mut at = (k as f32 + 0.5) * total / count as f32;
            let frame = frames.iter().find(|frame| {
                at -= frame.ms;
                at <= 0.0
            });
            &frame.unwrap_or(&frames[frames.len() - 1]).image
        })
        .collect()
}

fn encode_moving(part: Part, frames: &[Frame], ms: Option<f32>) -> Result<Vec<u8>, String> {
    let (width, height) = part.size();
    let total: f32 = frames.iter().map(|frame| frame.ms).sum();
    let ms = ms.unwrap_or(total).min(MAX_MS);
    let mut count = frames
        .len()
        .min(MAX_FRAMES)
        .min((ms / MIN_FRAME_MS) as usize)
        .max(2);
    loop {
        let each = (ms / count as f32).max(MIN_FRAME_MS) as i32;
        let shown = even(frames, count);
        for quality in QUALITIES {
            let config = config(quality, false)?;
            let mut encoder = webp::AnimEncoder::new(width, height, &config);
            // A frame goes round and round; an effect plays once.
            encoder.set_loop_count(i32::from(part == Part::Effect));
            for (at, image) in shown.iter().enumerate() {
                encoder.add_frame(webp::AnimFrame::from_rgba(
                    image.as_raw(),
                    width,
                    height,
                    at as i32 * each,
                ));
            }
            let made = encoder
                .try_encode()
                .map_err(|e| format!("the picture could not be made: {e:?}"))?;
            if made.len() <= part.bytes(true) {
                return Ok(made.to_vec());
            }
        }
        if count < 12 {
            return Err(TOO_LARGE.into());
        }
        count /= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn svg(size: (u32, u32), inside: &str) -> Vec<u8> {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {} {}">{inside}</svg>"#,
            size.0, size.1
        )
        .into_bytes()
    }

    fn ring(turn: usize) -> Vec<u8> {
        svg(
            (100, 100),
            &format!(
                r##"<g transform="rotate({} 50 50)"><circle cx="50" cy="50" r="44" fill="none" stroke="#c93" stroke-width="6"/><circle cx="50" cy="6" r="5" fill="#fff"/></g>"##,
                turn * 10
            ),
        )
    }

    fn png(width: u32, height: u32, pixel: [u8; 4]) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        RgbaImage::from_pixel(width, height, image::Rgba(pixel))
            .write_to(&mut out, ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    fn drawn(file: &[u8]) -> RgbaImage {
        image::load_from_memory(file).unwrap().to_rgba8()
    }

    fn frames_of(file: &[u8]) -> Vec<image::Frame> {
        image::codecs::webp::WebPDecoder::new(Cursor::new(file))
            .unwrap()
            .into_frames()
            .collect_frames()
            .unwrap()
    }

    #[test]
    fn a_photo_fills_its_place_and_a_frame_is_seen_whole() {
        let made = make(Part::Banner, &[png(300, 900, [10, 90, 200, 255])], None).unwrap();
        let banner = drawn(&made.still.unwrap());
        assert_eq!(banner.dimensions(), (1200, 480));
        assert!(banner.pixels().all(|p| p[3] == 255), "no bare edges");
        assert!(made.moving.is_none());

        let made = make(Part::Frame, &[png(100, 50, [200, 0, 0, 255])], None).unwrap();
        let frame = drawn(&made.still.unwrap());
        assert_eq!(frame.dimensions(), (288, 288));
        assert_eq!(frame.get_pixel(144, 10)[3], 0);
        assert_eq!(frame.get_pixel(4, 144)[3], 255);
    }

    #[test]
    fn frames_a_peko_draws_become_one_that_moves_and_one_that_stands_still() {
        let files: Vec<_> = (0..36).map(ring).collect();
        let made = make(Part::Frame, &files, Some(3.0)).unwrap();
        let still = made.still.unwrap();
        assert!(still.len() <= 60 * KIB, "{}", still.len());
        assert_eq!(drawn(&still).get_pixel(144, 144)[3], 0, "the face shows");
        let moving = made.moving.unwrap();
        assert!(moving.len() <= 400 * KIB, "{}", moving.len());
        let frames = frames_of(&moving);
        assert_eq!(frames.len(), 36);
        let ms: u32 = frames.iter().map(|f| f.delay().numer_denom_ms().0).sum();
        assert!((2900..=3000).contains(&ms), "{ms}");
    }

    #[test]
    fn a_long_gif_is_shortened_and_an_effect_plays_once() {
        let mut gif = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut gif);
            for k in 0..60u8 {
                let image =
                    RgbaImage::from_fn(90, 120, |x, y| image::Rgba([k * 4, x as u8, y as u8, 255]));
                encoder
                    .encode_frame(image::Frame::from_parts(
                        image,
                        0,
                        0,
                        image::Delay::from_numer_denom_ms(100, 1),
                    ))
                    .unwrap();
            }
        }
        let moving = make(Part::Effect, &[gif], None).unwrap();
        assert!(moving.still.is_none());
        let moving = moving.moving.unwrap();
        let frames = frames_of(&moving);
        assert!((2..=36).contains(&frames.len()));
        let ms: u32 = frames.iter().map(|f| f.delay().numer_denom_ms().0).sum();
        assert!(ms <= 3000, "{ms}");
        let at = moving.windows(4).position(|w| w == b"ANIM").unwrap();
        assert_eq!(moving[at + 12..at + 14], [1, 0], "the loop count");
    }

    #[test]
    fn detail_costs_quality_and_not_the_limit() {
        let mut seed = 7u32;
        let noise = RgbaImage::from_fn(1200, 480, |_, _| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let [_, r, g, b] = seed.to_be_bytes();
            image::Rgba([r / 4, g / 4, b / 4, 255])
        });
        let mut file = Cursor::new(Vec::new());
        noise.write_to(&mut file, ImageFormat::Png).unwrap();
        let made = make(Part::Banner, &[file.into_inner()], None).unwrap();
        assert!(made.still.unwrap().len() <= 300 * KIB);
    }

    /// What Peko Chat's editor offers is made as any other file is.
    #[test]
    fn the_ready_made_pictures_can_be_used() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../desktop/src/components/cards/starter");
        // The largest that move, and one of each that stand still.
        for (part, name) in [
            (Part::Frame, "frame-neon"),
            (Part::Effect, "effect-fireflies"),
            (Part::Banner, "banner-seaside"),
            (Part::Background, "background-stars"),
            (Part::Nameplate, "nameplate-sakura"),
        ] {
            let file = std::fs::read(dir.join(name).with_extension("webp")).unwrap();
            let made = make(part, &[file], None).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(made.still.is_some(), part != Part::Effect, "{name}");
            if let Some(moving) = made.moving {
                assert!(frames_of(&moving).len() >= 18, "{name}");
            }
        }
    }

    #[test]
    fn an_svg_opens_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("private.png");
        std::fs::write(&photo, png(50, 50, [255, 0, 0, 255])).unwrap();
        for href in [
            photo.display().to_string(),
            format!("file://{}", photo.display()),
        ] {
            let file = svg(
                (1200, 480),
                &format!(r#"<image href="{href}" width="1200" height="480"/>"#),
            );
            let made = make(Part::Banner, &[file], None).unwrap();
            assert!(drawn(&made.still.unwrap()).pixels().all(|p| p[3] == 0));
        }
    }

    #[test]
    fn what_cannot_be_made_is_said() {
        let still = || png(20, 20, [0, 0, 0, 255]);
        for (part, files, seconds, says) in [
            (Part::Effect, vec![still()], None, "has to move"),
            (Part::Banner, vec![still(), still()], None, "stands still"),
            (Part::Frame, vec![still(), still()], Some(4.0), "at most 3"),
            (Part::Banner, vec![b"hello".to_vec()], None, "PNG, JPEG"),
            (Part::Banner, vec![b"<svg".to_vec()], None, "SVG"),
            (Part::Banner, vec![], None, "1 to"),
        ] {
            let said = make(part, &files, seconds).unwrap_err();
            assert!(said.contains(says), "{said}");
        }
    }
}
