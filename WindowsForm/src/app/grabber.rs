//! The two grabbers. The site grabber starts from one address and follows its links; the link list
//! grabber searches every link of a text or spreadsheet file (or pasted text). Both search with
//! `crawler`, show the same result list and put the files in the download list.

use super::*;
use crate::crawler::{self, Found};
use crate::link_list;
use std::sync::mpsc::TryRecvError;

const WIDTH: f32 = 760.0;
/// Files to download are collected in a queue of their own, so only a few run at a time.
const GRABBER_QUEUE: &str = "Grabber";
const ERROR_COLOR: Color32 = Color32::from_rgb(190, 40, 30);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum GrabberMode {
    Site,
    List,
}

/// Where the grabbed files are saved.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Folders {
    /// The usual folder of each file type.
    Category,
    /// `Grabber\<site>` or `Grabber\<one folder per link>`.
    PerSource,
    /// `Grabber\<site>\<folders of the address>`.
    Mirror,
}

/// What to do with the chosen results.
#[derive(Clone, Copy, PartialEq, Eq)]
enum After {
    Download,
    Queue,
    Keep,
}

struct Item {
    selected: bool,
    found: Found,
    /// Index of the start address it was found from.
    seed: usize,
    page: String,
    /// Already handed to the download list.
    added: bool,
}

/// What a running or finished search has found.
#[derive(Default)]
struct Search {
    crawl: Option<crawler::Crawl>,
    seeds: Vec<String>,
    items: Vec<Item>,
    errors: Vec<String>,
    pages: usize,
    queued: usize,
    filter: String,
    started: bool,
    limit_reached: bool,
}

pub(super) struct Grabber {
    mode: GrabberMode,
    pub(super) open: bool,
    /// Site grabber: the start address.
    address: String,
    /// Link list grabber: the chosen file, its links and pasted text.
    source: String,
    links: Vec<String>,
    pasted: String,
    input_error: Option<String>,
    depth: u32,
    subdomains: bool,
    under_path: bool,
    max_pages: usize,
    folders: Folders,
    /// Download files as soon as they are found.
    download_found: bool,
    search: Search,
}

impl Grabber {
    pub(super) fn new(mode: GrabberMode) -> Grabber {
        let site = mode == GrabberMode::Site;
        Grabber {
            mode,
            open: true,
            address: String::new(),
            source: String::new(),
            links: Vec::new(),
            pasted: String::new(),
            input_error: None,
            depth: if site { 2 } else { 0 },
            subdomains: false,
            under_path: true,
            max_pages: 300,
            folders: if site { Folders::Category } else { Folders::PerSource },
            // a link list is meant to be downloaded; a site is explored first
            download_found: !site,
            search: Search::default(),
        }
    }

    pub(super) fn searching(&self) -> bool {
        self.search.crawl.is_some()
    }

    pub(super) fn found_count(&self) -> usize {
        self.search.items.len()
    }

    /// The file links plus the pasted links, without repeats.
    fn all_links(&self) -> Vec<String> {
        let mut links = self.links.clone();
        let mut seen: HashSet<String> = links.iter().cloned().collect();
        for link in link_list::parse_links(&self.pasted) {
            if seen.insert(link.clone()) {
                links.push(link);
            }
        }
        links
    }

    /// The start address, with `https://` added when only a host was typed.
    fn start_address(&self) -> String {
        let text = self.address.trim();
        if text.is_empty() || text.contains("://") { text.to_string() } else { format!("https://{text}") }
    }
}

/// The two entries of every grabber menu.
pub(super) fn grabber_menu_choices(ui: &mut egui::Ui) -> Option<GrabberMode> {
    let mut choice = None;
    if ui.button(tr("Site grabber: a whole website from one link")).clicked() {
        choice = Some(GrabberMode::Site);
        ui.close_menu();
    }
    if ui.button(tr("Link list grabber: links of a text or Excel file")).clicked() {
        choice = Some(GrabberMode::List);
        ui.close_menu();
    }
    choice
}

impl App {
    fn grabber_slot(&mut self, mode: GrabberMode) -> &mut Option<Grabber> {
        match mode {
            GrabberMode::Site => &mut self.site_grabber,
            GrabberMode::List => &mut self.list_grabber,
        }
    }

