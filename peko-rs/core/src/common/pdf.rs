//! The text of a PDF, for `Read` and `Fetch`. It comes out here, so every
//! model can read one and nothing needs to be installed.

/// Stop taking pages once their text is this long.
const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;

/// How long a file may take before it is given up on.
const TIME: std::time::Duration = std::time::Duration::from_secs(30);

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
    let mut pdf = String::from("%PDF-1.4\n");
    let mut offsets = String::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push_str(&format!("{:010} 00000 n \n", pdf.len()));
        pdf.push_str(&format!("{} 0 obj{object}endobj\n", i + 1));
    }
    let (size, xref) = (objects.len() + 1, pdf.len());
    pdf.push_str(&format!(
        "xref\n0 {size}\n0000000000 65535 f \n{offsets}trailer<</Size {size}/Root 1 0 R>>\n\
         startxref\n{xref}\n%%EOF"
    ));
    pdf.into_bytes()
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
