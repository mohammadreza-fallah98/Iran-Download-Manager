//! Finds files on web pages. The site grabber starts from one address and follows its links to a
//! chosen depth; the link list grabber starts from every link of a file. Both use this module.

use crate::model::extension_matches;
use crate::net::{self, Page};
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

/// The file types offered as tick boxes, by category.
pub const TYPE_GROUPS: [(&str, &[&str]); 7] = [
    ("Video", &["mp4", "mkv", "avi", "mov", "webm", "wmv", "flv", "m4v", "mpg", "mpeg", "ts"]),
    ("Music", &["mp3", "m4a", "aac", "flac", "wav", "ogg", "wma"]),
    ("Documents", &["pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "csv", "epub"]),
    ("Compressed", &["zip", "rar", "7z", "tar", "gz", "bz2", "xz", "r0*"]),
    ("Programs", &["exe", "msi", "apk", "iso", "msix"]),
    ("Images", &["jpg", "jpeg", "png", "gif", "webp", "bmp", "svg"]),
    ("Web pages", &["html", "htm"]),
];

/// Extensions of addresses that are read as pages and searched for more links.
const PAGE_EXTENSIONS: [&str; 10] = ["htm", "html", "shtml", "xhtml", "php", "asp", "aspx", "jsp", "cfm", "cgi"];
const PARALLEL_PAGES: usize = 4;

/// Everything except images and web pages.
pub fn default_types() -> String {
    TYPE_GROUPS.iter().filter(|(name, _)| !matches!(*name, "Images" | "Web pages")).flat_map(|(_, list)| list.iter()).copied().collect::<Vec<_>>().join(" ")
}

/// The type box holds extensions separated by spaces or commas, with or without a dot.
pub fn parse_types(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_whitespace() || c == ',').map(|t| t.trim_start_matches(['*', '.']).to_ascii_lowercase()).filter(|t| !t.is_empty()).collect()
}

/// Lower case extension of the last path piece; a host name such as `example.com` is not a file.
pub fn extension_of(url: &str) -> String {
    let name = url::Url::parse(url).ok().and_then(|u| u.path_segments().and_then(|mut s| s.next_back().map(str::to_string))).unwrap_or_default();
    name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

fn wanted(types: &[String], ext: &str) -> bool {
    !ext.is_empty() && types.iter().any(|t| extension_matches(t, ext))
}

/// A file of a kind that is never a web page.
fn is_binary(ext: &str) -> bool {
    TYPE_GROUPS.iter().filter(|(name, _)| *name != "Web pages").any(|(_, list)| list.iter().any(|p| extension_matches(p, ext)))
}

#[derive(Clone)]
pub struct Options {
    /// Extensions to collect, as returned by `parse_types`.
    pub types: Vec<String>,
    /// How many links away from a start address to go; 0 reads only the start pages.
    pub depth: u32,
    pub subdomains: bool,
    /// Stay inside the folder of the start address.
    pub under_path: bool,
    pub max_pages: usize,
}

/// A file worth downloading.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub url: String,
    /// The name to save it under.
    pub name: String,
}

impl Found {
    fn from_url(url: String) -> Found {
        let name = net::sanitize_file_name(&net::file_name_from_url(&url));
        Found { url, name }
    }
}

pub enum Event {
    /// One address was handled. `seed` is the start address it belongs to, `queued` how many wait.
    Page { seed: usize, page: String, files: Vec<Found>, error: Option<String>, queued: usize },
    Done { limit_reached: bool },
}

/// A running search; dropping it stops the search.
pub struct Crawl {
    pub events: Receiver<Event>,
    stop: Arc<AtomicBool>,
}

impl Drop for Crawl {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

pub fn start(seeds: Vec<String>, options: Options) -> Crawl {
    let (tx, events) = channel();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    std::thread::spawn(move || run(&seeds, &options, &flag, &tx, &net::fetch_page));
    Crawl { events, stop }
}

/// Links on the same site as the start page (and, when asked, inside its folder).
fn in_scope(base: &str, link: &str, options: &Options) -> bool {
    let (Ok(base), Ok(link)) = (url::Url::parse(base), url::Url::parse(link)) else { return false };
    if !matches!(link.scheme(), "http" | "https") {
        return false;
    }
    let (Some(home), Some(host)) = (base.host_str(), link.host_str()) else { return false };
    let home = home.strip_prefix("www.").unwrap_or(home).to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(host).to_ascii_lowercase();
    if host != home && !(options.subdomains && host.ends_with(&format!(".{home}"))) {
        return false;
    }
    if !options.under_path {
        return true;
    }
    let path = base.path();
    // "/docs/index.html" and "/docs/" mean the folder /docs, and so does "/docs"
    let folder = match path.rsplit_once('/') {
        Some((dir, last)) if last.is_empty() || last.contains('.') => dir,
        _ => path,
    };
    link.path() == folder || link.path().starts_with(&format!("{}/", folder.trim_end_matches('/')))
}

struct Task {
    seed: usize,
    url: String,
    depth: u32,
}

fn run(seeds: &[String], options: &Options, stop: &AtomicBool, tx: &Sender<Event>, fetch: &(dyn Fn(&str) -> Result<Page, String> + Sync)) {
    let mut queue: VecDeque<Task> = VecDeque::new();
    let mut seen_pages: HashSet<String> = HashSet::new();
    let mut seen_files: HashSet<String> = HashSet::new();
    // where each start address really is after redirects
    let mut homes: Vec<String> = seeds.to_vec();
    for (seed, url) in seeds.iter().enumerate() {
        if seen_pages.insert(url.clone()) {
            queue.push_back(Task { seed, url: url.clone(), depth: 0 });
        }
    }
    let mut pages = 0usize;
    let mut limit_reached = false;
    while !queue.is_empty() {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let mut batch: Vec<Task> = Vec::new();
        while batch.len() < PARALLEL_PAGES {
            let Some(task) = queue.pop_front() else { break };
            let ext = extension_of(&task.url);
            let skipped = if wanted(&options.types, &ext) && !PAGE_EXTENSIONS.contains(&ext.as_str()) {
                // a direct link to a wanted file: there is nothing to read
                None
            } else if is_binary(&ext) {
                Some("Skipped: this file type is not ticked".to_string())
            } else if crate::ftp::is_ftp_url(&task.url) {
                Some("FTP folders cannot be searched".to_string())
            } else {
                if pages >= options.max_pages {
                    limit_reached = true;
                    continue;
                }
                pages += 1;
                batch.push(task);
                continue;
            };
            let files = if skipped.is_none() && seen_files.insert(task.url.clone()) { vec![Found::from_url(task.url.clone())] } else { Vec::new() };
            if tx.send(Event::Page { seed: task.seed, page: task.url, files, error: skipped, queued: queue.len() }).is_err() {
                return;
            }
        }
        let results: Vec<(Task, Result<Page, String>)> = std::thread::scope(|scope| {
            let jobs: Vec<_> = batch.into_iter().map(|task| scope.spawn(move || {
                let page = fetch(&task.url);
                (task, page)
            })).collect();
            jobs.into_iter().filter_map(|job| job.join().ok()).collect()
        });
        for (task, result) in results {
            let mut files = Vec::new();
            let mut error = None;
            match result {
                Err(e) => error = Some(e),
                Ok(Page::File { name }) => {
                    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
                    if wanted(&options.types, &ext) && seen_files.insert(task.url.clone()) {
                        files.push(Found { url: task.url.clone(), name });
                    }
                }
                Ok(Page::Html { url, links }) => {
                    if task.depth == 0 {
                        homes[task.seed] = url.clone();
                    }
                    // "Web pages" ticked: the page itself is one of the files
                    if wanted(&options.types, "html") && seen_files.insert(url.clone()) {
                        let mut found = Found::from_url(url.clone());
                        if !matches!(extension_of(&url).as_str(), "html" | "htm") {
                            found.name = format!("{}.html", found.name.trim_end_matches(".html"));
                        }
                        files.push(found);
                    }
                    for link in links {
                        let ext = extension_of(&link.url);
                        let is_page = ext.is_empty() || PAGE_EXTENSIONS.contains(&ext.as_str());
                        if wanted(&options.types, &ext) && !PAGE_EXTENSIONS.contains(&ext.as_str()) && seen_files.insert(link.url.clone()) {
                            files.push(Found::from_url(link.url.clone()));
                        }
                        if link.follow && is_page && task.depth < options.depth && in_scope(&homes[task.seed], &link.url, options) && seen_pages.insert(link.url.clone()) {
                            queue.push_back(Task { seed: task.seed, url: link.url, depth: task.depth + 1 });
                        }
                    }
                }
            }
            if tx.send(Event::Page { seed: task.seed, page: task.url, files, error, queued: queue.len() }).is_err() {
                return;
            }
        }
    }
    let _ = tx.send(Event::Done { limit_reached });
}

/// A readable folder name for one page: host, last path part and a short code that keeps pages apart.
pub fn page_folder_name(page: &str) -> String {
    // FNV-1a: the same page always gives the same folder, also after an update of the program
    let code = page.bytes().fold(0x811c_9dc5u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
    let label = url::Url::parse(page).ok().map(|u| {
        let host = u.host_str().unwrap_or("page");
        let last = u.path_segments().and_then(|mut s| s.rfind(|v| !v.is_empty())).unwrap_or("");
        format!("{host}_{last}")
    }).unwrap_or_else(|| "page".into());
    let label: String = label.chars().take(80).map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' }).collect();
    format!("{label}_{code:08x}")
}

/// The folders of a file on its site, used to keep the structure of the site.
pub fn site_folders(url: &str) -> PathBuf {
    let Ok(parsed) = url::Url::parse(url) else { return PathBuf::from("site") };
    let mut path = PathBuf::from(net::sanitize_file_name(parsed.host_str().unwrap_or("site")));
    let segments: Vec<&str> = parsed.path_segments().map(|s| s.collect()).unwrap_or_default();
    let folders = segments.len().saturating_sub(1);
    for segment in segments.into_iter().take(folders) {
        let segment = net::percent_decode(segment);
        // "." and ".." would climb out of the download folder
        if !segment.is_empty() && segment != "." && segment != ".." {
            path.push(net::sanitize_file_name(&segment));
        }
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::Link;

    fn page(links: &[(&str, bool)]) -> Page {
        Page::Html { url: "https://s.test/".into(), links: links.iter().map(|(url, follow)| Link { url: url.to_string(), follow: *follow }).collect() }
    }

    fn fake_site(url: &str) -> Result<Page, String> {
        Ok(match url {
            "https://s.test/" => page(&[("https://s.test/a.zip", true), ("https://s.test/p2.html", true), ("https://other.test/x.html", true), ("https://s.test/pic.png", false), ("https://s.test/get?id=1", true)]),
            "https://s.test/p2.html" => page(&[("https://s.test/b.zip", true), ("https://s.test/p3.html", true)]),
            "https://s.test/p3.html" => page(&[("https://s.test/c.zip", true)]),
            "https://s.test/get?id=1" => Page::File { name: "report.zip".into() },
            other => return Err(format!("no page {other}")),
        })
    }

    fn search(seeds: &[&str], depth: u32) -> (Vec<String>, Vec<String>) {
        let options = Options { types: parse_types("zip"), depth, subdomains: false, under_path: false, max_pages: 50 };
        let seeds: Vec<String> = seeds.iter().map(|s| s.to_string()).collect();
        let (tx, rx) = channel();
        run(&seeds, &options, &AtomicBool::new(false), &tx, &fake_site);
        drop(tx);
        let (mut files, mut pages) = (Vec::new(), Vec::new());
        for event in rx {
            if let Event::Page { page, files: found, .. } = event {
                pages.push(page);
                files.extend(found.into_iter().map(|f| f.name));
            }
        }
        files.sort();
        (files, pages)
    }

    #[test]
    fn depth_limits_how_far_links_are_followed() {
        assert_eq!(search(&["https://s.test/"], 0).0, ["a.zip"]);
        // the address answering with a file is one level away
        assert_eq!(search(&["https://s.test/"], 1).0, ["a.zip", "b.zip", "report.zip"]);
        assert_eq!(search(&["https://s.test/"], 2).0, ["a.zip", "b.zip", "c.zip", "report.zip"]);
    }

    #[test]
    fn other_sites_and_unticked_files_are_not_opened() {
        let (_, pages) = search(&["https://s.test/"], 3);
        assert!(!pages.iter().any(|p| p.contains("other.test") || p.ends_with(".png")));
    }

    #[test]
    fn direct_file_links_of_a_list_are_taken_without_reading_them() {
        let (files, pages) = search(&["https://s.test/direct.zip", "https://s.test/p3.html"], 0);
        assert_eq!(files, ["c.zip", "direct.zip"]);
        assert_eq!(pages.len(), 2);
    }

    #[test]
    fn scope_follows_host_subdomain_and_folder_rules() {
        let mut o = Options { types: Vec::new(), depth: 1, subdomains: false, under_path: true, max_pages: 1 };
        assert!(in_scope("https://www.s.test/docs/index.html", "http://s.test/docs/a/b", &o));
        assert!(!in_scope("https://s.test/docs/", "https://s.test/blog/x", &o));
        assert!(!in_scope("https://s.test/docs", "https://s.test/docs-old/x", &o));
        assert!(!in_scope("https://s.test/", "https://cdn.s.test/x", &o));
        o.subdomains = true;
        o.under_path = false;
        assert!(in_scope("https://s.test/", "https://cdn.s.test/x", &o));
        assert!(!in_scope("https://s.test/", "https://s.test.evil.test/x", &o));
    }

    #[test]
    fn types_and_extensions_ignore_dots_case_and_host_names() {
        assert_eq!(parse_types(" *.ZIP, .mp4  pdf "), ["zip", "mp4", "pdf"]);
        assert_eq!(extension_of("https://example.com"), "");
        assert_eq!(extension_of("https://a.com/x/My.File.MKV?x=a.exe"), "mkv");
        assert!(default_types().contains("zip") && !default_types().split(' ').any(|t| t == "jpg"));
    }

    #[test]
    fn folders_are_stable_and_stay_inside_the_download_folder() {
        assert_eq!(page_folder_name("https://a.com/x"), page_folder_name("https://a.com/x"));
        assert_ne!(page_folder_name("https://a.com/x?1"), page_folder_name("https://a.com/x?2"));
        assert_eq!(site_folders("https://a.com/b/%2e%2e/c/f.zip"), PathBuf::from("a.com").join("c"));
        assert_eq!(site_folders("https://a.com/music/live/f.mp3"), PathBuf::from("a.com").join("music").join("live"));
    }
}