    /// Shows the window of a grabber; an earlier search and its results are kept.
    pub(super) fn open_grabber(&mut self, mode: GrabberMode) {
        self.grabber_slot(mode).get_or_insert_with(|| Grabber::new(mode)).open = true;
    }

    /// Searches one page sent by the browser extension.
    pub(super) fn open_site_grabber(&mut self, address: &str) {
        let mut g = Grabber::new(GrabberMode::Site);
        g.address = address.to_string();
        g.depth = 0;
        self.start_search(&mut g);
        self.site_grabber = Some(g);
    }

    /// Reads a dropped or chosen file into the link list grabber.
    pub(super) fn open_link_file(&mut self, file: &Path) {
        self.open_grabber(GrabberMode::List);
        if let Some(g) = &mut self.list_grabber {
            load_links(g, file);
        }
    }

    /// Takes the results of running searches; called every frame, also with the windows closed.
    pub(super) fn poll_grabbers(&mut self) {
        for mode in [GrabberMode::Site, GrabberMode::List] {
            let Some(mut g) = self.grabber_slot(mode).take() else { continue };
            self.poll_search(&mut g);
            *self.grabber_slot(mode) = Some(g);
        }
    }

    fn poll_search(&mut self, g: &mut Grabber) {
        let Some(crawl) = &g.search.crawl else { return };
        let mut events = Vec::new();
        let mut finished = false;
        // a bounded number per frame keeps the window responsive
        while events.len() < 200 {
            match crawl.events.try_recv() {
                Ok(event) => events.push(event),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    finished = true;
                    break;
                }
            }
        }
        let first_new = g.search.items.len();
        for event in events {
            match event {
                crawler::Event::Page { seed, page, files, error, queued } => {
                    g.search.pages += 1;
                    g.search.queued = queued;
                    if let Some(error) = error {
                        if g.search.errors.len() < 200 {
                            g.search.errors.push(format!("{page}: {error}"));
                        }
                    }
                    for found in files {
                        g.search.items.push(Item { selected: true, found, seed, page: page.clone(), added: false });
                    }
                }
                crawler::Event::Done { limit_reached } => {
                    g.search.limit_reached = limit_reached;
                    finished = true;
                }
            }
        }
        if finished {
            g.search.crawl = None;
            g.search.queued = 0;
        }
        if g.download_found && g.search.items.len() > first_new {
            let new: Vec<usize> = (first_new..g.search.items.len()).collect();
            self.add_grabbed(g, &new, After::Download);
        }
    }

    fn start_search(&mut self, g: &mut Grabber) {
        let site = g.mode == GrabberMode::Site;
        let seeds = if site { vec![g.start_address()] } else { g.all_links() };
        if seeds.iter().all(|s| s.is_empty()) {
            return;
        }
        let options = crawler::Options {
            types: crawler::parse_types(&self.settings.grabber_types),
            depth: g.depth,
            subdomains: g.subdomains,
            under_path: site && g.under_path,
            // every link of a list is read, however long the list is
            max_pages: if site { g.max_pages } else { seeds.len().saturating_add(5000) },
        };
        let crawl = crawler::start(seeds.clone(), options);
        g.search = Search { crawl: Some(crawl), seeds, started: true, ..Default::default() };
    }

    fn grabber_queue(&mut self) -> u32 {
        if let Some(id) = self.settings.queues.iter().find(|q| q.name == GRABBER_QUEUE).map(|q| q.id) {
            return id;
        }
        self.settings.add_queue(GRABBER_QUEUE)
    }

    /// Puts results in the download list and returns how many were new.
    fn add_grabbed(&mut self, g: &mut Grabber, chosen: &[usize], after: After) -> usize {
        let mut known: HashSet<String> = self.downloads.iter().map(|h| h.d.lock().unwrap().url.clone()).collect();
        let queue = if after == After::Keep { None } else { Some(self.grabber_queue()) };
        let source = if g.mode == GrabberMode::Site { Source::Site } else { Source::LinkList };
        let mut ids = Vec::new();
        for &index in chosen {
            let Some(item) = g.search.items.get_mut(index) else { continue };
            if item.added {
                continue;
            }
            item.added = true;
            if !known.insert(item.found.url.clone()) {
                continue;
            }
            let category = Category::for_file(&item.found.name);
            let seed = g.search.seeds.get(item.seed).cloned().unwrap_or_else(|| item.page.clone());
            let dir = match g.folders {
                Folders::Category => self.settings.folder_for(category),
                Folders::PerSource => {
                    let folder = if source == Source::Site { net::sanitize_file_name(&host_of(&seed)) } else { crawler::page_folder_name(&seed) };
                    self.settings.base_dir.join(GRABBER_QUEUE).join(folder)
                }
                Folders::Mirror => self.settings.base_dir.join(GRABBER_QUEUE).join(crawler::site_folders(&item.found.url)),
            };
            if item.page != item.found.url {
                net::set_extra(&item.found.url, net::Extra { referer: item.page.clone(), ..Default::default() });
            }
            let h = self.new_download(&item.found.url, &item.found.name, category, dir, format!("Grabbed from {}", item.page), None);
            let mut d = h.d.lock().unwrap();
            d.source = source;
            if let Some(queue) = queue {
                d.in_queue = true;
                d.queue_id = queue;
            }
            ids.push(d.id);
        }
        let added = ids.len();
        if added > 0 {
            if let Some(queue) = queue {
                if after == After::Download && !self.queues_running.contains(&queue) {
                    self.start_queue_id(queue);
                }
                if after == After::Queue && self.settings.queue_panel_on_batch && self.settings.queues.len() > 1 {
                    self.queue_pick = Some((ids, queue));
                }
            }
            self.save_state();
        }
        added
    }

    pub(super) fn grabber_windows(&mut self, ctx: &egui::Context) {
        for mode in [GrabberMode::Site, GrabberMode::List] {
            let Some(mut g) = self.grabber_slot(mode).take() else { continue };
            if g.open {
                self.grabber_window(ctx, &mut g);
            }
            *self.grabber_slot(mode) = Some(g);
        }
    }

    fn grabber_window(&mut self, ctx: &egui::Context, g: &mut Grabber) {
        let (key, title) = match g.mode {
            GrabberMode::Site => ("grabber_site", tr("Site grabber")),
            GrabberMode::List => ("grabber_list", tr("Link list grabber")),
        };
        let mut types = std::mem::take(&mut self.settings.grabber_types);
        let (mut start, mut stop, mut choose_file) = (false, false, false);
        let mut add: Option<After> = None;
        let closed = popup::dialog(ctx, key, title, WIDTH + 20.0, |ui| {
            ui.set_width(WIDTH);
            match g.mode {
                GrabberMode::Site => section(ui, "1. Website", |ui| site_source(ui, g, &mut start)),
                GrabberMode::List => section(ui, "1. Links", |ui| list_source(ui, g, &mut choose_file)),
            }
            section(ui, "2. File types to download", |ui| type_boxes(ui, &mut types));
            section(ui, "3. Where to search", |ui| search_options(ui, g));
            section(ui, "4. Where to save", |ui| save_options(ui, g));
            ui.add_space(8.0);
            search_bar(ui, g, !types.trim().is_empty(), &mut start, &mut stop);
            results(ui, g, &mut add);
        });
        self.settings.grabber_types = types;
        if closed {
            g.open = false;
        }
        if choose_file {
            let patterns = link_list::INPUT_EXTENSIONS.map(|e| format!("*.{e}")).join(";");
            let filter = format!("Text and spreadsheets|{patterns}|All files (*.*)|*.*");
            if let Some(file) = pick_file_with_filter(false, "", &filter) {
                load_links(g, &file);
            }
        }
        if stop {
            g.search.crawl = None;
        }
        if start && !g.searching() {
            self.start_search(g);
        }
        if let Some(after) = add {
            let chosen: Vec<usize> = (0..g.search.items.len()).filter(|&i| g.search.items[i].selected && matches_filter(&g.search.items[i], &g.search.filter)).collect();
            let added = self.add_grabbed(g, &chosen, after);
            self.view = View::Grabber(Some(if g.mode == GrabberMode::Site { Source::Site } else { Source::LinkList }));
            self.notice = Some(format!("{added} {}", tr("file(s) added to the download list.")));
        }
    }
}

