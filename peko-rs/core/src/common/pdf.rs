//! The text of a PDF, for `Read` and `Fetch`, and for `Read` the picture
//! that a scanned page is. It comes out here, so every model can read one
//! and nothing needs to be installed.

/// Stop taking pages once their text is this long.
const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;

/// How long a file may take before it is given up on.
const TIME: std::time::Duration = std::time::Duration::from_secs(30);

/// The longer side of a scanned page that has to be made smaller: enough
/// for the print on an A4 sheet.
const LONGEST_SIDE: u32 = 2000;

/// Whether `bytes` begin as a PDF does.
pub(crate) fn is_pdf(bytes: &[u8]) -> bool {
    bytes.starts_with(b"%PDF-")
}

/// The text of the PDF `bytes`, each page under a `--- page N of M ---`
/// line. The error says why there is none, for the model to read.
pub(crate) async fn text(bytes: Vec<u8>) -> Result<String, String> {
    // The library reads files anyone may have made: a panic in it is that
    // file's failure, which `spawn_blocking` reports.
    match tokio::time::timeout(TIME, tokio::task::spawn_blocking(move || extract(bytes))).await {
        Ok(Ok(text)) => text,
        Ok(Err(_)) => Err("this PDF is damaged and its text could not be read".into()),
        Err(_) => Err("this PDF took too long to read".into()),
    }
}

/// A page that is a picture, as a scanner makes them.
pub(crate) struct Scan {
    pub(crate) picture: Vec<u8>,
    pub(crate) mime: &'static str,
    /// How many pages the PDF has.
    pub(crate) pages: usize,
}

/// The largest picture on `page` (from 1) of the PDF `bytes`, which on a
/// scan is the page itself.
pub(crate) async fn scan(bytes: Vec<u8>, page: usize) -> Result<Scan, String> {
    match tokio::time::timeout(
        TIME,
        tokio::task::spawn_blocking(move || picture(bytes, page)),
    )
    .await
    {
        Ok(Ok(scan)) => scan,
        Ok(Err(_)) => Err("this PDF is damaged and its pages could not be shown".into()),
        Err(_) => Err("this PDF took too long to show".into()),
    }
}

fn picture(bytes: Vec<u8>, page: usize) -> Result<Scan, String> {
    use pdf_oxide::extractors::ImageData;
    let failed = |e: pdf_oxide::Error| format!("this PDF could not be read: {e}");
    let doc = pdf_oxide::PdfDocument::from_bytes(bytes).map_err(failed)?;
    let pages = doc.page_count().map_err(failed)?;
    if page == 0 || page > pages {
        return Err(format!("no page {page}: this PDF has {pages}"));
    }
    let image = doc
        .extract_images(page - 1)
        .map_err(failed)?
        .into_iter()
        .max_by_key(|image| u64::from(image.width()) * u64::from(image.height()))
        .ok_or_else(|| format!("page {page} of {pages} is blank: no text and no picture"))?;
    // Clockwise, as the page is shown: a phone often stores it sideways.
    let turned = doc
        .get_page_rotation(page - 1)
        .map_err(failed)?
        .rem_euclid(360);
    // A scanner's own JPEG goes on as it is.
    let fits = peko_message::media::MediaKind::Image.max_block_bytes();
    if let ImageData::Jpeg(jpeg) = image.data() {
        if turned == 0 && jpeg.len() as u64 <= fits {
            return Ok(Scan {
                picture: jpeg.clone(),
                mime: "image/jpeg",
                pages,
            });
        }
    }
    let decoded = match image.data() {
        ImageData::Jpeg(jpeg) => image::load_from_memory(jpeg),
        ImageData::Raw { .. } => image::load_from_memory(&image.to_png_bytes().map_err(failed)?),
    }
    .map_err(|e| format!("the picture on page {page} could not be read: {e}"))?;
    let upright = match turned {
        90 => decoded.rotate90(),
        180 => decoded.rotate180(),
        270 => decoded.rotate270(),
        _ => decoded,
    };
    // `thumbnail` would also make a small one larger.
    let small = if upright.width().max(upright.height()) > LONGEST_SIDE {
        upright.thumbnail(LONGEST_SIDE, LONGEST_SIDE)
    } else {
        upright
    }
    .to_rgb8();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85)
        .encode_image(&small)
        .map_err(|e| format!("the picture on page {page} could not be shown: {e}"))?;
    Ok(Scan {
        picture: jpeg,
        mime: "image/jpeg",
        pages,
    })
}

fn extract(bytes: Vec<u8>) -> Result<String, String> {
    let failed = |e: pdf_oxide::Error| format!("this PDF could not be read: {e}");
    let doc = pdf_oxide::PdfDocument::from_bytes(bytes).map_err(failed)?;
    let pages = doc.page_count().map_err(failed)?;
    let mut out = String::new();
    let mut empty = 0usize;
    for page in 0..pages {
        if out.len() > MAX_TEXT_BYTES {
            out.push_str(&format!("--- pages {} to {pages} left out ---\n", page + 1));
            break;
        }
        out.push_str(&format!("--- page {} of {pages} ---\n", page + 1));
        // Words joined here, not `extract_text`: that drops the space
        // between Japanese and a number, so a table's cells run together.
        let lines = match doc.extract_text_lines(page) {
            Ok(lines) => lines,
            Err(e) => {
                out.push_str(&format!("(this page could not be read: {e})\n"));
                continue;
            }
        };
        let before = out.len();
        for line in lines {
            let words: Vec<&str> = line.words.iter().map(|w| w.text.trim()).collect();
            let line = words.join(" ");
            if !line.trim().is_empty() {
                out.push_str(line.trim());
                out.push('\n');
            }
        }
        if out.len() == before {
            empty += 1;
            out.push_str("(no text on this page: blank, or a picture)\n");
        }
    }
    if empty == pages {
        return Err(format!(
            "this PDF has {pages} page(s) and no text in it: its pages are pictures, as a \
             scanner makes them, which this tool cannot show"
        ));
    }
    Ok(out)
}

