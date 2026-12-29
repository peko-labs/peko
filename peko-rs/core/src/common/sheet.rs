//! How an Excel workbook looks in a preview.
//!
//! A phone or mail preview does not calculate: it shows the value saved
//! beside each formula, and 0 where there is none. openpyxl saves none, so
//! a peko's "totals that update" read 0 on the person's phone, and a total
//! it had overwritten by mistake went unnoticed.

use std::io::Read as _;
use std::path::Path;

/// Bytes read of each part of the workbook.
const PART_MAX: u64 = 4 * 1024 * 1024;
/// Rows shown.
const ROWS: usize = 25;
/// Characters shown.
const SHOWN: usize = 700;

/// The first rows of the first sheet as a preview shows them, and what is
/// wrong with its formulas; `None` when `path` is no `.xlsx` workbook.
pub(crate) fn preview(path: &Path) -> Option<String> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path).ok()?).ok()?;
    let mut part = |name: &str| {
        let mut xml = String::new();
        zip.by_name(name)
            .ok()?
            .take(PART_MAX)
            .read_to_string(&mut xml)
            .ok()?;
        Some(xml)
    };
    let sheet = part("xl/worksheets/sheet1.xml")?;
    let shared: Vec<String> = part("xl/sharedStrings.xml")
        .map(|xml| elements(&xml, "si").map(|(_, si)| text_of(si)).collect())
        .unwrap_or_default();

    let mut rows = Vec::new();
    let mut unsaved = 0;
    for (_, row) in elements(&sheet, "row") {
        let mut cells = Vec::new();
        for (attrs, cell) in elements(row, "c") {
            let value = elements(cell, "v").next().map(|(_, v)| unescape(v));
            let formula = elements(cell, "f").next().map(|(_, f)| unescape(f));
            let empty = value.as_deref().unwrap_or_default().is_empty();
            cells.push(match (value, formula) {
                (_, Some(formula)) if empty => {
                    unsaved += 1;
                    format!("0 (={formula})")
                }
                (Some(value), Some(formula)) => format!("{value} (={formula})"),
                (Some(value), None) if attrs.contains("t=\"s\"") => value
                    .parse::<usize>()
                    .ok()
                    .and_then(|i| shared.get(i).cloned())
                    .unwrap_or(value),
                (Some(value), None) => value,
                (None, _) => text_of(cell),
            });
        }
        if rows.len() < ROWS && cells.iter().any(|c| !c.is_empty()) {
            rows.push(cells.join(" | "));
        }
    }
    let mut shown: String = rows.join("\n").chars().take(SHOWN).collect();
    if unsaved > 0 {
        shown.push_str(&format!(
            "\n({unsaved} formulas have no saved value, so a phone preview shows 0 there until \
             Excel opens the file. Write it with XlsxWriter, which takes the value too: \
             write_formula(cell, formula, format, value).)"
        ));
    }
    Some(shown)
}

/// The attributes and content of each `<name>` element in `xml`, in order.
/// Enough for the few flat elements a sheet is made of.
fn elements<'a>(xml: &'a str, name: &'a str) -> impl Iterator<Item = (&'a str, &'a str)> {
    let (open, close) = (format!("<{name}"), format!("</{name}>"));
    let mut rest = xml;
    std::iter::from_fn(move || loop {
        rest = &rest[rest.find(&open)? + open.len()..];
        // `<c` is also how `<col` and `<cols` begin.
        if !rest.starts_with([' ', '>', '/', '\n', '\r', '\t']) {
            continue;
        }
        let (attrs, after) = rest.split_once('>')?;
        rest = after;
        if let Some(attrs) = attrs.strip_suffix('/') {
            return Some((attrs, ""));
        }
        let (content, after) = rest.split_once(&close)?;
        rest = after;
        return Some((attrs, content));
    })
}

/// The text of a string element: its `<t>` runs together.
fn text_of(xml: &str) -> String {
    elements(xml, "t").map(|(_, t)| unescape(t)).collect()
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// A workbook with `rows` as its first sheet's rows, in XML.
#[cfg(test)]
pub(crate) fn sample(rows: &str, strings: &str) -> Vec<u8> {
    use std::io::Write as _;
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    for (name, xml) in [
        (
            "xl/worksheets/sheet1.xml",
            format!(
                "<worksheet><cols><col min=\"1\"/></cols><sheetData>{rows}</sheetData></worksheet>"
            ),
        ),
        ("xl/sharedStrings.xml", format!("<sst>{strings}</sst>")),
    ] {
        zip.start_file(name, options).unwrap();
        zip.write_all(xml.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(rows: &str, strings: &str) -> Option<String> {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), sample(rows, strings)).unwrap();
        preview(file.path())
    }

    #[test]
    fn a_sheet_reads_as_its_preview_shows_it() {
        let shown = of(
            r#"<row r="1"><c r="A1" t="s"><v>1</v></c><c r="B1" s="2"/><c r="C1"><v>85000</v></c></row>
               <row r="2"><c r="A2" t="inlineStr"><is><t>Total</t></is></c><c r="B2"><f>SUM(C1:C1)</f><v></v></c></row>
               <row r="3"><c r="A3"><f>IF(C1&lt;1,&quot;a&quot;,2)</f><v>2</v></c></row>"#,
            "<si><t>Food</t></si><si><r><t>Rent &amp; </t></r><r><t>家賃</t></r></si>",
        )
        .unwrap();
        assert!(
            shown.starts_with(
                "Rent & 家賃 |  | 85000\nTotal | 0 (=SUM(C1:C1))\n2 (=IF(C1<1,\"a\",2))\n(1 formulas"
            ),
            "{shown}"
        );
    }

    #[test]
    fn a_sheet_with_saved_values_has_no_warning_and_other_files_no_preview() {
        let shown = of(r#"<row><c><f>1+1</f><v>2</v></c></row>"#, "").unwrap();
        assert_eq!(shown, "2 (=1+1)");
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "PK not a zip").unwrap();
        assert_eq!(preview(file.path()), None);
    }
}
