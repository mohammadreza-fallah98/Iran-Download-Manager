use calamine::{open_workbook_auto, Reader};
use std::collections::{hash_map::DefaultHasher, HashSet};
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::Path;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};

const MAX_INPUT_BYTES: u64 = 32 * 1024 * 1024;

pub enum Event {
    Started(usize),
    Page { page: String, result: Result<Vec<String>, String> },
    Failed(String),
    Done,
}

pub fn scan_file(path: PathBuf) -> Receiver<Event> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let pages = match read_pages(&path) {
            Ok(pages) => pages,
            Err(error) => { let _ = tx.send(Event::Failed(error)); return; }
        };
        scan_pages_into(pages, tx);
    });
    rx
}

pub fn scan_pages(pages: Vec<String>) -> Receiver<Event> {
    let (tx, rx) = channel();
    std::thread::spawn(move || scan_pages_into(pages, tx));
    rx
}

fn scan_pages_into(pages: Vec<String>, tx: Sender<Event>) {
    if tx.send(Event::Started(pages.len())).is_err() { return; }
    for page in pages {
        let result = crate::net::grab_links(&page);
        if tx.send(Event::Page { page, result }).is_err() { return; }
    }
    let _ = tx.send(Event::Done);
}

pub fn read_pages(path: &Path) -> Result<Vec<String>, String> {
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > MAX_INPUT_BYTES {
        return Err("The input file exceeds the 32 MB size limit.".into());
    }
    let mut pages = Vec::new();
    let mut seen = HashSet::new();
    let mut collect = |text: &str| {
        for token in text.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | ',')) {
            let token = token.trim_end_matches([')', ']', ';']);
            if let Ok(mut url) = url::Url::parse(token) {
                if matches!(url.scheme(), "http" | "https") {
                    url.set_fragment(None);
                    let page = url.to_string();
                    if seen.insert(page.clone()) { pages.push(page); }
                }
            }
        }
    };
    match path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "txt" | "csv" | "text" => {
            let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
            let text = if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
                let little = bytes[0] == 0xff;
                let units: Vec<u16> = bytes[2..].chunks_exact(2).map(|p| if little { u16::from_le_bytes([p[0], p[1]]) } else { u16::from_be_bytes([p[0], p[1]]) }).collect();
                String::from_utf16_lossy(&units)
            } else {
                String::from_utf8_lossy(&bytes).trim_start_matches('\u{feff}').to_string()
            };
            collect(&text);
        }
        "xlsx" | "xlsm" | "xls" | "xlsb" | "ods" => {
            let mut workbook = open_workbook_auto(path).map_err(|e| e.to_string())?;
            for sheet in workbook.sheet_names().to_owned() {
                let range = workbook.worksheet_range(&sheet).map_err(|e| e.to_string())?;
                for cell in range.cells() { collect(&cell.2.to_string()); }
                if let Ok(formulas) = workbook.worksheet_formula(&sheet) {
                    for (_, _, formula) in formulas.cells() {
                        let formula = formula.trim_start_matches('=').trim_start();
                        if formula.get(..10).is_some_and(|s| s.eq_ignore_ascii_case("HYPERLINK(")) {
                            if let Some(value) = formula.split('"').nth(1) { collect(value); }
                        }
                    }
                }
            }
            if matches!(path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str(), "xlsx" | "xlsm") {
                for target in xlsx_hyperlinks(path)? { collect(&target); }
            }
        }
        _ => return Err("Choose a text, CSV or Excel file.".into()),
    }
    if pages.is_empty() { return Err("No HTTP or HTTPS page links were found in the file.".into()); }
    Ok(pages)
}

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
                if let Some(target) = value.attr("target") { links.push(target.to_string()); }
            }
        }
    }
    Ok(links)
}

pub fn page_folder(base: &Path, page: &str) -> std::path::PathBuf {
    let mut hash = DefaultHasher::new();
    page.hash(&mut hash);
    let label = url::Url::parse(page).ok().map(|u| {
        let host = u.host_str().unwrap_or("page");
        let last = u.path_segments().and_then(|mut s| s.rfind(|v| !v.is_empty())).unwrap_or("");
        format!("{host}_{last}")
    }).unwrap_or_else(|| "page".into());
    let label: String = label.chars().take(80).map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' }).collect();
    base.join("Grabber").join(format!("page_{label}_{:08x}", hash.finish() as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_file(ext: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        std::env::temp_dir().join(format!("grabber-test-{}-{stamp}.{ext}", std::process::id()))
    }

    #[test]
    fn reads_text_and_deduplicates_pages() {
        let path = temp_file("txt");
        std::fs::write(&path, "https://example.com/a#one\nhttps://example.com/a#two\nhttps://example.com/b").unwrap();
        let pages = read_pages(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(pages, ["https://example.com/a", "https://example.com/b"]);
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
        let pages = read_pages(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(pages, ["https://example.com/a", "https://example.com/b", "https://example.com/c?x=1&y=2"]);
    }

    #[test]
    fn page_folders_are_distinct_and_inside_grabber() {
        let base = Path::new("downloads");
        let a = page_folder(base, "https://example.com/a?x=1");
        assert!(a.starts_with(base.join("Grabber")));
        assert_ne!(a, page_folder(base, "https://example.com/a?x=2"));
    }
}
