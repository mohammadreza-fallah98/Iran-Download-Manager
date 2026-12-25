//! Reads the links of a text, CSV, HTML or spreadsheet file, and of pasted text.

use calamine::{open_workbook_auto, Reader};
use std::collections::HashSet;
use std::io::Read;
use std::path::Path;

const MAX_INPUT_BYTES: u64 = 32 * 1024 * 1024;
const SCHEMES: [&str; 4] = ["http://", "https://", "ftp://", "www."];

/// Extensions accepted by the file dialog and by drag and drop.
pub const INPUT_EXTENSIONS: [&str; 12] = ["txt", "text", "csv", "md", "htm", "html", "log", "xlsx", "xlsm", "xls", "xlsb", "ods"];

#[derive(Default)]
struct Links {
    list: Vec<String>,
    seen: HashSet<String>,
}

impl Links {
    fn collect(&mut self, text: &str) {
        for token in text.split(|c: char| c.is_whitespace() || matches!(c, '"' | '<' | '>' | '|' | '`' | '،')) {
            for piece in split_joined(token) {
                self.add(piece);
            }
        }
    }

    fn add(&mut self, piece: &str) {
        let lower = piece.to_ascii_lowercase();
        let Some(at) = SCHEMES.iter().filter_map(|s| lower.find(s)).min() else { return };
        let mut text = piece[at..].trim_end_matches(['.', ',', ';', ':', '!', '?', '\'']).to_string();
        // "(see http://a.com/x)" loses the bracket, "http://a.com/x_(1)" keeps it
        for (open, close) in [('(', ')'), ('[', ']'), ('{', '}')] {
            while text.ends_with(close) && text.matches(close).count() > text.matches(open).count() {
                text.pop();
            }
        }
        if text.to_ascii_lowercase().starts_with("www.") {
            text = format!("https://{text}");
        }
        let Ok(mut url) = url::Url::parse(&text) else { return };
        let real_host = url.host_str().is_some_and(|h| h.contains('.') || h == "localhost");
        if !matches!(url.scheme(), "http" | "https" | "ftp") || !real_host {
            return;
        }
        url.set_fragment(None);
        let link = url.to_string();
        if self.seen.insert(link.clone()) {
            self.list.push(link);
        }
    }
}

/// Splits "http://a,http://b" but keeps commas that belong to one address.
fn split_joined(token: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    for (i, c) in token.char_indices() {
        if matches!(c, ',' | ';') {
            let rest = token[i + 1..].to_ascii_lowercase();
            if SCHEMES.iter().any(|s| rest.starts_with(s)) {
                parts.push(&token[start..i]);
                start = i + 1;
            }
        }
    }
    parts.push(&token[start..]);
    parts
}

/// The cells of one CSV line; quoted cells may hold separators.
fn csv_fields(line: &str) -> Vec<String> {
    let mut fields = vec![String::new()];
    let mut quoted = false;
    for c in line.chars() {
        match c {
            '"' => quoted = !quoted,
            ',' | ';' | '\t' if !quoted => fields.push(String::new()),
            _ => {
                if let Some(field) = fields.last_mut() {
                    field.push(c);
                }
            }
        }
    }
    fields
}

/// Every different link in free text, in order of appearance.
pub fn parse_links(text: &str) -> Vec<String> {
    let mut links = Links::default();
    links.collect(text);
    links.list
}

fn decode_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        let little = bytes[0] == 0xff;
        let units: Vec<u16> = bytes[2..].chunks_exact(2).map(|p| if little { u16::from_le_bytes([p[0], p[1]]) } else { u16::from_be_bytes([p[0], p[1]]) }).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).trim_start_matches('\u{feff}').to_string()
    }
}

