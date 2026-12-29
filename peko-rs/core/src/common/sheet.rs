//! Excel workbooks a peko sends: their formulas calculated, and how they
//! look in a preview.
//!
//! A phone or mail preview does not calculate: it shows the value saved
//! beside each formula, and 0 where there is none. openpyxl saves none, so
//! a peko's "totals that update" read 0 on the person's phone. Asked to save
//! the values itself, a peko saved the ones it had worked out in its head,
//! and they were wrong.

use std::io::{Read as _, Write as _};
use std::path::Path;
use std::sync::LazyLock;

use ironcalc::base::cell::CellValue;
use regex::{Captures, Regex};

/// A workbook larger than this, unpacked, is sent as it is.
const CALCULATED_MAX: u64 = 32 * 1024 * 1024;
/// Rows shown.
const ROWS: usize = 25;
/// Characters shown.
const SHOWN: usize = 700;

/// The workbook at `path` with the value of every formula calculated and
/// saved beside it; nothing else in it changes. `None` when `path` is no
/// `.xlsx` workbook, has no formula, or cannot be calculated.
pub(crate) fn calculate(path: &Path) -> Option<Vec<u8>> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path).ok()?).ok()?;
    let mut size = 0;
    for i in 0..zip.len() {
        size += zip.by_index_raw(i).ok()?.size();
    }
    if size > CALCULATED_MAX {
        return None;
    }
    let sheets: Vec<(String, String)> = sheet_parts(&mut zip)?
        .into_iter()
        .map(|name| part(&mut zip, &name).map(|xml| (name, xml)))
        .collect::<Option<_>>()?;
    if !sheets.iter().any(|(_, xml)| FORMULA.is_match(xml)) {
        return None;
    }
    let mut model = ironcalc::import::load_from_xlsx(path.to_str()?, "en", "UTC", "en").ok()?;
    model.evaluate();

    let mut out = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for i in 0..zip.len() {
        let file = zip.by_index_raw(i).ok()?;
        let own = file.name().ok()?.into_owned();
        let Some(at) = sheets.iter().position(|(name, _)| *name == own) else {
            out.raw_copy_file(file).ok()?;
            continue;
        };
        let sheet = u32::try_from(at).ok()?;
        let xml = with_values(&sheets[at].1, |row, column| {
            model.get_cell_value_by_index(sheet, row, column).ok()
        });
        let options = zip::write::SimpleFileOptions::default();
        out.start_file(sheets[at].0.as_str(), options).ok()?;
        out.write_all(xml.as_bytes()).ok()?;
    }
    Some(out.finish().ok()?.into_inner())
}

type Archive = zip::ZipArchive<std::fs::File>;

fn part(zip: &mut Archive, name: &str) -> Option<String> {
    let mut xml = String::new();
    zip.by_name(name)
        .ok()?
        .take(CALCULATED_MAX)
        .read_to_string(&mut xml)
        .ok()?;
    Some(xml)
}

/// The names of the sheets' parts, in the workbook's order.
fn sheet_parts(zip: &mut Archive) -> Option<Vec<String>> {
    let (book, rels) = (
        part(zip, "xl/workbook.xml")?,
        part(zip, "xl/_rels/workbook.xml.rels")?,
    );
    elements(&book, "sheet")
        .map(|(sheet, _)| {
            let id = attribute(sheet, ":id")?;
            let (rel, _) = elements(&rels, "Relationship")
                .find(|(rel, _)| attribute(rel, " Id") == Some(id))?;
            let target = attribute(rel, " Target")?;
            Some(match target.strip_prefix('/') {
                Some(whole) => whole.to_string(),
                None => format!("xl/{target}"),
            })
        })
        .collect()
}

/// The value of the attribute whose name ends in `name`.
fn attribute<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    let (_, rest) = attrs.split_once(&format!("{name}=\""))?;
    rest.split_once('"').map(|(value, _)| value)
}

static CELL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<c( [^>]*[^>/])>(.*?)</c>").expect("a valid pattern"));
static FORMULA: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<f(?: [^>]*)?(?:/>|>.*?</f>)").expect("a valid pattern"));