fn load_links(g: &mut Grabber, file: &Path) {
    match link_list::read_links(file) {
        Ok(links) => {
            g.links = links;
            g.source = file.display().to_string();
            g.input_error = None;
        }
        Err(error) => {
            g.links.clear();
            g.source.clear();
            g.input_error = Some(format!("{}: {error}", file.display()));
        }
    }
}

fn section(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(4.0);
    ui.label(RichText::new(tr(title)).strong());
    egui::Frame::group(ui.style()).fill(ui.visuals().faint_bg_color).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui);
    });
}

fn site_source(ui: &mut egui::Ui, g: &mut Grabber, start: &mut bool) {
    ui.horizontal(|ui| {
        ui.label(tr("Website address"));
        let field = ui.add(egui::TextEdit::singleline(&mut g.address).desired_width(580.0).hint_text("https://example.com/downloads/"));
        if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            *start = true;
        }
    });
}

fn list_source(ui: &mut egui::Ui, g: &mut Grabber, choose_file: &mut bool) {
    ui.horizontal(|ui| {
        if ui.button(tr("Choose a text or Excel file...")).clicked() {
            *choose_file = true;
        }
        if !g.source.is_empty() {
            ui.add(egui::Label::new(format!("{} ({})", g.source, g.links.len())).truncate());
            if ui.small_button(tr("Clear")).clicked() {
                g.links.clear();
                g.source.clear();
            }
        }
    });
    if let Some(error) = &g.input_error {
        ui.colored_label(ERROR_COLOR, error);
    }
    ui.label(RichText::new(tr("or paste links here, one per line (you can also drop a file on the main window)")).small().weak());
    egui::ScrollArea::vertical().id_salt("grabber_paste").max_height(56.0).show(ui, |ui| {
        ui.add(egui::TextEdit::multiline(&mut g.pasted).desired_rows(3).desired_width(f32::INFINITY).hint_text("https://..."));
    });
}