pub fn read_links(path: &Path) -> Result<Vec<String>, String> {
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > MAX_INPUT_BYTES {
        return Err("The input file exceeds the 32 MB size limit.".into());
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let mut links = Links::default();
    match ext.as_str() {
        "xlsx" | "xlsm" | "xls" | "xlsb" | "ods" => {
            let mut workbook = open_workbook_auto(path).map_err(|e| e.to_string())?;
            for sheet in workbook.sheet_names().to_owned() {
                let range = workbook.worksheet_range(&sheet).map_err(|e| e.to_string())?;
                for cell in range.cells() {
                    links.collect(&cell.2.to_string());
                }
                if let Ok(formulas) = workbook.worksheet_formula(&sheet) {
                    for (_, _, formula) in formulas.cells() {
                        let formula = formula.trim_start_matches('=').trim_start();
                        if formula.get(..10).is_some_and(|s| s.eq_ignore_ascii_case("HYPERLINK(")) {
                            if let Some(value) = formula.split('"').nth(1) {
                                links.collect(value);
                            }
                        }
                    }
                }
            }
            if matches!(ext.as_str(), "xlsx" | "xlsm") {
                for target in xlsx_hyperlinks(path)? {
                    links.collect(&target);
                }
            }
        }
        "csv" => {
            let text = decode_text(&std::fs::read(path).map_err(|e| e.to_string())?);
            for line in text.lines() {
                for field in csv_fields(line) {
                    links.collect(&field);
                }
            }
        }
        "txt" | "text" | "md" | "htm" | "html" | "log" => {
            links.collect(&decode_text(&std::fs::read(path).map_err(|e| e.to_string())?));
        }
        _ => return Err("Choose a text, CSV or Excel file.".into()),
    }
    if links.list.is_empty() {
        return Err("No links were found in the file.".into());
    }
    Ok(links.list)
}

/// Links attached to cells are stored next to the sheet, not in the cell text.
fn xlsx_hyperlinks(path: &Path) -> Result<Vec<String>, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    let names: Vec<_> = archive.file_names()
        .filter(|name| name.starts_with("xl/worksheets/_rels/") && name.ends_with(".rels"))
        .map(str::to_string).collect();
    let selector = scraper::Selector::parse("relationship").unwrap();
    let mut links = Vec::new();
    for name in names {
        let entry = archive.by_name(&name).map_err(|e| e.to_string())?;
        let mut xml = String::new();
        entry.take(2 * 1024 * 1024).read_to_string(&mut xml).map_err(|e| e.to_string())?;
        let document = scraper::Html::parse_fragment(&xml);
        for element in document.select(&selector) {
            let value = element.value();
            if value.attr("type").is_some_and(|t| t.ends_with("/hyperlink")) {
                if let Some(target) = value.attr("target") {
                    links.push(target.to_string());
                }
            }
        }
    }
    Ok(links)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_file(ext: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        std::env::temp_dir().join(format!("grabber-test-{}-{stamp}.{ext}", std::process::id()))
    }

    #[test]
    fn reads_text_and_deduplicates_pages() {
        let path = temp_file("txt");
        std::fs::write(&path, "https://example.com/a#one\nhttps://example.com/a#two\nhttps://example.com/b").unwrap();
        let pages = read_links(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(pages, ["https://example.com/a", "https://example.com/b"]);
    }

    #[test]
    fn keeps_commas_and_brackets_that_belong_to_an_address() {
        let text = "(https://a.com/w_200,h_100/x.jpg), https://a.com/f_(1).zip;https://a.com/g.zip www.b.com/page. link:http://c.com/d!";
        assert_eq!(parse_links(text), [
            "https://a.com/w_200,h_100/x.jpg", "https://a.com/f_(1).zip", "https://a.com/g.zip", "https://www.b.com/page", "http://c.com/d",
        ]);
        assert!(parse_links("no links, only words and http://broken").is_empty());
    }

    #[test]
    fn reads_the_link_columns_of_a_csv_file() {
        let path = temp_file("csv");
        std::fs::write(&path, "name,url,size\nfirst,https://a.com/1.zip,10\n\"second\",\"https://a.com/2,b.zip\",20\n").unwrap();
        let links = read_links(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(links, ["https://a.com/1.zip", "https://a.com/2,b.zip"]);
    }

    #[test]
    fn reads_excel_cells_and_hyperlink_formulas() {
        use std::io::Write;
        let path = temp_file("xlsx");
        let file = std::fs::File::create(&path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        for (name, body) in [
            ("xl/workbook.xml", r#"<workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#),
            ("xl/_rels/workbook.xml.rels", r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#),
            ("xl/worksheets/sheet1.xml", r#"<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>https://example.com/a</t></is></c><c r="B1"><f>HYPERLINK("https://example.com/b","Page")</f><v>0</v></c></row></sheetData></worksheet>"#),
            ("xl/worksheets/_rels/sheet1.xml.rels", r#"<Relationships><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com/c?x=1&amp;y=2" TargetMode="External"/></Relationships>"#),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(body.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let pages = read_links(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(pages, ["https://example.com/a", "https://example.com/b", "https://example.com/c?x=1&y=2"]);
    }
}