/// `xml` with the value of each formula's cell taken from `value_at` (row
/// and column from 1).
fn with_values(xml: &str, value_at: impl Fn(i32, i32) -> Option<CellValue>) -> String {
    let cell = |c: &Captures| -> Option<String> {
        let (attrs, content) = (&c[1], &c[2]);
        let formula = FORMULA.find(content)?.as_str();
        let (row, column) = place(attribute(attrs, " r")?)?;
        let (kind, value) = match value_at(row, column)? {
            CellValue::None => return None,
            CellValue::Number(n) => ("", n.to_string()),
            CellValue::Boolean(b) => (" t=\"b\"", u8::from(b).to_string()),
            // Not calculated: what was saved, if anything, stays.
            CellValue::String(s)
                if ["#NAME?", "#ERROR!", "#N/IMPL!", "#CIRC!"].contains(&s.as_str()) =>
            {
                return None
            }
            CellValue::String(s)
                if ["#REF!", "#VALUE!", "#DIV/0!", "#N/A", "#NUM!", "#NULL!"]
                    .contains(&s.as_str()) =>
            {
                (" t=\"e\"", s)
            }
            CellValue::String(s) => (" t=\"str\"", escape(&s)),
        };
        let attrs = match attribute(attrs, " t") {
            Some(old) => attrs.replacen(&format!(" t=\"{old}\""), "", 1),
            None => attrs.to_string(),
        };
        Some(format!("<c{attrs}{kind}>{formula}<v>{value}</v></c>"))
    };
    CELL.replace_all(xml, |c: &Captures| {
        cell(c).unwrap_or_else(|| c[0].to_string())
    })
    .into_owned()
}

/// Row and column of a cell's name: `B3` is (3, 2).
fn place(name: &str) -> Option<(i32, i32)> {
    let digits = name.find(|c: char| c.is_ascii_digit())?;
    let mut column = 0i32;
    for letter in name[..digits].bytes() {
        let n = i32::from(letter.checked_sub(b'A').filter(|n| *n < 26)?) + 1;
        column = column.checked_mul(26)?.checked_add(n)?;
    }
    Some((name[digits..].parse().ok()?, column))
}