/// One row per category: a box for the whole group, then one per extension.
fn type_boxes(ui: &mut egui::Ui, types: &mut String) {
    let mut chosen = crawler::parse_types(types);
    let mut changed = false;
    for (group, extensions) in crawler::TYPE_GROUPS {
        ui.horizontal_wrapped(|ui| {
            let mut all = extensions.iter().all(|e| chosen.iter().any(|c| c == e));
            if ui.add_sized([120.0, 18.0], egui::Checkbox::new(&mut all, RichText::new(tr(group)).strong())).changed() {
                chosen.retain(|c| !extensions.contains(&c.as_str()));
                if all {
                    chosen.extend(extensions.iter().map(|e| e.to_string()));
                }
                changed = true;
            }
            for ext in extensions.iter() {
                let mut on = chosen.iter().any(|c| c == ext);
                if ui.checkbox(&mut on, *ext).changed() {
                    if on {
                        chosen.push(ext.to_string());
                    } else {
                        chosen.retain(|c| c != ext);
                    }
                    changed = true;
                }
            }
        });
    }
    if changed {
        *types = chosen.join(" ");
    }
    ui.horizontal(|ui| {
        ui.label(tr("Extensions (add your own)"));
        ui.add(egui::TextEdit::singleline(types).desired_width(f32::INFINITY));
    });
}

fn search_options(ui: &mut egui::Ui, g: &mut Grabber) {
    ui.horizontal(|ui| {
        ui.label(tr("Link levels to follow"));
        ui.add(egui::DragValue::new(&mut g.depth).range(0..=10));
        ui.label(RichText::new(tr("0 = only the page itself, 1 = also the pages it links to")).small().weak());
    });
    if g.mode == GrabberMode::Site {
        ui.checkbox(&mut g.under_path, tr("Stay inside the folder of the start address"));
        ui.checkbox(&mut g.subdomains, tr("Also search subdomains"));
        ui.horizontal(|ui| {
            ui.label(tr("Stop after this many pages"));
            ui.add(egui::DragValue::new(&mut g.max_pages).range(1..=5000));
        });
    }
}

fn save_options(ui: &mut egui::Ui, g: &mut Grabber) {
    let site = g.mode == GrabberMode::Site;
    ui.horizontal(|ui| {
        ui.radio_value(&mut g.folders, Folders::Category, tr("The folder of each file type"));
        ui.radio_value(&mut g.folders, Folders::PerSource, tr(if site { "One folder for this site" } else { "One folder per link" }));
        if site {
            ui.radio_value(&mut g.folders, Folders::Mirror, tr("Keep the folders of the site"));
        }
    });
    ui.checkbox(&mut g.download_found, tr("Download the files as soon as they are found"));
}