/// A PDF with one line of text on each page, in the Japanese encoding that
/// names its characters without carrying a font.
#[cfg(test)]
pub(crate) fn sample(pages: &[&str]) -> Vec<u8> {
    let kids: Vec<String> = (0..pages.len())
        .map(|i| format!("{} 0 R", 6 + 2 * i))
        .collect();
    let mut objects = vec![
        "<</Type/Catalog/Pages 2 0 R>>".to_string(),
        format!(
            "<</Type/Pages/Kids[{}]/Count {}>>",
            kids.join(" "),
            pages.len()
        ),
        "<</Type/Font/Subtype/Type0/BaseFont/HeiseiKakuGo-W5/Encoding/UniJIS-UTF16-H\
         /DescendantFonts[4 0 R]>>"
            .into(),
        "<</Type/Font/Subtype/CIDFontType0/BaseFont/HeiseiKakuGo-W5/CIDSystemInfo\
         <</Registry(Adobe)/Ordering(Japan1)/Supplement 2>>/FontDescriptor 5 0 R/DW 1000>>"
            .into(),
        "<</Type/FontDescriptor/FontName/HeiseiKakuGo-W5/Flags 4/FontBBox[0 -200 1000 900]\
         /ItalicAngle 0/Ascent 800/Descent -200/CapHeight 700/StemV 80>>"
            .into(),
    ];
    for (i, line) in pages.iter().enumerate() {
        let hex = line
            .encode_utf16()
            .fold(String::new(), |hex, unit| hex + &format!("{unit:04x}"));
        let stream = if line.is_empty() {
            String::new()
        } else {
            format!("BT /F1 24 Tf 50 700 Td <{hex}> Tj ET")
        };
        objects.push(format!(
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 595 842]/Contents {} 0 R\
             /Resources<</Font<</F1 3 0 R>>>>>>",
            7 + 2 * i
        ));
        objects.push(format!(
            "<</Length {}>>stream\n{stream}\nendstream",
            stream.len()
        ));
    }
    assemble(objects.into_iter().map(String::into_bytes).collect())
}

/// A PDF as a scanner makes it: on each page, to be shown turned by
/// `rotate`, one 64×32 picture, black on its left half, and no text.
#[cfg(test)]
pub(crate) fn sample_scan(pages: usize, rotate: u32) -> Vec<u8> {
    let mut jpeg = Vec::new();
    let half_black =
        image::GrayImage::from_fn(64, 32, |x, _| image::Luma([if x < 32 { 0 } else { 255 }]));
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode_image(&half_black)
        .unwrap();
    let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", 5 + i)).collect();
    let mut picture = format!(
        "<</Type/XObject/Subtype/Image/Width 64/Height 32/ColorSpace/DeviceGray\
         /BitsPerComponent 8/Filter/DCTDecode/Length {}>>stream\n",
        jpeg.len()
    )
    .into_bytes();
    picture.extend(jpeg);
    picture.extend(b"\nendstream");
    let draw = "q 595 0 0 842 0 0 cm /Im0 Do Q";
    let mut objects = vec![
        b"<</Type/Catalog/Pages 2 0 R>>".to_vec(),
        format!("<</Type/Pages/Kids[{}]/Count {pages}>>", kids.join(" ")).into_bytes(),
        picture,
        format!("<</Length {}>>stream\n{draw}\nendstream", draw.len()).into_bytes(),
    ];
    for _ in 0..pages {
        objects.push(
            format!(
                "<</Type/Page/Parent 2 0 R/Rotate {rotate}/MediaBox[0 0 595 842]/Contents 4 0 R\
                 /Resources<</XObject<</Im0 3 0 R>>>>>>"
            )
            .into_bytes(),
        );
    }
    assemble(objects)
}

#[cfg(test)]
fn assemble(objects: Vec<Vec<u8>>) -> Vec<u8> {
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = String::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push_str(&format!("{:010} 00000 n \n", pdf.len()));
        pdf.extend(format!("{} 0 obj", i + 1).bytes());
        pdf.extend(object);
        pdf.extend(b"endobj\n");
    }
    let (size, xref) = (objects.len() + 1, pdf.len());
    pdf.extend(
        format!(
            "xref\n0 {size}\n0000000000 65535 f \n{offsets}trailer<</Size {size}/Root 1 0 R>>\n\
             startxref\n{xref}\n%%EOF"
        )
        .bytes(),
    );
    pdf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn each_page_is_read_under_its_number() {
        let text = text(sample(&["領収書 合計 8,349円", "", "Thank you"]))
            .await
            .unwrap();
        assert_eq!(
            text,
            "--- page 1 of 3 ---\n領収書 合計 8,349円\n--- page 2 of 3 ---\n\
             (no text on this page: blank, or a picture)\n--- page 3 of 3 ---\nThank you\n"
        );
    }

    #[tokio::test]
    async fn a_pdf_without_text_says_so() {
        let error = text(sample(&["", ""])).await.unwrap_err();
        assert!(error.contains("no text in it"), "{error}");
        let error = text(b"%PDF-1.7".to_vec()).await.unwrap_err();
        assert!(error.contains("this PDF"), "{error}");
    }
}