/// The first rows of the first sheet as a preview shows them, with the
/// formulas; `None` when `path` is no `.xlsx` workbook.
pub(crate) fn preview(path: &Path) -> Option<String> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path).ok()?).ok()?;
    let first = sheet_parts(&mut zip)?.into_iter().next()?;
    let sheet = part(&mut zip, &first)?;
    let shared: Vec<String> = part(&mut zip, "xl/sharedStrings.xml")
        .map(|xml| elements(&xml, "si").map(|(_, si)| text_of(si)).collect())
        .unwrap_or_default();

    let mut rows = Vec::new();
    for (_, row) in elements(&sheet, "row") {
        let mut cells = Vec::new();
        for (attrs, cell) in elements(row, "c") {
            let value = elements(cell, "v").next().map(|(_, v)| unescape(v));
            let formula = elements(cell, "f").next().map(|(_, f)| unescape(f));
            let empty = value.as_deref().unwrap_or_default().is_empty();
            cells.push(match (value, formula) {
                (_, Some(formula)) if empty => format!("0 (={formula})"),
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
    Some(rows.join("\n").chars().take(SHOWN).collect())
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

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// A workbook as openpyxl or XlsxWriter write one: one sheet of `rows`, in
/// XML, and `strings` as the shared strings.
#[cfg(test)]
pub(crate) fn sample(rows: &str, strings: &str) -> Vec<u8> {
    const MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
    const DOC: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    const PKG: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, xml) in [
        (
            "_rels/.rels",
            format!(
                r#"<Relationships xmlns="{PKG}"><Relationship Id="rId1" Type="{DOC}/officeDocument" Target="xl/workbook.xml"/></Relationships>"#
            ),
        ),
        (
            "xl/workbook.xml",
            format!(
                r#"<workbook xmlns="{MAIN}" xmlns:r="{DOC}"><sheets><sheet name="Costs" sheetId="1" r:id="rId1"/></sheets></workbook>"#
            ),
        ),
        (
            "xl/_rels/workbook.xml.rels",
            format!(
                r#"<Relationships xmlns="{PKG}"><Relationship Id="rId1" Type="{DOC}/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="{DOC}/styles" Target="styles.xml"/><Relationship Id="rId3" Type="{DOC}/sharedStrings" Target="sharedStrings.xml"/></Relationships>"#
            ),
        ),
        (
            "xl/styles.xml",
            format!(
                r#"<styleSheet xmlns="{MAIN}"><fonts count="1"><font><sz val="11"/><name val="Calibri"/></font></fonts><fills count="1"><fill><patternFill patternType="none"/></fill></fills><borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders><cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs><cellXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/></cellXfs><cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>"#
            ),
        ),
        (
            "xl/worksheets/sheet1.xml",
            format!(
                r#"<worksheet xmlns="{MAIN}"><cols><col min="1" max="1" width="20"/></cols><sheetData>{rows}</sheetData></worksheet>"#
            ),
        ),
        (
            "xl/sharedStrings.xml",
            format!(r#"<sst xmlns="{MAIN}">{strings}</sst>"#),
        ),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(xml.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(rows: &str, strings: &str) -> tempfile::NamedTempFile {
        let file = tempfile::Builder::new().suffix(".xlsx").tempfile().unwrap();
        std::fs::write(file.path(), sample(rows, strings)).unwrap();
        file
    }

    #[test]
    fn a_sheet_reads_as_its_preview_shows_it() {
        let file = file(
            r#"<row r="1"><c r="A1" t="s"><v>1</v></c><c r="B1" s="0"/><c r="C1"><v>85000</v></c></row>
               <row r="2"><c r="A2" t="inlineStr"><is><t>Total</t></is></c><c r="B2"><f>SUM(C1:C1)</f><v></v></c></row>
               <row r="3"><c r="A3"><f>IF(C1&lt;1,&quot;a&quot;,2)</f><v>2</v></c></row>"#,
            "<si><t>Food</t></si><si><r><t>Rent &amp; </t></r><r><t>家賃</t></r></si>",
        );
        assert_eq!(
            preview(file.path()).unwrap(),
            "Rent & 家賃 |  | 85000\nTotal | 0 (=SUM(C1:C1))\n2 (=IF(C1<1,\"a\",2))"
        );
    }

    /// Values a formula lacks are filled in, wrong ones are corrected, and
    /// one that cannot be calculated keeps what it had.
    #[test]
    fn formulas_are_calculated_and_their_values_saved() {
        let file = file(
            r#"<row r="1"><c r="A1"><v>27000</v></c><c r="B1"><v>27500</v></c></row>
               <row r="2"><c r="A2" s="0"><f>A1-B1</f><v>-1000</v></c><c r="B2"><f>SUM(A1:B1)</f><v/></c></row>
               <row r="3"><c r="A3" t="str"><f>IF(A2&lt;0,&quot;owes &amp; pays&quot;,&quot;&quot;)</f></c><c r="B3"><f>A1/0</f></c><c r="C3"><f>NOSUCH(1)</f><v>7</v></c></row>"#,
            "",
        );
        std::fs::write(file.path(), calculate(file.path()).unwrap()).unwrap();
        assert_eq!(
            preview(file.path()).unwrap(),
            "27000 | 27500\n-500 (=A1-B1) | 54500 (=SUM(A1:B1))\n\
             owes & pays (=IF(A2<0,\"owes & pays\",\"\")) | #DIV/0! (=A1/0) | 7 (=NOSUCH(1))"
        );
        assert!(calculate(file.path()).is_some(), "it still opens");
    }

    #[test]
    fn a_file_that_is_no_workbook_is_left_alone() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "PK not a zip").unwrap();
        assert_eq!(calculate(file.path()), None);
        assert_eq!(preview(file.path()), None);
    }

    #[test]
    fn a_cells_name_is_a_row_and_a_column() {
        assert_eq!(place("B3"), Some((3, 2)));
        assert_eq!(place("AA10"), Some((10, 27)));
        assert_eq!(place("$A$1"), None);
    }
}