fn search_bar(ui: &mut egui::Ui, g: &Grabber, has_types: bool, start: &mut bool, stop: &mut bool) {
    ui.horizontal(|ui| {
        if g.searching() {
            if ui.button(tr("Stop searching")).clicked() {
                *stop = true;
            }
            ui.spinner();
        } else {
            let has_input = match g.mode {
                GrabberMode::Site => net::looks_like_url(&g.start_address()),
                GrabberMode::List => !g.links.is_empty() || !link_list::parse_links(&g.pasted).is_empty(),
            };
            if ui.add_enabled(has_input && has_types, egui::Button::new(RichText::new(tr("Start searching")).strong())).clicked() {
                *start = true;
            }
        }
        if g.search.started {
            ui.label(format!("{} {} · {} {} · {} {}", g.search.pages, tr("pages searched"), g.search.queued, tr("waiting"), g.search.items.len(), tr("files found")));
        }
    });
    if g.search.limit_reached {
        ui.colored_label(Color32::from_rgb(170, 100, 0), tr("The page limit was reached; raise it to search further."));
    }
}

fn matches_filter(item: &Item, filter: &str) -> bool {
    let filter = filter.trim().to_lowercase();
    filter.is_empty() || item.found.name.to_lowercase().contains(&filter) || item.found.url.to_lowercase().contains(&filter)
}

fn results(ui: &mut egui::Ui, g: &mut Grabber, add: &mut Option<After>) {
    if !g.search.started {
        return;
    }
    ui.separator();
    if g.search.items.is_empty() {
        if !g.searching() {
            ui.label(tr("No files of the ticked types were found."));
        }
    } else {
        let visible: Vec<usize> = (0..g.search.items.len()).filter(|&i| matches_filter(&g.search.items[i], &g.search.filter)).collect();
        ui.horizontal(|ui| {
            ui.label(tr("Filter"));
            ui.add(egui::TextEdit::singleline(&mut g.search.filter).desired_width(220.0));
            for (label, value) in [("Select all", true), ("Select none", false)] {
                if ui.small_button(tr(label)).clicked() {
                    for &i in &visible {
                        g.search.items[i].selected = value;
                    }
                }
            }
        });
        let row_height = ui.spacing().interact_size.y;
        egui::ScrollArea::vertical().id_salt("grabber_results").max_height(170.0).auto_shrink([false, false]).show_rows(ui, row_height, visible.len(), |ui, range| {
            for &i in &visible[range] {
                let item = &mut g.search.items[i];
                ui.horizontal(|ui| {
                    ui.add_enabled(!item.added, egui::Checkbox::new(&mut item.selected, ""));
                    ui.add_sized([250.0, row_height], egui::Label::new(&item.found.name).truncate());
                    let state = if item.added { tr("added") } else { String::new() };
                    ui.add_sized([60.0, row_height], egui::Label::new(RichText::new(state).small()));
                    ui.add(egui::Label::new(RichText::new(&item.found.url).small().weak()).truncate()).on_hover_text(&item.found.url);
                });
            }
        });
        let chosen = visible.iter().filter(|&&i| g.search.items[i].selected && !g.search.items[i].added).count();
        ui.horizontal(|ui| {
            ui.label(format!("{chosen} {}", tr("selected")));
            let enabled = chosen > 0;
            if ui.add_enabled(enabled, egui::Button::new(RichText::new(tr("Download selected now")).strong())).clicked() {
                *add = Some(After::Download);
            }
            if ui.add_enabled(enabled, egui::Button::new(tr("Add selected to queue"))).clicked() {
                *add = Some(After::Queue);
            }
            if ui.add_enabled(enabled, egui::Button::new(tr("Add to the list only"))).clicked() {
                *add = Some(After::Keep);
            }
        });
    }
    if !g.search.errors.is_empty() {
        egui::CollapsingHeader::new(format!("{} ({})", tr("Problems"), g.search.errors.len())).id_salt("grabber_errors").show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("grabber_error_list").max_height(80.0).show(ui, |ui| {
                for error in &g.search.errors {
                    ui.label(RichText::new(error).small());
                }
            });
        });
    }
}
