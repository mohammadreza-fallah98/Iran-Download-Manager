use crate::engine;
use crate::i18n::{self, tr, Language};
use crate::model::*;
use crate::net::{self, ProbeInfo};
use crate::server::AddRequest;
use crate::sound;
use crate::tray::TrayHandle;
use crate::widgets::{self, Icon};
use egui::{Color32, RichText};
use egui_extras::{Column, TableBuilder};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

mod grabber;
mod popup;
mod queue_window;
use grabber::{Grabber, GrabberMode};
use queue_window::QueueWindow;

const SCREENSHOT_FRAME: u32 = 120;
const SAVE_EVERY: Duration = Duration::from_secs(3);
const CLIPBOARD_EVERY: Duration = Duration::from_secs(1);
const RETRY_AFTER: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq)]
enum View {
    All(Option<Category>),
    Unfinished(Option<Category>),
    Finished(Option<Category>),
    Queue(u32),
    /// Files found by the grabbers; `None` shows both.
    Grabber(Option<Source>),
}

struct FileInfo {
    top_frames: u8,
    url: String,
    file_name: String,
    category: Category,
    save_dir: String,
    description: String,
    probe: Option<ProbeInfo>,
    waiting: Option<Receiver<Result<ProbeInfo, String>>>,
    error: Option<String>,
    duplicate: bool,
    /// The name or category was chosen (by the browser or the user), so the probe leaves it alone.
    name_fixed: bool,
    category_fixed: bool,
}

struct Shot {
    path: PathBuf,
    frames: u32,
}

#[derive(Clone, Copy, PartialEq)]
enum OptionsTab {
    General,
    Connection,
    Downloads,
    SaveTo,
    FileTypes,
    Proxy,
    Sounds,
    Passwords,
    Antivirus,
}

/// What to do once every running download has finished.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AfterAll {
    Nothing,
    ExitApp,
    Shutdown,
    Restart,
    Sleep,
    Hibernate,
    Disconnect,
}

impl AfterAll {
    const POWER: [AfterAll; 4] = [AfterAll::Shutdown, AfterAll::Restart, AfterAll::Sleep, AfterAll::Hibernate];

    fn label(self) -> &'static str {
        match self {
            AfterAll::Nothing => "Do nothing",
            AfterAll::ExitApp => "Exit the program",
            AfterAll::Shutdown => "Shut down",
            AfterAll::Restart => "Restart",
            AfterAll::Sleep => "Sleep",
            AfterAll::Hibernate => "Hibernate",
            AfterAll::Disconnect => "Disconnect from the internet",
        }
    }

    fn run(self, force: bool) {
        if self == AfterAll::Disconnect {
            std::thread::spawn(disconnect_internet);
            return;
        }
        #[cfg(windows)]
        {
            let mut cmd = match self {
                AfterAll::Shutdown => { let mut c = std::process::Command::new("shutdown"); c.args(["/s", "/t", "0"]); c }
                AfterAll::Restart => { let mut c = std::process::Command::new("shutdown"); c.args(["/r", "/t", "0"]); c }
                AfterAll::Hibernate => { let mut c = std::process::Command::new("shutdown"); c.arg("/h"); c }
                AfterAll::Sleep => { let mut c = std::process::Command::new("rundll32"); c.args(["powrprof.dll,SetSuspendState", "0,1,0"]); c }
                _ => return,
            };
            if force && matches!(self, AfterAll::Shutdown | AfterAll::Restart) {
                cmd.arg("/f");
            }
            let _ = cmd.spawn();
        }
        #[cfg(not(windows))]
        let _ = force;
    }
}

/// Drops VPN/dial-up connections and releases the IP address (the latter may need administrator rights).
fn disconnect_internet() {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const NO_WINDOW: u32 = 0x08000000;
        let script = "Get-VpnConnection -ErrorAction SilentlyContinue | Where-Object { $_.ConnectionStatus -eq 'Connected' } | ForEach-Object { rasdial $_.Name /disconnect }";
        let _ = std::process::Command::new("powershell").args(["-NoProfile", "-Command", script]).creation_flags(NO_WINDOW).status();
        let _ = std::process::Command::new("ipconfig").arg("/release").creation_flags(NO_WINDOW).status();
    }
}

const POWER_COUNTDOWN_SECS: u64 = 30;
const UPDATE_API_URL: &str = "https://api.github.com/repos/mohammadreza-fallah98/Iran-Download-Manager/releases/latest";
const UPDATE_PAGE_URL: &str = "https://github.com/mohammadreza-fallah98/Iran-Download-Manager/releases";

struct RenameDlg {
    id: u64,
    name: String,
    dir: String,
    error: Option<String>,
}

pub struct App {
    drag_anchor: Option<u64>,
    /// Rows being dragged towards a queue in the sidebar.
    row_drag: Vec<u64>,
    last_clicked: Option<u64>,
    size_col_x: Option<(f32, f32)>,
    queue_pick: Option<(Vec<u64>, u32)>,
    update_rx: Option<Receiver<Result<String, String>>>,
    refresh_check: Option<(u64, String, Receiver<Result<ProbeInfo, String>>)>,
    notice: Option<String>,
    quota_window_start: Instant,
    quota_bytes: u64,
    quota_last_total: u64,
    quota_hit: bool,
    after_all: AfterAll,
    after_force: bool,
    had_running: bool,
    power_countdown: Option<(AfterAll, bool, Instant)>,
    progress_tab_done: HashSet<u64>,
    rename_dlg: Option<RenameDlg>,
    props: Option<u64>,
    refresh_dlg: Option<(u64, String)>,
    downloads: Vec<Handle>,
    settings: Settings,
    next_id: u64,
    view: View,
    search: String,
    open_all: bool,
    open_unfinished: bool,
    open_finished: bool,
    open_queues: bool,
    selected: HashSet<u64>,
    samples: HashMap<u64, (Instant, u64)>,
    statuses: HashMap<u64, Status>,
    add_url: Option<String>,
    file_info: Option<FileInfo>,
    progress: Vec<u64>,
    details: HashSet<u64>,
    progress_tab_limiter: HashSet<u64>,
    complete: Vec<u64>,
    options: Option<(Settings, OptionsTab)>,
    queue_window: Option<QueueWindow>,
    queue_started: HashMap<u32, Instant>,
    /// Running queues that have started at least one file.
    queues_worked: HashSet<u32>,
    retry_counts: HashMap<u64, u32>,
    exit_requested: bool,
    marquee_from: Option<egui::Pos2>,
    site_grabber: Option<Grabber>,
    list_grabber: Option<Grabber>,
    grabber_menu: egui::menu::MenuRootManager,
    open_grabbed: bool,
    /// Requests of the browser extension that wait for the info window to be free.
    incoming: VecDeque<AddRequest>,
    /// Downloads paused by hand: queues and the automatic retry leave them alone.
    held: HashSet<u64>,
    /// Downloads that ran since the program was last idle.
    ran: HashSet<u64>,
    auto_retries: HashMap<u64, u32>,
    retry_at: HashMap<u64, Instant>,
    /// Sorted column of the list and whether it is descending.
    sort: Option<(usize, bool)>,
    /// Frames left before a start with `--minimized` goes to the tray.
    hide_after: u8,
    checksum: Option<(u64, Receiver<String>)>,
    checksum_text: Option<(u64, String)>,
    tell_friend: bool,
    about: bool,
    confirm_delete: Option<(Vec<u64>, bool)>,
    confirm_redownload: Option<u64>,
    /// "Do not ask again" box of the delete dialog.
    delete_remember: bool,
    queues_running: HashSet<u32>,
    queue_edit: Option<(Option<u32>, String)>,
    clipboard: Option<arboard::Clipboard>,
    last_clip: String,
    last_clip_check: Instant,
    last_save: Instant,
    last_minute: String,
    data_path: Option<PathBuf>,
    shot: Option<Shot>,
    server_rx: Receiver<AddRequest>,
    tray: TrayHandle,
    force_top_frames: u32,
    really_exit: bool,
}

fn data_path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA").or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(base).join("IranDownloadManager").join("downloads.json"))
}

/// Open a native folder-picker dialog and return the chosen path.
fn pick_folder(start: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const NO_WINDOW: u32 = 0x08000000;
        let start_str = start.display().to_string().replace('\'', "''");
        // without this PowerShell answers in the console code page and Persian folder names are lost
        let script = format!(
            "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
             Add-Type -AssemblyName System.Windows.Forms; \
             $f = New-Object System.Windows.Forms.FolderBrowserDialog; \
             $f.SelectedPath = '{}'; \
             if ($f.ShowDialog() -eq 'OK') {{ Write-Output $f.SelectedPath }}",
            start_str
        );
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-STA", "-Command", &script])
            .creation_flags(NO_WINDOW)
            .output()
            .ok()?;
        let path = std::str::from_utf8(&out.stdout).ok()?.trim().to_string();
        if path.is_empty() { None } else { Some(PathBuf::from(path)) }
    }
    #[cfg(not(windows))]
    { let _ = start; None }
}

/// Write / remove the Windows startup registry value.
fn set_run_on_startup(enabled: bool) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const NO_WINDOW: u32 = 0x08000000;
        let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
        if enabled {
            if let Ok(exe) = std::env::current_exe() {
                // quoted for paths with spaces; a start with Windows goes straight to the tray
                let value = format!("\"{}\" --minimized", exe.display());
                let _ = std::process::Command::new("reg")
                    .args(["add", key, "/v", "IranDownloadManager", "/t", "REG_SZ", "/d", &value, "/f"])
                    .creation_flags(NO_WINDOW)
                    .output();
            }
        } else {
            let _ = std::process::Command::new("reg")
                .args(["delete", key, "/v", "IranDownloadManager", "/f"])
                .creation_flags(NO_WINDOW)
                .output();
        }
    }
    let _ = enabled;
}

fn startup_is_registered() -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const NO_WINDOW: u32 = 0x08000000;
        return std::process::Command::new("reg")
            .args(["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", "IranDownloadManager"])
            .creation_flags(NO_WINDOW)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
    }
    #[cfg(not(windows))]
    false
}

/// Opens a file with its program (`open`) or shows the "Open with" list (`openas`).
#[cfg(windows)]
fn shell_execute(verb: &str, path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(hwnd: usize, operation: *const u16, file: *const u16, parameters: *const u16, directory: *const u16, show: i32) -> isize;
    }
    const SHOW_NORMAL: i32 = 1;
    let verb: Vec<u16> = verb.encode_utf16().chain(Some(0)).collect();
    let file: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: both texts are zero terminated and live until the call returns
    unsafe {
        ShellExecuteW(0, verb.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), SHOW_NORMAL);
    }
}

fn open_in_shell(path: &Path, select: bool) {
    #[cfg(windows)]
    {
        if select {
            use std::os::windows::process::CommandExt;
            // Explorer wants the quotes around the path only: /select,"C:\a b\file"
            let _ = std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.display())).spawn();
        } else {
            shell_execute("open", path);
        }
    }
    #[cfg(not(windows))]
    {
        let target = if select { path.parent().unwrap_or(path) } else { path };
        let _ = std::process::Command::new("xdg-open").arg(target).spawn();
    }
}

/// Pushes the settings that other threads read (network client, limits, extension config).
fn apply_runtime_settings(s: &Settings) {
    net::set_user_agent(&s.user_agent);
    net::configure_proxy(&s.proxy);
    net::configure_credentials(&s.credentials);
    engine::GLOBAL_LIMIT_KBPS.store(s.effective_speed_limit() as u64, std::sync::atomic::Ordering::Relaxed);
    USE_SERVER_DATE.store(s.use_server_date, std::sync::atomic::Ordering::Relaxed);
    engine::IGNORE_DATE_CHANGE_ON_RESUME.store(s.ignore_date_change_on_resume, std::sync::atomic::Ordering::Relaxed);
    crate::server::publish_config(s);
    i18n::set_language(s.language);
}

/// The arguments for `cmd`. The path travels in a variable that is expanded late, so a file name
/// with characters such as `&` stays text and cannot run another command.
fn scanner_command_line(command: &str) -> String {
    let command = command.replace("\"{path}\"", "{path}").replace("{path}", "\"!IDM_FILE!\"");
    format!("/V:ON /S /C \"{command}\"")
}

/// Runs the user's virus scanner (or any program) on a finished file; `{path}` is replaced.
fn run_after_download(command: &str, path: &Path) {
    let command = command.trim();
    if command.is_empty() {
        return;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const NO_WINDOW: u32 = 0x08000000;
        // raw_arg: the usual quoting of arguments is not understood by cmd
        let _ = std::process::Command::new("cmd").raw_arg(scanner_command_line(command)).env("IDM_FILE", path).creation_flags(NO_WINDOW).spawn();
    }
    #[cfg(not(windows))]
    let _ = std::process::Command::new("sh").args(["-c", &command.replace("{path}", &path.display().to_string())]).spawn();
}

/// Asks Windows (certutil) for the SHA-256 of a file.
fn sha256_of(path: &Path) -> String {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const NO_WINDOW: u32 = 0x08000000;
        let Ok(out) = std::process::Command::new("certutil").arg("-hashfile").arg(path).arg("SHA256").creation_flags(NO_WINDOW).output() else {
            return "certutil could not be started".into();
        };
        return parse_hash(&String::from_utf8_lossy(&out.stdout)).unwrap_or_else(|| "The checksum could not be calculated".into());
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        "Only available on Windows".into()
    }
}

/// The line of certutil output that holds the hash (older versions put spaces between the bytes).
fn parse_hash(output: &str) -> Option<String> {
    output.lines().map(|line| line.chars().filter(|c| !c.is_whitespace()).collect::<String>()).find(|line| line.len() == 64 && line.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Answers that will not change by asking again.
fn permanent_error(message: &str) -> bool {
    ["401", "403", "404", "410"].iter().any(|code| message == format!("Server answered {code}"))
}

/// `name`, or `name (2)`, `name (3)`... until `taken` says it is free.
fn free_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, format!(".{ext}")),
        _ => (name, String::new()),
    };
    (2..).map(|i| format!("{stem} ({i}){ext}")).find(|candidate| !taken(candidate)).unwrap_or_else(|| name.to_string())
}

/// A numbered range such as `file[001-120].zip`: one address per number, padded like the first one.
fn expand_range(url: &str) -> Option<Vec<String>> {
    if !net::looks_like_url(url) {
        return None;
    }
    let open = url.find('[')?;
    let close = open + url[open..].find(']')?;
    let (from, to) = url[open + 1..close].split_once('-')?;
    let is_number = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    if !is_number(from) || !is_number(to) {
        return None;
    }
    let (first, last): (u32, u32) = (from.parse().ok()?, to.parse().ok()?);
    if last < first || last - first >= 1000 {
        return None;
    }
    let width = if from.starts_with('0') { from.len() } else { 0 };
    Some((first..=last).map(|n| format!("{}{n:0width$}{}", &url[..open], &url[close + 1..])).collect())
}

/// The addresses typed into "Add URL": a numbered range, or one or more pasted links.
fn batch_urls(text: &str) -> Vec<String> {
    expand_range(text.trim()).unwrap_or_else(|| urls_in_text(text))
}

/// Order of two rows by a column of the list.
fn compare_rows(a: &Download, b: &Download, column: usize) -> std::cmp::Ordering {
    // "Dec 25 13:00:00": the month name has to become a number first
    let when = |text: &str| {
        let month = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"].iter().position(|m| text.starts_with(m));
        (month, text.get(4..).unwrap_or("").to_string())
    };
    match column {
        0 => a.file_name.to_lowercase().cmp(&b.file_name.to_lowercase()),
        1 => a.size.cmp(&b.size),
        2 => a.progress().unwrap_or(0.0).total_cmp(&b.progress().unwrap_or(0.0)),
        3 => a.time_left_secs().cmp(&b.time_left_secs()),
        4 => a.speed.total_cmp(&b.speed),
        5 => when(&a.last_try).cmp(&when(&b.last_try)),
        6 => (a.in_queue, a.queue_id).cmp(&(b.in_queue, b.queue_id)),
        _ => a.description.to_lowercase().cmp(&b.description.to_lowercase()),
    }
}

/// Opens (or saves to) a file chosen in the Windows file dialog.
/// Every distinct download address found in free text, in order of appearance.
fn urls_in_text(text: &str) -> Vec<String> {
    let mut urls: Vec<String> = Vec::new();
    for word in text.split(|c: char| c.is_whitespace() || c == '"' || c == '<' || c == '>') {
        let w = word.trim_matches(|c| c == ',' || c == ';');
        if net::looks_like_url(w) && !urls.iter().any(|u| u == w) {
            urls.push(w.to_string());
        }
    }
    urls
}

fn pick_file(save: bool, default_name: &str) -> Option<PathBuf> {
    pick_file_with_filter(save, default_name, "Download list (*.json)|*.json|Text file, one link per line (*.txt)|*.txt|All files (*.*)|*.*")
}

fn pick_file_with_filter(save: bool, default_name: &str, filter: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const NO_WINDOW: u32 = 0x08000000;
        let class = if save { "SaveFileDialog" } else { "OpenFileDialog" };
        let script = format!(
            "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
             Add-Type -AssemblyName System.Windows.Forms; \
             $f = New-Object System.Windows.Forms.{class}; \
             $f.Filter = '{}'; \
             $f.FileName = '{}'; \
             if ($f.ShowDialog() -eq 'OK') {{ Write-Output $f.FileName }}",
            filter.replace('\'', "''"),
            default_name.replace('\'', "''")
        );
        let out = std::process::Command::new("powershell").args(["-NoProfile", "-STA", "-Command", &script]).creation_flags(NO_WINDOW).output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        return if text.is_empty() { None } else { Some(PathBuf::from(text)) };
    }
    #[cfg(not(windows))]
    {
        let _ = (save, default_name, filter);
        None
    }
}

/// Streams are saved as .ts (or .mp4 once known); a playlist name like index.m3u8 would be wrong.
fn stream_file_name(url: &str, name: &str) -> String {
    let ext = if crate::hls::is_hls_url(url) {
        "ts"
    } else if crate::dash::is_dash_url(url) {
        "mp4"
    } else {
        return name.to_string();
    };
    let stem = match name.rsplit_once('.') {
        Some((s, e)) if matches!(e.to_ascii_lowercase().as_str(), "m3u8" | "m3u" | "mpd" | "ts" | "mp4") => s,
        _ => name,
    };
    format!("{stem}.{ext}")
}

fn open_with(path: &Path) {
    #[cfg(windows)]
    shell_execute("openas", path);
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    }
}

/// Renames within a drive, or copies then deletes across drives.
fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if from == to || !from.exists() {
        return Ok(());
    }
    if to.exists() {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "A file with this name already exists"));
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::rename(from, to).is_err() {
        std::fs::copy(from, to)?;
        std::fs::remove_file(from)?;
    }
    Ok(())
}

const FIREFOX_ADDON_URL: &str = "https://addons.mozilla.org/en-US/firefox/addon/iran-download-manager";

fn extensions_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    [dir.join("Extensions"), dir.parent()?.join("Extensions")].into_iter().find(|p| p.is_dir())
}

/// Chrome has no store listing: show the packaged extension and open the page where it is loaded unpacked.
fn open_chrome_extensions() {
    if let Some(dir) = extensions_dir() {
        let _ = std::process::Command::new("explorer").arg(dir.join("Chrome")).spawn();
    }
    let mut cmd = std::process::Command::new("cmd");
    cmd.args(["/C", "start", "", "chrome", "chrome://extensions"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let _ = cmd.spawn();
}

fn valid_time(t: &str) -> bool {
    chrono::NaiveTime::parse_from_str(t.trim(), "%H:%M").is_ok()
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, screenshot: Option<PathBuf>, server_rx: Receiver<AddRequest>, start_hidden: bool) -> Self {
        let shot = screenshot.map(|path| Shot { path, frames: 0 });
        let mut data_path = if shot.is_some() { std::env::var_os("IDM_SHOT_DATA").map(PathBuf::from) } else { data_path() };
        let mut notice = None;
        let mut saved = match data_path.as_ref().map(std::fs::read_to_string) {
            None => SavedState::default(),
            Some(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => SavedState::default(),
            Some(Err(e)) => {
                // a list that cannot be read must not be overwritten
                notice = Some(format!("The download list could not be read, so nothing is saved this time: {e}"));
                data_path = None;
                SavedState::default()
            }
            Some(Ok(text)) => {
                let (state, problems) = SavedState::load(&text);
                if problems > 0 {
                    if let Some(path) = &data_path {
                        let copy = path.with_file_name(format!("downloads-backup-{}.json", chrono::Local::now().format("%Y%m%d-%H%M%S")));
                        if std::fs::write(&copy, &text).is_ok() {
                            notice = Some(format!("Part of the saved list could not be read. The old file was kept as {}", copy.display()));
                        } else {
                            notice = Some("Part of the saved list could not be read and no copy could be made, so nothing is saved this time.".to_string());
                            data_path = None;
                        }
                    }
                }
                state
            }
        };
        saved.settings.run_on_startup = startup_is_registered();
        saved.settings.decrypt_secrets();
        saved.settings.migrate_schedule();
        if shot.is_some() && std::env::var("IDM_LANG").is_ok_and(|v| v == "fa") {
            saved.settings.language = Language::Persian;
        }
        apply_runtime_settings(&saved.settings);
        for d in &saved.downloads {
            if !d.referer.is_empty() || !d.user_agent.is_empty() {
                net::set_extra(&d.url, net::Extra { referer: d.referer.clone(), cookies: String::new(), user_agent: d.user_agent.clone() });
            }
        }
        cc.egui_ctx.set_visuals(widgets::make_visuals(saved.settings.theme));
        i18n::install_fonts(&cc.egui_ctx);
        let downloads = saved
            .downloads
            .into_iter()
            .map(|mut d| {
                if d.is_running() {
                    d.status = Status::Stopped;
                }
                new_handle(d)
            })
            .collect();
        let mut clipboard = if shot.is_some() { None } else { arboard::Clipboard::new().ok() };
        let launch_queues: HashSet<u32> = saved.settings.queues.iter().filter(|q| q.schedule.start_on_launch && shot.is_none()).map(|q| q.id).collect();
        let last_clip = clipboard.as_mut().and_then(|c| c.get_text().ok()).unwrap_or_default();
        App {
            downloads,
            settings: saved.settings,
            next_id: saved.next_id.max(1),
            view: View::All(None),
            search: String::new(),
            open_all: true,
            open_unfinished: false,
            open_finished: false,
            open_queues: true,
            selected: HashSet::new(),
            samples: HashMap::new(),
            statuses: HashMap::new(),
            add_url: None,
            notice,
            drag_anchor: None,
            row_drag: Vec::new(),
            last_clicked: None,
            size_col_x: None,
            queue_pick: None,
            update_rx: None,
            refresh_check: None,
            quota_window_start: Instant::now(),
            quota_bytes: 0,
            quota_last_total: 0,
            quota_hit: false,
            after_all: AfterAll::Nothing,
            after_force: false,
            had_running: false,
            power_countdown: None,
            progress_tab_done: HashSet::new(),
            rename_dlg: None,
            props: None,
            refresh_dlg: None,
            file_info: None,
            progress: Vec::new(),
            details: HashSet::new(),
            progress_tab_limiter: HashSet::new(),
            complete: Vec::new(),
            options: None,
            queue_window: None,
            queue_started: HashMap::new(),
            queues_worked: HashSet::new(),
            retry_counts: HashMap::new(),
            exit_requested: false,
            marquee_from: None,
            site_grabber: None,
            list_grabber: None,
            grabber_menu: Default::default(),
            open_grabbed: true,
            incoming: VecDeque::new(),
            held: HashSet::new(),
            ran: HashSet::new(),
            auto_retries: HashMap::new(),
            retry_at: HashMap::new(),
            sort: None,
            hide_after: if start_hidden { 3 } else { 0 },
            checksum: None,
            checksum_text: None,
            tell_friend: false,
            about: false,
            confirm_delete: None,
            confirm_redownload: None,
            delete_remember: false,
            queues_running: launch_queues,
            queue_edit: None,
            clipboard,
            last_clip,
            last_clip_check: Instant::now(),
            last_save: Instant::now(),
            last_minute: String::new(),
            data_path,
            shot,
            server_rx,
            tray: crate::tray::start(cc.egui_ctx.clone()),
            force_top_frames: 0,
            really_exit: false,
        }
    }

    fn find(&self, id: u64) -> Option<Handle> {
        self.downloads.iter().find(|h| h.d.lock().unwrap().id == id).cloned()
    }

    fn save_state(&self) {
        let Some(path) = &self.data_path else { return };
        let state = SavedState { settings: self.settings.for_disk(), downloads: self.downloads.iter().map(|h| h.d.lock().unwrap().clone()).collect(), next_id: self.next_id };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(&state) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, path);
            }
        }
    }

    fn new_download(&mut self, url: &str, file_name: &str, category: Category, save_dir: PathBuf, description: String, probe: Option<&ProbeInfo>) -> Handle {
        let id = self.next_id;
        self.next_id += 1;
        let file_name = self.free_file_name(&save_dir, &net::sanitize_file_name(file_name));
        let d = Download {
            priority: DownloadPriority::Normal,
            source: Source::Manual,
            id,
            url: url.trim().to_string(),
            file_name,
            save_dir,
            category,
            size: probe.and_then(|p| p.size),
            resumable: probe.is_some_and(|p| p.resumable),
            parts: Vec::new(),
            status: Status::Stopped,
            last_try: String::new(),
            description,
            connections: self.settings.connections_for(url),
            speed_limit_kbps: None,
            in_queue: false,
            queue_id: MAIN_QUEUE_ID,
            referer: net::get_extra(url.trim()).referer,
            user_agent: net::get_extra(url.trim()).user_agent,
            hls: None,
            temp_dir: (!self.settings.temp_dir.trim().is_empty()).then(|| PathBuf::from(self.settings.temp_dir.trim())),
            server_date: probe.and_then(|p| p.last_modified.clone()),
            message: String::new(),
            last_speed: 0.0,
            speed: 0.0,
            active_connections: 0,
        };
        let h = new_handle(d);
        self.downloads.push(h.clone());
        h
    }

    /// `name`, changed when another download or a file on disk already uses it in this folder:
    /// two downloads must never share one temporary file.
    fn free_file_name(&self, dir: &Path, name: &str) -> String {
        let used: HashSet<String> = self.downloads.iter().filter_map(|h| { let d = h.d.lock().unwrap(); (d.save_dir == dir).then(|| d.file_name.to_lowercase()) }).collect();
        free_name(name, |candidate| used.contains(&candidate.to_lowercase()) || dir.join(candidate).exists() || dir.join(format!("{candidate}.part")).exists())
    }

    /// Adds a download without the info window (Options > Downloads).
    fn add_direct(&mut self, url: &str, file_name: &str, description: String) {
        let url = url.trim();
        if self.settings.duplicate_action == DuplicateAction::Skip && self.downloads.iter().any(|h| h.d.lock().unwrap().url == url) {
            return;
        }
        let name = stream_file_name(url, &if file_name.is_empty() { net::file_name_from_url(url) } else { file_name.to_string() });
        let category = Category::for_file(&name);
        let dir = self.settings.folder_for(category);
        let h = self.new_download(url, &name, category, dir, description, None);
        if self.settings.add_to_queue_only {
            h.d.lock().unwrap().in_queue = true;
        } else {
            engine::start(&h);
        }
    }

    fn open_file_info(&mut self, url: String) {
        let url = url.trim().to_string();
        let file_name = stream_file_name(&url, &net::file_name_from_url(&url));
        let category = Category::for_file(&file_name);
        let existing = self.downloads.iter().find_map(|h| { let d = h.d.lock().unwrap(); (d.url == url).then_some(d.id) });
        if let Some(id) = existing {
            if self.settings.duplicate_action == DuplicateAction::Skip {
                self.selected.clear();
                self.selected.insert(id);
                self.view = View::All(None);
                self.notice = Some("This address is already in the download list.".into());
                return;
            }
        }
        let duplicate = existing.is_some() && self.settings.duplicate_action == DuplicateAction::Ask;
        let (tx, rx) = channel();
        let u = url.clone();
        // A playlist is tiny and says nothing about the video, so streams are not probed
        let is_stream = crate::hls::is_hls_url(&url) || crate::dash::is_dash_url(&url);
        if !is_stream {
            std::thread::spawn(move || {
                let _ = tx.send(net::probe(&u));
            });
        }
        self.file_info = Some(FileInfo {
            top_frames: 4,
            url,
            file_name,
            category,
            save_dir: self.settings.folder_for(category).display().to_string(),
            description: String::new(),
            probe: None,
            waiting: if is_stream { None } else { Some(rx) },
            error: None,
            duplicate,
            name_fixed: false,
            category_fixed: false,
        });
    }

    fn selected_handles(&self) -> Vec<Handle> {
        self.downloads.iter().filter(|h| self.selected.contains(&h.d.lock().unwrap().id)).cloned().collect()
    }

    /// A start asked for by the user.
    fn resume(&mut self, h: &Handle) {
        let id = h.d.lock().unwrap().id;
        self.held.remove(&id);
        self.auto_retries.remove(&id);
        self.retry_at.remove(&id);
        engine::start(h);
    }

    /// A stop asked for by the user: nothing starts the file again by itself.
    fn pause(&mut self, h: &Handle) {
        let id = h.d.lock().unwrap().id;
        self.held.insert(id);
        self.retry_at.remove(&id);
        engine::stop(h);
    }

    fn resume_selected(&mut self) {
        for h in self.selected_handles() {
            self.resume(&h);
        }
    }

    fn stop_selected(&mut self) {
        for h in self.selected_handles() {
            self.pause(&h);
        }
    }

    fn stop_all(&mut self) {
        self.queues_running.clear();
        self.retry_at.clear();
        for h in self.downloads.clone() {
            if h.d.lock().unwrap().is_running() {
                self.pause(&h);
            } else {
                engine::stop(&h);
            }
        }
    }

    fn delete(&mut self, ids: &[u64], with_files: bool) {
        self.downloads.retain(|h| {
            let d = h.d.lock().unwrap();
            if !ids.contains(&d.id) {
                return true;
            }
            engine::stop(h);
            if d.status != Status::Complete {
                let _ = std::fs::remove_file(d.temp_path());
            } else if with_files {
                let _ = std::fs::remove_file(d.final_path());
            }
            false
        });
        for id in ids {
            self.selected.remove(id);
        }
        self.progress.retain(|id| !ids.contains(id));
    }

    /// Starts every queue (scheduler, menus).
    fn start_queue(&mut self) {
        let ids: Vec<u32> = self.settings.queues.iter().map(|q| q.id).collect();
        for id in ids {
            self.start_queue_id(id);
        }
    }

    fn stop_queue(&mut self) {
        self.queues_running.clear();
        for h in &self.downloads {
            if h.d.lock().unwrap().in_queue {
                engine::stop(h);
            }
        }
    }

    fn start_queue_id(&mut self, id: u32) {
        self.queues_running.insert(id);
        self.queue_started.insert(id, Instant::now());
        self.queues_worked.remove(&id);
        for h in &self.downloads {
            let d = h.d.lock().unwrap();
            if d.queue_id == id {
                self.retry_counts.remove(&d.id);
                self.held.remove(&d.id);
            }
        }
    }

    fn stop_queue_id(&mut self, id: u32) {
        self.queues_running.remove(&id);
        for h in &self.downloads {
            let d = h.d.lock().unwrap();
            if d.in_queue && d.queue_id == id {
                engine::stop(h);
            }
        }
    }

    fn queue_download_ids(&self, queue_id: u32) -> Vec<u64> {
        self.downloads.iter().filter_map(|h| { let d = h.d.lock().unwrap(); (d.in_queue && d.queue_id == queue_id).then_some(d.id) }).collect()
    }

    fn delete_queue(&mut self, id: u32) {
        if id == MAIN_QUEUE_ID {
            return;
        }
        self.queues_running.remove(&id);
        for h in &self.downloads {
            let mut d = h.d.lock().unwrap();
            if d.queue_id == id {
                d.queue_id = MAIN_QUEUE_ID;
            }
        }
        self.settings.queues.retain(|q| q.id != id);
        self.view = View::Queue(MAIN_QUEUE_ID);
    }

    fn queue_edit_dialog(&mut self, ctx: &egui::Context) {
        let Some((target, name)) = &mut self.queue_edit else { return };
        let target = *target;
        let mut ok = false;
        let mut cancel = false;
        let closed = popup::dialog(ctx, "queue_edit", if target.is_some() { tr("Rename") } else { tr("New queue") }, 320.0, |ui| {
            let r = ui.add_sized([280.0, 22.0], egui::TextEdit::singleline(name).hint_text(tr("Queue name")));
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                ok = true;
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ok |= ui.add_enabled(!name.trim().is_empty(), egui::Button::new(tr("    OK    "))).clicked();
                cancel = ui.button(tr("Cancel")).clicked();
            });
        });
        cancel |= closed;
        if cancel {
            self.queue_edit = None;
        } else if ok {
            let (_, name) = self.queue_edit.take().unwrap();
            if name.trim().is_empty() {
                return;
            }
            match target {
                Some(id) => {
                    if let Some(q) = self.settings.queues.iter_mut().find(|q| q.id == id) {
                        q.name = name.trim().to_string();
                    }
                }
                None => {
                    let id = self.settings.add_queue(&name);
                    self.view = View::Queue(id);
                }
            }
            self.save_state();
        }
    }

    /// The queue the toolbar buttons act on: the one shown in the list, else the main queue.
    fn current_queue(&self) -> u32 {
        match self.view {
            View::Queue(id) => id,
            _ => MAIN_QUEUE_ID,
        }
    }

    fn matches_view(&self, d: &Download) -> bool {
        let query = self.search.trim().to_lowercase();
        if !query.is_empty() && ![&d.file_name, &d.url, &d.description].iter().any(|s| s.to_lowercase().contains(&query)) {
            return false;
        }
        let cat_ok = |c: Option<Category>| c.is_none_or(|c| c == d.category);
        match self.view {
            View::All(c) => cat_ok(c),
            View::Unfinished(c) => d.status != Status::Complete && cat_ok(c),
            View::Finished(c) => d.status == Status::Complete && cat_ok(c),
            View::Queue(id) => d.in_queue && d.queue_id == id,
            View::Grabber(source) => d.source != Source::Manual && source.is_none_or(|s| s == d.source),
        }
    }

    /// Runs every frame: speed samples, queue, scheduler, clipboard, saving, finished downloads.
    fn tick(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        let mut any_running = false;
        for h in &self.downloads {
            let mut d = h.d.lock().unwrap();
            let bytes = d.downloaded();
            let entry = self.samples.entry(d.id).or_insert((now, bytes));
            let dt = now.duration_since(entry.0).as_secs_f64();
            if dt >= 1.0 {
                let inst = bytes.saturating_sub(entry.1) as f64 / dt;
                d.speed = if d.is_running() { if d.speed > 0.0 { d.speed * 0.4 + inst * 0.6 } else { inst } } else { 0.0 };
                *entry = (now, bytes);
            }
            any_running |= d.is_running();
            if d.is_running() {
                self.ran.insert(d.id);
            }
            let prev = self.statuses.insert(d.id, d.status);
            if d.status == Status::Error && prev.is_some_and(|p| p != Status::Error) {
                sound::play(&self.settings.sounds.failed);
                // a running queue retries by its own schedule
                let queued = d.in_queue && self.queues_running.contains(&d.queue_id);
                let tries = self.auto_retries.get(&d.id).copied().unwrap_or(0);
                if self.settings.auto_retry && !queued && !self.held.contains(&d.id) && tries < self.settings.auto_retries && !permanent_error(&d.message) {
                    self.retry_at.insert(d.id, now + RETRY_AFTER);
                }
            }
            if d.status == Status::Complete {
                self.auto_retries.remove(&d.id);
            }
            if d.status == Status::Complete && prev.is_some_and(|p| p != Status::Complete) {
                sound::play(&self.settings.sounds.complete);
                if self.settings.should_scan(&d.file_name) {
                    run_after_download(&self.settings.antivirus_cmd, &d.final_path());
                }
            }
            if d.status == Status::Complete && prev.is_some_and(|p| p != Status::Complete) {
                if self.settings.show_complete_dialog && self.progress.contains(&d.id) && !self.complete.contains(&d.id) {
                    self.complete.push(d.id);
                }
                self.progress.retain(|id| *id != d.id);
            }
        }

        let minute = chrono::Local::now().format("%H:%M").to_string();
        if minute != self.last_minute {
            if !self.last_minute.is_empty() {
                self.run_schedules(&minute);
            }
            self.last_minute = minute;
        }

        let due: Vec<u64> = self.retry_at.iter().filter(|(_, at)| now >= **at).map(|(id, _)| *id).collect();
        for id in due {
            self.retry_at.remove(&id);
            let Some(h) = self.find(id) else { continue };
            if h.d.lock().unwrap().status == Status::Error {
                *self.auto_retries.entry(id).or_insert(0) += 1;
                // so that a second failure is noticed even when it comes at once
                self.statuses.insert(id, Status::Connecting);
                engine::start(&h);
            }
        }

        self.poll_grabbers();
        self.run_queues();
        if std::mem::take(&mut self.exit_requested) {
            self.really_exit = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        if self.settings.watch_clipboard && now.duration_since(self.last_clip_check) >= CLIPBOARD_EVERY && self.file_info.is_none() && self.add_url.is_none() {
            self.last_clip_check = now;
            if let Some(text) = self.clipboard.as_mut().and_then(|c| c.get_text().ok()) {
                if text != self.last_clip {
                    self.last_clip = text.clone();
                    if net::looks_like_url(&text) && self.settings.is_auto_type(&net::file_name_from_url(text.trim())) && !self.settings.is_excluded_site(text.trim()) {
                        self.open_file_info(text);
                    }
                }
            }
        }

        if now.duration_since(self.last_save) >= SAVE_EVERY {
            self.last_save = now;
            self.save_state();
        }

        self.poll_background_checks();

        // Pick up downloads sent by the browser extension
        while let Ok(req) = self.server_rx.try_recv() {
            self.incoming.push_back(req);
        }
        while let Some(req) = self.incoming.pop_front() {
            if !net::looks_like_url(&req.url) {
                continue;
            }
            if req.grab {
                self.open_site_grabber(&req.url);
                crate::tray::show_main();
                continue;
            }
            if !self.settings.show_start_dialog {
                let description = if req.description.is_empty() { req.referrer.clone() } else { req.description.clone() };
                self.add_direct(&req.url, &req.file_name, description);
                continue;
            }
            // one info window at a time: the other links wait for their turn
            if self.file_info.is_some() {
                self.incoming.push_front(req);
                break;
            }
            // Only the info window comes up; the main window stays where it is (even in the tray)
            self.open_file_info(req.url.clone());
            // Pre-fill description with referrer so the user can see where it came from
            if let Some(fi) = self.file_info.as_mut() {
                if !req.description.is_empty() {
                    fi.description = req.description.clone();
                } else if !req.referrer.is_empty() {
                    fi.description = req.referrer.clone();
                }
                if !req.file_name.is_empty() {
                    fi.file_name = stream_file_name(&fi.url, &req.file_name);
                    fi.category = Category::for_file(&fi.file_name);
                    fi.save_dir = self.settings.folder_for(fi.category).display().to_string();
                    fi.name_fixed = true;
                }
            }
        }

        // Download quota: stop everything once the limit of the current time window is used up
        // bytes really transferred: the size of the list says nothing about this time window
        let total = engine::TRANSFERRED.load(std::sync::atomic::Ordering::Relaxed);
        if self.settings.quota.enabled {
            if now.duration_since(self.quota_window_start) >= Duration::from_secs(self.settings.quota.hours * 3600) {
                self.quota_window_start = now;
                self.quota_bytes = 0;
                self.quota_hit = false;
            }
            self.quota_bytes += total.saturating_sub(self.quota_last_total);
            if !self.quota_hit && self.quota_bytes >= self.settings.quota.megabytes * 1024 * 1024 {
                self.quota_hit = true;
                self.stop_all();
            }
        } else {
            self.quota_hit = false;
        }
        self.quota_last_total = total;
        if self.quota_hit {
            let mut ok = false;
            let closed = popup::dialog(ctx, "quota_hit", tr("Download limit reached"), 420.0, |ui| {
                ui.label(format!("{} MB were downloaded in the last {} hour(s). Downloads were stopped.", self.settings.quota.megabytes, self.settings.quota.hours));
                ok = ui.button(tr("OK")).clicked();
            });
            ok |= closed;
            if ok {
                self.quota_hit = false;
                self.quota_window_start = now;
                self.quota_bytes = 0;
            }
        }

        // "When done" action: fires once, when the last running download finishes
        let queue_waiting = !self.queues_running.is_empty() && self.downloads.iter().any(|h| { let d = h.d.lock().unwrap(); d.in_queue && d.status != Status::Complete });
        if any_running || queue_waiting || !self.retry_at.is_empty() {
            self.had_running = true;
        } else if self.had_running {
            self.had_running = false;
            // pausing is not finishing: no shutdown when the user stopped one of these files
            let paused = self.ran.drain().filter(|id| self.held.contains(id)).count() > 0;
            match self.after_all {
                AfterAll::Nothing => {}
                _ if paused => {}
                AfterAll::ExitApp => {
                    self.really_exit = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                power => self.power_countdown = Some((power, self.after_force, Instant::now())),
            }
        }
        if let Some((action, force, started)) = self.power_countdown {
            let left = POWER_COUNTDOWN_SECS.saturating_sub(started.elapsed().as_secs());
            let mut cancel = false;
            let closed = popup::dialog(ctx, "countdown", tr("Downloads finished"), 380.0, |ui| {
                ui.label(format!("The computer will do: {} in {left} seconds.", action.label()));
                cancel = ui.button(tr("Cancel")).clicked();
            });
            cancel |= closed;
            if cancel {
                self.power_countdown = None;
                self.after_all = AfterAll::Nothing;
            } else if left == 0 {
                self.power_countdown = None;
                self.after_all = AfterAll::Nothing;
                action.run(force);
            }
            ctx.request_repaint_after(Duration::from_millis(500));
        }

        let searching = self.site_grabber.as_ref().is_some_and(Grabber::searching) || self.list_grabber.as_ref().is_some_and(Grabber::searching);
        ctx.request_repaint_after(if any_running || searching { Duration::from_millis(250) } else { Duration::from_secs(1) });
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::menu::bar(ui, |ui| {
            ui.menu_button(tr("Tasks"), |ui| {
                if ui.button(tr("Add new download...")).clicked() {
                    self.show_add_url();
                    ui.close_menu();
                }
                ui.menu_button(tr("Grabber"), |ui| {
                    if let Some(mode) = grabber::grabber_menu_choices(ui) { self.open_grabber(mode); }
                });
                if ui.button(tr("Add batch download from clipboard")).clicked() {
                    self.add_batch_from_clipboard();
                    ui.close_menu();
                }
                ui.separator();
                if ui.button(tr("Export list...")).clicked() {
                    self.export_list();
                    ui.close_menu();
                }
                if ui.button(tr("Import list...")).clicked() {
                    self.import_list();
                    ui.close_menu();
                }
                if ui.button(tr("Export links to clipboard")).clicked() {
                    self.export_to_clipboard();
                    ui.close_menu();
                }
                if ui.button(tr("Import links from clipboard")).clicked() {
                    self.import_from_clipboard();
                    ui.close_menu();
                }
                ui.separator();
                if ui.button(tr("Exit")).clicked() {
                    self.really_exit = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button(tr("File"), |ui| {
                let has = !self.selected.is_empty();
                if ui.add_enabled(has, egui::Button::new(tr("Download now"))).clicked() {
                    self.resume_selected();
                    ui.close_menu();
                }
                if ui.add_enabled(has, egui::Button::new(tr("Stop download"))).clicked() {
                    self.stop_selected();
                    ui.close_menu();
                }
                if ui.add_enabled(has, egui::Button::new(tr("Remove"))).clicked() {
                    self.confirm_delete = Some((self.selected.iter().copied().collect(), false));
                    ui.close_menu();
                }
            });
            ui.menu_button(tr("Downloads"), |ui| {
                if ui.checkbox(&mut self.settings.slow_mode, tr("Slow mode")).changed() {
                    engine::GLOBAL_LIMIT_KBPS.store(self.settings.effective_speed_limit() as u64, std::sync::atomic::Ordering::Relaxed);
                    self.save_state();
                }
                if ui.button(tr("Stop all")).clicked() {
                    self.stop_all();
                    ui.close_menu();
                }
                if ui.button(tr("Delete all completed")).clicked() {
                    let ids: Vec<u64> = self.downloads.iter().filter_map(|h| { let d = h.d.lock().unwrap(); (d.status == Status::Complete).then_some(d.id) }).collect();
                    self.delete(&ids, false);
                    ui.close_menu();
                }
                ui.separator();
                if ui.button(tr("Start queue")).clicked() {
                    self.start_queue();
                    ui.close_menu();
                }
                if ui.button(tr("Stop queue")).clicked() {
                    self.stop_queue();
                    ui.close_menu();
                }
                if ui.button(tr("Scheduler...")).clicked() {
                    self.open_queue_window(self.current_queue());
                    ui.close_menu();
                }
                ui.separator();
                if ui.button(tr("Options...")).clicked() {
                    self.options = Some((self.settings.clone(), OptionsTab::General));
                    ui.close_menu();
                }
            });
            ui.menu_button(tr("View"), |ui| {
                if ui.button(tr("All downloads")).clicked() {
                    self.view = View::All(None);
                    ui.close_menu();
                }
                if ui.button(tr("Main download queue")).clicked() {
                    self.view = View::Queue(MAIN_QUEUE_ID);
                    ui.close_menu();
                }
                ui.separator();
                ui.menu_button(tr("Language"), |ui| {
                    for l in [Language::English, Language::Persian] {
                        if ui.radio(self.settings.language == l, l.label()).clicked() {
                            self.settings.language = l;
                            i18n::set_language(l);
                            self.save_state();
                            ui.close_menu();
                        }
                    }
                });
            });
            ui.menu_button(tr("Extensions"), |ui| {
                if ui.button(tr("Install Firefox extension")).clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(FIREFOX_ADDON_URL));
                    ui.close_menu();
                }
                if ui.button(tr("Install Chrome extension")).on_hover_text(tr("Opens the extension folder and Chrome's extensions page: turn on Developer mode, then Load unpacked.")).clicked() {
                    open_chrome_extensions();
                    ui.close_menu();
                }
            });
            ui.menu_button(tr("Help"), |ui| {
                if ui.button(tr("Check for updates...")).clicked() {
                    self.check_for_updates();
                    ui.close_menu();
                }
                if ui.button(tr("About")).clicked() {
                    self.about = true;
                    ui.close_menu();
                }
            });
            ui.menu_button(tr("Registration"), |ui| {
                ui.label(tr("This rebuild is free; nothing to register."));
            });
        });
    }

    fn show_add_url(&mut self) {
        let clip = self.clipboard.as_mut().and_then(|c| c.get_text().ok()).filter(|t| net::looks_like_url(t)).unwrap_or_default();
        self.add_url = Some(clip.trim().to_string());
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let has = !self.selected.is_empty();
        let any_running = self.downloads.iter().any(|h| h.d.lock().unwrap().is_running());
        let theme = self.settings.theme;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if widgets::tool_button(ui, Icon::AddUrl, &tr("Add URL"), true, theme).clicked() {
                self.show_add_url();
            }
            if widgets::tool_button(ui, Icon::Resume, &tr("Resume"), has, theme).clicked() {
                self.resume_selected();
            }
            if widgets::tool_button(ui, Icon::Stop, &tr("Stop"), has, theme).clicked() {
                self.stop_selected();
            }
            if widgets::tool_button(ui, Icon::StopAll, &tr("Stop All"), any_running, theme).clicked() {
                self.stop_all();
            }
            if widgets::tool_button(ui, Icon::Delete, &tr("Delete"), has, theme).clicked() {
                self.confirm_delete = Some((self.selected.iter().copied().collect(), false));
            }
            ui.separator();
            if widgets::tool_button(ui, Icon::Options, &tr("Options"), true, theme).clicked() {
                self.options = Some((self.settings.clone(), OptionsTab::General));
            }
            if widgets::tool_button(ui, Icon::Scheduler, &tr("Scheduler"), true, theme).clicked() {
                self.open_queue_window(self.current_queue());
            }
            let cur_queue = self.current_queue();
            let cur_running = self.queues_running.contains(&cur_queue);
            if widgets::tool_button(ui, Icon::StartQueue, &tr("Start Queue"), !cur_running, theme).clicked() {
                self.start_queue_id(cur_queue);
            }
            if widgets::tool_button(ui, Icon::StopQueue, &tr("Stop Queue"), cur_running, theme).clicked() {
                self.stop_queue_id(cur_queue);
            }
            ui.separator();
            let grabber_button = widgets::tool_button(ui, Icon::Grabber, &tr("Grabber"), true, theme);
            egui::menu::MenuRoot::stationary_click_interaction(&grabber_button, &mut self.grabber_menu);
            let mut grabber_choice = None;
            if let Some(root) = &*self.grabber_menu {
                let (response, _) = root.show(&grabber_button, |ui| {
                    grabber_choice = grabber::grabber_menu_choices(ui);
                });
                egui::menu::MenuRoot::handle_menu_response(&mut self.grabber_menu, response);
            }
            if let Some(mode) = grabber_choice { self.open_grabber(mode); }
            if widgets::tool_button(ui, Icon::TellFriend, &tr("Tell a Friend"), true, theme).clicked() {
                self.tell_friend = true;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = tr(if theme == crate::model::Theme::Dark { "Light" } else { "Dark" });
                if widgets::tool_button(ui, Icon::ThemeToggle, &label, true, theme).clicked() {
                    self.settings.theme = match theme {
                        crate::model::Theme::Dark  => crate::model::Theme::Light,
                        crate::model::Theme::Light => crate::model::Theme::Dark,
                    };
                    ctx.set_visuals(widgets::make_visuals(self.settings.theme));
                }
            });
        });
    }

    fn categories(&mut self, ui: &mut egui::Ui) {
        let theme = self.settings.theme;
        let pal = widgets::palette(theme);
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            ui.label(RichText::new(tr("Categories")).strong().color(pal.text));
        });
        ui.separator();
        let folder = Color32::from_rgb(200, 165, 60);
        let snapshot: Vec<(Status, bool, Source)> = self.downloads.iter().map(|h| { let d = h.d.lock().unwrap(); (d.status, d.in_queue, d.source) }).collect();
        let count = |f: &dyn Fn(Status, bool) -> bool| snapshot.iter().filter(|(s, q, _)| f(*s, *q)).count();
        let groups: [(fn(Option<Category>) -> View, &str, bool); 3] = [(View::All, "All Downloads", self.open_all), (View::Unfinished, "Unfinished", self.open_unfinished), (View::Finished, "Finished", self.open_finished)];
        for (gi, (make, name, open)) in groups.into_iter().enumerate() {
            let n = match gi {
                0 => count(&|_, _| true),
                1 => count(&|s, _| s != Status::Complete),
                _ => count(&|s, _| s == Status::Complete),
            };
            let label = if n > 0 { format!("{} ({n})", tr(name)) } else { tr(name) };
            let (clicked, arrow, _) = widgets::tree_item(ui, 0, Some(open), folder, &label, self.view == make(None), theme);
            if clicked {
                self.view = make(None);
            }
            if arrow {
                match gi {
                    0 => self.open_all = !self.open_all,
                    1 => self.open_unfinished = !self.open_unfinished,
                    _ => self.open_finished = !self.open_finished,
                }
            }
            if open {
                for c in Category::ALL {
                    if widgets::tree_item(ui, 1, None, widgets::category_color(c), &tr(c.name()), self.view == make(Some(c)), theme).0 {
                        self.view = make(Some(c));
                    }
                }
            }
        }
        let grabbed = snapshot.iter().filter(|(_, _, s)| *s != Source::Manual).count();
        let label = if grabbed > 0 { format!("{} ({grabbed})", tr("Grabber projects")) } else { tr("Grabber projects") };
        let mut open_mode = None;
        let (clicked, arrow, resp) = widgets::tree_item(ui, 0, Some(self.open_grabbed), folder, &label, self.view == View::Grabber(None), theme);
        if clicked {
            self.view = View::Grabber(None);
        }
        if arrow {
            self.open_grabbed = !self.open_grabbed;
        }
        resp.context_menu(|ui| {
            if let Some(mode) = grabber::grabber_menu_choices(ui) {
                open_mode = Some(mode);
            }
        });
        if self.open_grabbed {
            for (source, name, mode) in [(Source::Site, "Websites", GrabberMode::Site), (Source::LinkList, "Link lists", GrabberMode::List)] {
                let n = snapshot.iter().filter(|(_, _, s)| *s == source).count();
                let label = if n > 0 { format!("{} ({n})", tr(name)) } else { tr(name) };
                let (clicked, _, resp) = widgets::tree_item(ui, 1, None, Color32::from_rgb(0, 170, 190), &label, self.view == View::Grabber(Some(source)), theme);
                if clicked {
                    self.view = View::Grabber(Some(source));
                }
                resp.context_menu(|ui| {
                    if ui.button(tr("New search...")).clicked() {
                        open_mode = Some(mode);
                        ui.close_menu();
                    }
                });
            }
            ui.horizontal(|ui| {
                ui.add_space(14.0);
                if ui.small_button(tr("Site grabber")).clicked() {
                    open_mode = Some(GrabberMode::Site);
                }
                if ui.small_button(tr("Link list")).clicked() {
                    open_mode = Some(GrabberMode::List);
                }
            });
        }
        if let Some(mode) = open_mode {
            self.open_grabber(mode);
        }
        let (_, arrow, resp) = widgets::tree_item(ui, 0, Some(self.open_queues), folder, &tr("Queues"), false, theme);
        if arrow {
            self.open_queues = !self.open_queues;
        }
        self.queue_context_menu(&resp, None);
        if self.open_queues {
            let queues = self.settings.queues.clone();
            for q in &queues {
                let n = self.downloads.iter().filter(|h| { let d = h.d.lock().unwrap(); d.in_queue && d.queue_id == q.id }).count();
                let label = if n > 0 { format!("{} ({n})", tr(&q.name)) } else { tr(&q.name) };
                let (clicked, _, resp) = widgets::tree_item(ui, 1, None, Color32::from_rgb(80, 150, 220), &label, self.view == View::Queue(q.id), theme);
                if clicked || resp.secondary_clicked() {
                    self.view = View::Queue(q.id);
                }
                self.queue_context_menu(&resp, Some(q.id));
                self.queue_drop_target(ui, resp.rect, q.id);
            }
            ui.horizontal(|ui| {
                ui.add_space(14.0);
                if ui.small_button(tr("New")).on_hover_text(tr("Create a queue")).clicked() {
                    self.queue_edit = Some((None, String::new()));
                }
                if let View::Queue(id) = self.view {
                    if ui.small_button(tr("Rename")).clicked() {
                        self.queue_edit = Some((Some(id), self.settings.queue_name(id)));
                    }
                    if id != MAIN_QUEUE_ID && ui.small_button(tr("Delete")).on_hover_text(tr("Delete this queue; its files go back to the main queue")).clicked() {
                        self.delete_queue(id);
                    }
                    let ids = self.queue_download_ids(id);
                    if ui.add_enabled(!ids.is_empty(), egui::Button::new(tr("Clear")).small()).on_hover_text(tr("Delete all downloads in this queue from the list")).clicked() {
                        self.confirm_delete = Some((ids, false));
                    }
                }
            });
        }
    }

    /// Highlights a queue under dragged rows and moves them there when the mouse is released.
    fn queue_drop_target(&mut self, ui: &egui::Ui, rect: egui::Rect, queue_id: u32) {
        // Normal hover is off while another widget is dragged, so the pointer position is tested directly
        if self.row_drag.is_empty() || !ui.input(|i| i.pointer.latest_pos()).is_some_and(|p| rect.contains(p) && ui.clip_rect().contains(p)) {
            return;
        }
        let color = widgets::palette(self.settings.theme).list_sel_border;
        ui.painter().rect_stroke(rect, 0.0, egui::Stroke::new(2.0_f32, color), egui::StrokeKind::Inside);
        if ui.input(|i| i.pointer.primary_released()) {
            for id in std::mem::take(&mut self.row_drag) {
                if let Some(h) = self.find(id) {
                    let mut d = h.d.lock().unwrap();
                    // Finished files cannot be queued, same as in the row menu
                    if d.status != Status::Complete {
                        d.in_queue = true;
                        d.queue_id = queue_id;
                    }
                }
            }
        }
    }

    /// Right-click menu of the queues tree; `None` is the "Queues" node, which stands for all queues.
    fn queue_context_menu(&mut self, resp: &egui::Response, queue: Option<u32>) {
        resp.context_menu(|ui| {
            let matches = |d: &Download| d.in_queue && queue.is_none_or(|id| d.queue_id == id);
            let running = queue.map_or(!self.queues_running.is_empty(), |id| self.queues_running.contains(&id))
                || self.downloads.iter().any(|h| { let d = h.d.lock().unwrap(); matches(&d) && d.is_running() });
            let ids = queue.map(|id| self.queue_download_ids(id)).unwrap_or_default();
            let item = |ui: &mut egui::Ui, label: &str, enabled: bool| {
                let clicked = ui.add_enabled(enabled, egui::Button::new(tr(label))).clicked();
                if clicked {
                    ui.close_menu();
                }
                clicked
            };
            if item(ui, "Start now", true) {
                match queue {
                    Some(id) => self.start_queue_id(id),
                    None => self.start_queue(),
                }
            }
            if item(ui, "Stop", running) {
                match queue {
                    Some(id) => self.stop_queue_id(id),
                    None => self.stop_queue(),
                }
            }
            ui.separator();
            if item(ui, "Edit queue", queue.is_some()) {
                if let Some(id) = queue {
                    self.open_queue_window(id);
                }
            }
            if item(ui, "Schedule", true) {
                self.open_queue_window(queue.unwrap_or(MAIN_QUEUE_ID));
            }
            ui.separator();
            if item(ui, "Clear", !ids.is_empty()) {
                self.confirm_delete = Some((ids, false));
            }
            ui.separator();
            if item(ui, "Create new queue", true) {
                self.queue_edit = Some((None, String::new()));
            }
        });
    }

    fn list(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(tr("Search downloads"));
            let search = ui.add(egui::TextEdit::singleline(&mut self.search).id_salt("download_search").hint_text(tr("Name, URL or description")));
            if ui.ctx().input(|i| i.modifiers.command && i.key_pressed(egui::Key::F)) {
                search.request_focus();
            }
            if search.changed() { self.selected.clear(); }
            if ui.add_enabled(!self.search.is_empty(), egui::Button::new(tr("Clear"))).clicked() {
                self.search.clear();
                self.selected.clear();
            }
        });
        let mut rows: Vec<Download> = self.downloads.iter().map(|h| h.d.lock().unwrap().clone()).filter(|d| self.matches_view(d)).collect();
        if let Some((column, descending)) = self.sort {
            rows.sort_by(|a, b| {
                let order = compare_rows(a, b, column);
                if descending { order.reverse() } else { order }
            });
        }
        let sort = self.sort;
        let mut sort_click: Option<usize> = None;
        let mut clicked: Option<(u64, bool)> = None;
        let mut clicked_shift = false;
        let mut drag_start: Option<u64> = None;
        let mut drag_on_name = false;
        let mut row_rects: Vec<(u64, egui::Rect)> = Vec::new();
        let mut size_rect: Option<egui::Rect> = None;
        let mut double: Option<u64> = None;
        let mut context: Option<(u64, &'static str)> = None;
        let mut queue_move: Option<(u64, u32)> = None;
        let queues = self.settings.queues.clone();
        let pal = widgets::palette(self.settings.theme);
        let painter = ui.painter().clone();
        let sep_color = pal.border;
        ui.style_mut().interaction.selectable_labels = false;
        let area = ui.available_rect_before_wrap();
        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .sense(egui::Sense::click_and_drag())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::initial(290.0).at_least(120.0).clip(true))
            .column(Column::initial(85.0).at_least(50.0))
            .column(Column::initial(90.0).at_least(50.0))
            .column(Column::initial(95.0).at_least(50.0))
            .column(Column::initial(95.0).at_least(50.0))
            .column(Column::initial(115.0).at_least(60.0))
            .column(Column::initial(55.0).at_least(40.0))
            .column(Column::remainder().clip(true))
            .header(22.0, |mut h| {
                let hdr_color = widgets::palette(self.settings.theme).text_header;
                for (column, title) in ["File Name", "Size", "Status", "Time left", "Transfer rate", "Last Try Date", "Queue", "Description"].into_iter().enumerate() {
                    let (rect, _) = h.col(|ui| {
                        let arrow = match sort {
                            Some((c, descending)) if c == column => if descending { " ⬇" } else { " ⬆" },
                            _ => "",
                        };
                        let text = RichText::new(format!("{}{arrow}", tr(title))).color(hdr_color).strong();
                        if ui.add(egui::Label::new(text).sense(egui::Sense::click())).clicked() {
                            sort_click = Some(column);
                        }
                    });
                    if title == "Size" {
                        size_rect = Some(rect);
                    }
                }
            })
            .body(|body| {
                body.rows(21.0, rows.len(), |mut row| {
                    let d = &rows[row.index()];
                    row.set_selected(self.selected.contains(&d.id));
                    let mut name_end = 0.0_f32;
                    let (name_rect, _) = row.col(|ui| {
                        widgets::file_icon(ui, d.category);
                        name_end = ui.label(&d.file_name).rect.right();
                    });
                    row.col(|ui| {
                        ui.label(d.size.map(widgets::fmt_size).unwrap_or_default());
                    });
                    row.col(|ui| {
                        ui.label(status_text(d));
                    });
                    row.col(|ui| {
                        ui.label(d.time_left_secs().map(widgets::fmt_time_left).unwrap_or_default());
                    });
                    row.col(|ui| {
                        ui.label(widgets::fmt_speed(d.speed));
                    });
                    row.col(|ui| {
                        ui.label(&d.last_try);
                    });
                    row.col(|ui| {
                        if d.in_queue {
                            ui.label(RichText::new(tr("✓")).color(Color32::from_rgb(0, 200, 120)));
                        }
                    });
                    row.col(|ui| {
                        ui.label(&d.description);
                    });
                    let resp = row.response();
                    // Row separator line
                    let r = resp.rect;
                    painter.line_segment(
                        [egui::pos2(r.min.x, r.max.y - 0.5), egui::pos2(r.max.x, r.max.y - 0.5)],
                        egui::Stroke::new(1.0_f32, sep_color),
                    );
                    row_rects.push((d.id, resp.rect));
                    if resp.drag_started() {
                        drag_start = Some(d.id);
                        drag_on_name = resp.ctx.input(|i| i.pointer.press_origin()).is_some_and(|p| p.x >= name_rect.left() && p.x <= name_end.min(name_rect.right()));
                    }
                    if resp.clicked() {
                        clicked = Some((d.id, resp.ctx.input(|i| i.modifiers.command)));
                        clicked_shift = resp.ctx.input(|i| i.modifiers.shift);
                    }
                    if resp.double_clicked() {
                        double = Some(d.id);
                    }
                    let id = d.id;
                    let complete = d.status == Status::Complete;
                    let in_queue = d.in_queue;
                    let running = d.is_running();
                    resp.context_menu(|ui| {
                        let mut item = |ui: &mut egui::Ui, label: &str, enabled: bool, key: &'static str| {
                            if ui.add_enabled(enabled, egui::Button::new(tr(label))).clicked() {
                                context = Some((id, key));
                                ui.close_menu();
                            }
                        };
                        item(ui, "Open", complete, "Open");
                        item(ui, "Open with...", complete, "Open with");
                        item(ui, "Open folder", true, "Open folder");
                        ui.separator();
                        item(ui, "Move/Rename...    (Ctrl+M)", !running, "Rename");
                        item(ui, "Redownload", !running, "Redownload");
                        ui.separator();
                        item(ui, "Resume", !complete && !running, "Resume");
                        item(ui, "Stop", running, "Stop");
                        item(ui, "Show progress", !complete, "Show progress");
                        item(ui, "Refresh download address...", !complete && !running, "Refresh address");
                        ui.separator();
                        let queue_label = if in_queue { "Remove from queue" } else { "Add to queue" };
                        item(ui, queue_label, !complete, queue_label);
                        ui.add_enabled_ui(!complete, |ui| {
                            ui.menu_button(tr("Move to queue"), |ui| {
                                for q in &queues {
                                    if ui.button(tr(&q.name)).clicked() {
                                        queue_move = Some((id, q.id));
                                        ui.close_menu();
                                    }
                                }
                            });
                        });
                        item(ui, "Delete", true, "Delete");
                        ui.separator();
                        item(ui, "Copy URL", true, "Copy URL");
                        item(ui, "Properties", true, "Properties");
                        ui.menu_button(tr("Download priority"), |ui| {
                            for (label, action) in [("High", "Priority high"), ("Normal", "Priority normal"), ("Low", "Priority low")] {
                                item(ui, label, !complete, action);
                            }
                        });
                        ui.menu_button(tr("On double-click:"), |ui| {
                            for (label, action) in [("Open file", "Double-click open file"), ("Open folder", "Double-click open folder"), ("Show progress", "Double-click progress")] {
                                item(ui, label, true, action);
                            }
                        });
                    });
                });
            });
        if let Some(r) = size_rect {
            self.size_col_x = Some((r.left(), r.width()));
        }
        if let Some(column) = sort_click {
            self.sort = match self.sort {
                Some((c, false)) if c == column => Some((column, true)),
                Some((c, true)) if c == column => None,
                _ => Some((column, false)),
            };
        }
        let index_of = |id: u64| rows.iter().position(|d| d.id == id);
        if let Some((id, add)) = clicked {
            // Without an earlier click, the range starts at the first selected row on screen
            let anchor = self.last_clicked.and_then(index_of).or_else(|| rows.iter().position(|d| self.selected.contains(&d.id)));
            match (clicked_shift, anchor, index_of(id)) {
                // Shift+click selects the whole range from the last clicked row
                (true, Some(a), Some(b)) => {
                    if !add {
                        self.selected.clear();
                    }
                    for d in &rows[a.min(b)..=a.max(b)] {
                        self.selected.insert(d.id);
                    }
                }
                _ => {
                    if add {
                        if !self.selected.insert(id) {
                            self.selected.remove(&id);
                        }
                    } else {
                        self.selected.clear();
                        self.selected.insert(id);
                    }
                    self.last_clicked = Some(id);
                }
            }
        }
        // Drag over the rows with the mouse: everything between the first row and the one under the pointer
        // A press with Shift must keep the earlier anchor, otherwise the range collapses to one row
        if let Some(id) = drag_start.filter(|_| !ui.input(|i| i.modifiers.shift)) {
            // Dragging a selected row or a file name moves rows; dragging elsewhere selects a range
            if self.selected.contains(&id) || drag_on_name {
                if !self.selected.contains(&id) {
                    self.selected.clear();
                    self.selected.insert(id);
                }
                self.row_drag = rows.iter().map(|d| d.id).filter(|i| self.selected.contains(i)).collect();
            } else {
                self.drag_anchor = Some(id);
            }
            self.last_clicked = Some(id);
        }
        // The sidebar is drawn before this list, so a drop on a queue has already been handled
        if !self.row_drag.is_empty() {
            if !ui.input(|i| i.pointer.primary_down()) {
                self.row_drag.clear();
            } else if let Some(pos) = ui.input(|i| i.pointer.latest_pos()) {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                let count = self.row_drag.len();
                egui::Area::new(egui::Id::new("row_drag_hint")).order(egui::Order::Tooltip).fixed_pos(pos + egui::vec2(14.0, 10.0)).interactable(false).show(ui.ctx(), |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| ui.add(egui::Label::new(format!("{count} ⬇")).extend()));
                });
            }
        }
        // Rubber band: a drag that starts on a row (not moving it) or on the empty area below the rows
        let (down, pos, origin, dragging) = ui.input(|i| (i.pointer.primary_down(), i.pointer.latest_pos(), i.pointer.press_origin(), i.pointer.is_decidedly_dragging()));
        if !down {
            self.drag_anchor = None;
            self.marquee_from = None;
        } else if self.marquee_from.is_none() && self.row_drag.is_empty() && dragging {
            let top = size_rect.map_or(area.top(), |r| r.bottom());
            let body = egui::Rect::from_min_max(egui::pos2(area.left(), top), area.max);
            // The scroll bar and windows above the list must not start a selection
            let scroll_bar = ui.spacing().scroll.bar_width + 4.0;
            self.marquee_from = origin.filter(|p| body.contains(*p) && p.x < body.right() - scroll_bar && ui.ctx().layer_id_at(*p) == Some(ui.layer_id()));
            if self.marquee_from.is_some() && self.drag_anchor.is_none() && !ui.input(|i| i.modifiers.command) {
                self.selected.clear();
            }
        }
        if let (Some(from), Some(pos)) = (self.marquee_from, pos) {
            let band = egui::Rect::from_two_pos(from, pos).intersect(area);
            let color = widgets::palette(self.settings.theme).list_sel_border;
            ui.painter().rect(band, 0.0, color.gamma_multiply(0.25), egui::Stroke::new(1.0_f32, color), egui::StrokeKind::Inside);
            let touched = |r: &egui::Rect| r.top() <= band.bottom() && r.bottom() >= band.top();
            let anchor = self.drag_anchor.and_then(index_of);
            if let Some(a) = anchor {
                // Index range from the first row, so rows scrolled out of view stay selected
                if let Some(cur) = row_rects.iter().position(|(_, r)| pos.y >= r.top() && pos.y <= r.bottom()).or_else(|| row_rects.len().checked_sub(1).map(|last| if pos.y < row_rects[0].1.top() { 0 } else { last })) {
                    let b = index_of(row_rects[cur].0).unwrap_or(a);
                    if !ui.input(|i| i.modifiers.command) {
                        self.selected.clear();
                    }
                    for d in &rows[a.min(b)..=a.max(b)] {
                        self.selected.insert(d.id);
                    }
                }
            } else {
                if !ui.input(|i| i.modifiers.command) {
                    self.selected.clear();
                }
                self.selected.extend(row_rects.iter().filter(|(_, r)| touched(r)).map(|(id, _)| *id));
            }
        }
        if let Some(id) = double {
            match self.settings.double_click_action {
                DoubleClickAction::OpenFile => self.activate(id),
                DoubleClickAction::OpenFolder => self.context_action(id, "Open folder"),
                DoubleClickAction::ShowProgress => {
                    if !self.progress.contains(&id) {
                        self.progress.push(id);
                    }
                }
            }
        }
        if let Some((id, action)) = context {
            self.context_action(id, action);
        }
        if let Some((id, qid)) = queue_move {
            let ids: Vec<u64> = if self.selected.contains(&id) { self.selected.iter().copied().collect() } else { vec![id] };
            for id in ids {
                if let Some(h) = self.find(id) {
                    let mut d = h.d.lock().unwrap();
                    if d.status != Status::Complete {
                        d.in_queue = true;
                        d.queue_id = qid;
                    }
                }
            }
        }
    }

    fn activate(&mut self, id: u64) {
        let Some(h) = self.find(id) else { return };
        let (complete, path) = { let d = h.d.lock().unwrap(); (d.status == Status::Complete, d.final_path()) };
        if complete {
            open_in_shell(&path, false);
        } else if !self.progress.contains(&id) {
            self.progress.push(id);
        }
    }

    fn copy_links(&mut self, text: String) {
        if let Some(c) = self.clipboard.as_mut() {
            let _ = c.set_text(text.clone());
        }
        // our own copy must not be picked up by the clipboard watcher
        self.last_clip = text;
    }

    /// A row menu action applied to every selected download.
    fn selection_action(&mut self, action: &str) {
        match action {
            "Resume" => self.resume_selected(),
            "Stop" => self.stop_selected(),
            "Delete" => self.confirm_delete = Some((self.selected.iter().copied().collect(), false)),
            "Copy URL" => {
                let urls: Vec<String> = self.selected_handles().iter().map(|h| h.d.lock().unwrap().url.clone()).collect();
                self.copy_links(urls.join("\r\n"));
            }
            _ => {
                for h in self.selected_handles() {
                    let mut d = h.d.lock().unwrap();
                    if d.status == Status::Complete {
                        continue;
                    }
                    match action {
                        "Add to queue" => d.in_queue = true,
                        "Remove from queue" => d.in_queue = false,
                        "Priority high" => d.priority = DownloadPriority::High,
                        "Priority low" => d.priority = DownloadPriority::Low,
                        _ => d.priority = DownloadPriority::Normal,
                    }
                }
                self.save_state();
            }
        }
    }

    fn context_action(&mut self, id: u64, action: &str) {
        // these act on the whole selection when the clicked row belongs to it
        const GROUP: [&str; 9] = ["Resume", "Stop", "Add to queue", "Remove from queue", "Delete", "Copy URL", "Priority high", "Priority normal", "Priority low"];
        if self.selected.len() > 1 && self.selected.contains(&id) && GROUP.contains(&action) {
            self.selection_action(action);
            return;
        }
        let Some(h) = self.find(id) else { return };
        match action {
            "Open" => open_in_shell(&h.d.lock().unwrap().final_path(), false),
            "Open folder" => open_in_shell(&h.d.lock().unwrap().final_path(), true),
            "Resume" => {
                self.resume(&h);
                if !self.progress.contains(&id) {
                    self.progress.push(id);
                }
            }
            "Stop" => self.pause(&h),
            "Show progress" => self.activate(id),
            "Add to queue" => h.d.lock().unwrap().in_queue = true,
            "Remove from queue" => h.d.lock().unwrap().in_queue = false,
            "Delete" => self.confirm_delete = Some((vec![id], false)),
            "Open with" => open_with(&h.d.lock().unwrap().final_path()),
            "Rename" => self.open_rename(id),
            "Redownload" => self.confirm_redownload = Some(id),
            "Confirm redownload" => {
                {
                    let mut d = h.d.lock().unwrap();
                    if d.is_running() {
                        return;
                    }
                    let mut paths = vec![d.temp_path()];
                    // an unfinished download has no file of its own under the final name
                    if d.status == Status::Complete {
                        paths.push(d.final_path());
                    }
                    for path in paths {
                        if let Err(e) = std::fs::remove_file(&path) {
                            if e.kind() != std::io::ErrorKind::NotFound {
                                self.notice = Some(format!("{}: {e}", path.display()));
                                return;
                            }
                        }
                    }
                    d.parts.clear();
                    d.hls = None;
                    d.size = None;
                    d.status = Status::Stopped;
                    d.message.clear();
                }
                self.resume(&h);
                if !self.progress.contains(&id) {
                    self.progress.push(id);
                }
            }
            "Refresh address" => self.refresh_dlg = Some((id, h.d.lock().unwrap().url.clone())),
            "Copy URL" => {
                let url = h.d.lock().unwrap().url.clone();
                self.copy_links(url);
            }
            "Properties" => self.props = Some(id),
            "Priority high" | "Priority normal" | "Priority low" => {
                h.d.lock().unwrap().priority = match action {
                    "Priority high" => DownloadPriority::High,
                    "Priority low" => DownloadPriority::Low,
                    _ => DownloadPriority::Normal,
                };
                self.save_state();
            }
            "Double-click open file" | "Double-click open folder" | "Double-click progress" => {
                self.settings.double_click_action = match action {
                    "Double-click open file" => DoubleClickAction::OpenFile,
                    "Double-click open folder" => DoubleClickAction::OpenFolder,
                    _ => DoubleClickAction::ShowProgress,
                };
                self.save_state();
            }
            _ => {}
        }
    }

    /// Adds every address found in the clipboard text to the queue (nothing starts).
    fn add_batch_from_clipboard(&mut self) {
        let text = self.clipboard.as_mut().and_then(|c| c.get_text().ok()).unwrap_or_default();
        let (added, skipped) = self.add_urls(urls_in_text(&text), "Added from clipboard", true);
        self.view = View::Queue(MAIN_QUEUE_ID);
        self.notice = Some(if added == 0 && skipped == 0 { "No download addresses were found in the clipboard.".to_string() } else { format!("{added} address(es) added to the queue, {skipped} already in the list.") });
    }

    /// Adds new stopped downloads for the addresses; returns (added, already listed).
    fn add_urls(&mut self, urls: Vec<String>, description: &str, in_queue: bool) -> (usize, usize) {
        let (mut added, mut skipped) = (0, 0);
        for url in urls {
            if self.downloads.iter().any(|h| h.d.lock().unwrap().url == url) {
                skipped += 1;
                continue;
            }
            let name = stream_file_name(&url, &net::file_name_from_url(&url));
            let category = Category::for_file(&name);
            let dir = self.settings.folder_for(category);
            let h = self.new_download(&url, &name, category, dir, description.into(), None);
            h.d.lock().unwrap().in_queue = in_queue;
            added += 1;
        }
        (added, skipped)
    }

    fn export_to_clipboard(&mut self) {
        let urls: Vec<String> = self.downloads.iter().map(|h| h.d.lock().unwrap().url.clone()).collect();
        let text = urls.join("\r\n");
        let copied = self.clipboard.as_mut().is_some_and(|c| c.set_text(text.clone()).is_ok());
        if copied {
            // Our own copy must not be picked up by the clipboard watcher
            self.last_clip = text;
        }
        self.notice = Some(if copied { format!("{} link(s) copied to the clipboard.", urls.len()) } else { "Export failed: the clipboard is not available.".to_string() });
    }

    fn import_from_clipboard(&mut self) {
        let text = self.clipboard.as_mut().and_then(|c| c.get_text().ok()).unwrap_or_default();
        let (added, skipped) = self.add_urls(urls_in_text(&text), "Imported from clipboard", false);
        self.notice = Some(format!("{added} download(s) imported, {skipped} already in the list."));
    }

    fn export_list(&mut self) {
        let Some(path) = pick_file(true, "downloads-export.json") else { return };
        let list: Vec<Download> = self.downloads.iter().map(|h| h.d.lock().unwrap().clone()).collect();
        let body = if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("txt")) {
            Ok(list.iter().map(|d| format!("{}\r\n", d.url)).collect())
        } else {
            serde_json::to_string_pretty(&serde_json::json!({ "version": 1, "downloads": list })).map_err(|e| e.to_string())
        };
        self.notice = Some(match body.and_then(|t| std::fs::write(&path, t).map_err(|e| e.to_string())) {
            Ok(()) => format!("{} download(s) exported to {}", list.len(), path.display()),
            Err(e) => format!("Export failed: {e}"),
        });
    }

    fn import_list(&mut self) {
        if let Some(path) = pick_file(false, "") {
            self.import_file(&path);
        }
    }

    fn import_file(&mut self, path: &Path) {
        #[derive(serde::Deserialize)]
        struct Export {
            downloads: Vec<Download>,
        }
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) => {
                self.notice = Some(format!("Import failed: {e}"));
                return;
            }
        };
        let text = text.trim_start_matches('\u{feff}');
        // Anything that is not our JSON export is read as a plain list of addresses
        if !text.trim_start().starts_with('{') {
            let (added, skipped) = self.add_urls(urls_in_text(text), "Imported from text file", false);
            self.notice = Some(format!("{added} download(s) imported, {skipped} already in the list."));
            return;
        }
        let parsed = serde_json::from_str::<Export>(text).map_err(|e| e.to_string());
        let list = match parsed {
            Ok(e) => e.downloads,
            Err(e) => {
                self.notice = Some(format!("Import failed: {e}"));
                return;
            }
        };
        let (mut added, mut skipped) = (0, 0);
        for mut d in list {
            if self.downloads.iter().any(|h| h.d.lock().unwrap().url == d.url) {
                skipped += 1;
                continue;
            }
            d.id = self.next_id;
            self.next_id += 1;
            if d.is_running() {
                d.status = Status::Stopped;
            }
            // the file comes from outside: a name like "..\x" must not leave the folder
            d.file_name = net::sanitize_file_name(&d.file_name);
            if d.status != Status::Complete {
                d.file_name = self.free_file_name(&d.save_dir, &d.file_name);
            }
            if !self.settings.queues.iter().any(|q| q.id == d.queue_id) {
                d.queue_id = MAIN_QUEUE_ID;
            }
            self.downloads.push(new_handle(d));
            added += 1;
        }
        self.notice = Some(format!("{added} download(s) imported, {skipped} already in the list."));
    }

    fn notice_dialog(&mut self, ctx: &egui::Context) {
        let Some(text) = &self.notice else { return };
        let mut ok = false;
        let closed = popup::dialog(ctx, "notice", tr("Iran Download Manager"), 440.0, |ui| {
            ui.set_max_width(424.0);
            ui.label(text);
            ui.add_space(6.0);
            ok = ui.button(tr("    OK    ")).clicked();
        });
        ok |= closed;
        if ok {
            self.notice = None;
        }
    }

    fn open_rename(&mut self, id: u64) {
        let Some(h) = self.find(id) else { return };
        let d = h.d.lock().unwrap();
        if d.is_running() {
            return;
        }
        self.rename_dlg = Some(RenameDlg { id, name: d.file_name.clone(), dir: d.save_dir.display().to_string(), error: None });
    }

    fn apply_rename(&self, r: &RenameDlg) -> Result<(), String> {
        let name = r.name.trim();
        let dir = r.dir.trim();
        if name.is_empty() || dir.is_empty() {
            return Err("File name and folder are required".into());
        }
        if name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
            return Err("The file name contains invalid characters".into());
        }
        let h = self.find(r.id).ok_or("Download not found")?;
        let new_dir = PathBuf::from(dir);
        let used = self.downloads.iter().any(|other| !std::sync::Arc::ptr_eq(other, &h) && {
            let o = other.d.lock().unwrap();
            o.save_dir == new_dir && o.file_name.to_lowercase() == name.to_lowercase()
        });
        if used {
            return Err("Another download already uses this name".into());
        }
        let mut d = h.d.lock().unwrap();
        if d.is_running() {
            return Err("Stop the download first".into());
        }
        let (from, to) = if d.status == Status::Complete {
            (d.final_path(), new_dir.join(name))
        } else {
            let mut renamed = d.clone();
            renamed.file_name = name.to_string();
            renamed.save_dir = new_dir.clone();
            (d.temp_path(), renamed.temp_path())
        };
        move_file(&from, &to).map_err(|e| e.to_string())?;
        d.file_name = name.to_string();
        d.save_dir = new_dir;
        Ok(())
    }

    fn rename_dialog(&mut self, ctx: &egui::Context) {
        let Some(r) = &mut self.rename_dlg else { return };
        let mut apply = false;
        let mut cancel = false;
        let closed = popup::dialog(ctx, "rename", tr("Move / Rename"), 560.0, |ui| {
            egui::Grid::new("rename").num_columns(3).spacing([10.0, 8.0]).show(ui, |ui| {
                ui.label(tr("File name"));
                ui.add_sized([400.0, 22.0], egui::TextEdit::singleline(&mut r.name));
                ui.label(tr(""));
                ui.end_row();
                ui.label(tr("Save To"));
                ui.add_sized([400.0, 22.0], egui::TextEdit::singleline(&mut r.dir));
                if ui.button(tr("...")).clicked() {
                    if let Some(p) = pick_folder(Path::new(r.dir.trim())) {
                        r.dir = p.display().to_string();
                    }
                }
                ui.end_row();
            });
            if let Some(e) = &r.error {
                ui.colored_label(Color32::from_rgb(190, 40, 30), tr(e));
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                apply = ui.button(tr("    OK    ")).clicked();
                cancel = ui.button(tr("Cancel")).clicked();
            });
        });
        cancel |= closed;
        if cancel {
            self.rename_dlg = None;
        } else if apply {
            let r = self.rename_dlg.take().unwrap();
            if let Err(e) = self.apply_rename(&r) {
                self.rename_dlg = Some(RenameDlg { error: Some(e), ..r });
            }
        }
    }

    fn refresh_dialog(&mut self, ctx: &egui::Context) {
        let Some((id, url)) = &mut self.refresh_dlg else { return };
        let id = *id;
        let mut apply = false;
        let mut cancel = false;
        let closed = popup::dialog(ctx, "refresh", tr("Refresh download address"), 560.0, |ui| {
            ui.label(tr("Paste the new address of this file. Already downloaded parts are kept."));
            ui.add_sized([520.0, 22.0], egui::TextEdit::singleline(url).hint_text(tr("https://")));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                apply = ui.add_enabled(net::looks_like_url(url), egui::Button::new(tr("    OK    "))).clicked();
                cancel = ui.button(tr("Cancel")).clicked();
            });
        });
        cancel |= closed;
        if cancel {
            self.refresh_dlg = None;
        } else if apply {
            let (_, url) = self.refresh_dlg.take().unwrap();
            let url = url.trim().to_string();
            let (tx, rx) = channel();
            let u = url.clone();
            std::thread::spawn(move || {
                let _ = tx.send(net::probe(&u));
            });
            self.refresh_check = Some((id, url, rx));
            self.notice = Some(tr("Checking the new address..."));
        }
    }

    /// "Add to queue" panel: moves just-added files into the queue the user picks.
    fn queue_pick_dialog(&mut self, ctx: &egui::Context) {
        let Some((ids, target)) = &mut self.queue_pick else { return };
        let queues = self.settings.queues.clone();
        let mut ok = false;
        let mut skip = false;
        let closed = popup::dialog(ctx, "queue_pick", tr("Add to queue"), 340.0, |ui| {
            ui.label(format!("{} {}", ids.len(), tr("file(s) were added to a queue. Choose the queue:")));
            egui::ComboBox::from_id_salt("queue_pick").selected_text(queues.iter().find(|q| q.id == *target).map(|q| tr(&q.name)).unwrap_or_default()).show_ui(ui, |ui| {
                for q in &queues {
                    ui.selectable_value(target, q.id, tr(&q.name));
                }
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ok = ui.button(tr("    OK    ")).clicked();
                skip = ui.button(tr("Keep in the main queue")).clicked();
            });
        });
        if closed { self.queue_pick = None; return; }
        if ok {
            let (ids, target) = self.queue_pick.take().unwrap();
            for id in ids {
                if let Some(h) = self.find(id) {
                    let mut d = h.d.lock().unwrap();
                    d.in_queue = true;
                    d.queue_id = target;
                }
            }
        } else if skip {
            self.queue_pick = None;
        }
    }

    fn check_for_updates(&mut self) {
        if self.update_rx.is_some() {
            return;
        }
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(net::latest_release_tag(UPDATE_API_URL));
        });
        self.update_rx = Some(rx);
        self.notice = Some(tr("Checking for updates..."));
    }

    /// Polls the background update check and the new-address check.
    fn poll_background_checks(&mut self) {
        if let Some(rx) = &self.update_rx {
            if let Ok(result) = rx.try_recv() {
                self.update_rx = None;
                let current = env!("CARGO_PKG_VERSION");
                self.notice = Some(match result {
                    Ok(tag) if net::is_newer_version(&tag, current) => format!("{} {tag} ({} {current}). {}", tr("A newer version is available:"), tr("you have"), UPDATE_PAGE_URL),
                    Ok(_) => format!("{} ({current})", tr("You have the latest version")),
                    Err(e) => format!("{}: {e}", tr("Could not check for updates")),
                });
            }
        }
        if let Some((id, rx)) = &self.checksum {
            if let Ok(text) = rx.try_recv() {
                self.checksum_text = Some((*id, text));
                self.checksum = None;
            }
        }
        if let Some((id, url, rx)) = &self.refresh_check {
            if let Ok(result) = rx.try_recv() {
                let (id, url) = (*id, url.clone());
                self.refresh_check = None;
                self.notice = Some(self.apply_refreshed_address(id, &url, result));
            }
        }
    }

    /// Accepts the new address only when it points to the same file (same size, resume still possible).
    fn apply_refreshed_address(&mut self, id: u64, url: &str, probe: Result<ProbeInfo, String>) -> String {
        let Some(h) = self.find(id) else { return tr("The download no longer exists.") };
        let info = match probe {
            Ok(i) => i,
            Err(e) => return format!("{}: {e}", tr("The new address could not be checked")),
        };
        let mut d = h.d.lock().unwrap();
        if d.downloaded() > 0 && (d.size.is_none() || info.size.is_none()) {
            return tr("The file size could not be verified. The address was not changed.");
        }
        if let (Some(old), Some(new)) = (d.size, info.size) {
            if old != new {
                return format!("{} ({} / {}). {}", tr("The new address points to a file of a different size"), widgets::fmt_size(new), widgets::fmt_size(old), tr("The address was not changed."));
            }
        }
        if d.downloaded() > 0 && d.resumable && !info.resumable {
            return tr("The new server does not support resume, so the parts already downloaded could not be kept. The address was not changed.");
        }
        d.url = url.to_string();
        tr("The address was updated. The download can be resumed.")
    }

    fn props_dialog(&mut self, ctx: &egui::Context) {
        let Some(id) = self.props else { return };
        let Some(h) = self.find(id) else {
            self.props = None;
            return;
        };
        let d = h.d.lock().unwrap().clone();
        let mut open = true;
        let mut hash = false;
        let closed = popup::dialog(ctx, "props", tr("Properties"), 560.0, |ui| {
            egui::Grid::new("props").num_columns(2).spacing([14.0, 6.0]).show(ui, |ui| {
                let row = |ui: &mut egui::Ui, k: &str, v: String| {
                    ui.label(RichText::new(k).strong());
                    ui.add(egui::Label::new(v).wrap());
                    ui.end_row();
                };
                row(ui, "File name", d.file_name.clone());
                row(ui, "Save To", d.save_dir.display().to_string());
                row(ui, "URL", d.url.clone());
                row(ui, "Category", d.category.name().to_string());
                row(ui, "Size", d.size.map(widgets::fmt_size).unwrap_or_else(|| "Unknown".into()));
                row(ui, "Downloaded", widgets::fmt_size(d.downloaded()));
                row(ui, "Resume capability", if d.resumable { "Yes" } else { "No" }.into());
                row(ui, "Connections", d.connections.to_string());
                row(ui, "Speed limit", d.speed_limit_kbps.map(|k| format!("{k} KB/s")).unwrap_or_else(|| "None".into()));
                row(ui, "In queue", if d.in_queue { self.settings.queue_name(d.queue_id) } else { "No".into() });
                row(ui, "Last try", d.last_try.clone());
                row(ui, "Description", d.description.clone());
            });
            if d.status != Status::Complete {
                return;
            }
            ui.add_space(6.0);
            match &self.checksum_text {
                Some((done, text)) if *done == id => {
                    ui.horizontal(|ui| {
                        ui.label("SHA-256:");
                        ui.add(egui::TextEdit::singleline(&mut text.as_str()).desired_width(470.0));
                    });
                }
                _ if self.checksum.is_some() => {
                    ui.spinner();
                }
                _ => hash = ui.button(tr("Calculate SHA-256")).clicked(),
            }
        });
        if hash {
            let path = d.final_path();
            let (tx, rx) = channel();
            std::thread::spawn(move || {
                let _ = tx.send(sha256_of(&path));
            });
            self.checksum = Some((id, rx));
        }
        if closed { open = false; }
        if !open {
            self.props = None;
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        self.queue_pick_dialog(ctx);
        self.notice_dialog(ctx);
        self.queue_edit_dialog(ctx);
        self.rename_dialog(ctx);
        self.refresh_dialog(ctx);
        self.props_dialog(ctx);
        self.add_url_dialog(ctx);
        self.file_info_dialog(ctx);
        self.progress_windows(ctx);
        self.complete_dialogs(ctx);
        self.options_dialog(ctx);
        self.queue_window_dialog(ctx);
        self.grabber_windows(ctx);
        self.small_dialogs(ctx);
    }

    fn add_url_dialog(&mut self, ctx: &egui::Context) {
        let Some(url) = &mut self.add_url else { return };
        let mut ok = false;
        let mut cancel = false;
        let batch = batch_urls(url);
        let several = batch.len() > 1;
        let closed = popup::dialog(ctx, "add_url", tr("Enter new address to download"), 540.0, |ui| {
            ui.horizontal(|ui| {
                ui.label(tr("Address:"));
                let r = ui.add(egui::TextEdit::singleline(url).desired_width(420.0).hint_text(tr("https://")));
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    ok = true;
                }
            });
            ui.label(RichText::new(tr("You can paste several links, or use [001-120] for numbered files.")).small().weak());
            if several {
                ui.label(format!("{} {}", batch.len(), tr("files will be added to the main queue")));
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ok |= ui.add_enabled(several || net::looks_like_url(url), egui::Button::new(tr("    OK    "))).clicked();
                cancel = ui.button(tr("Cancel")).clicked();
            });
        });
        cancel |= closed;
        if cancel {
            self.add_url = None;
        } else if ok && several {
            self.add_url = None;
            let (added, skipped) = self.add_urls(batch, "Added as a group", true);
            self.view = View::Queue(MAIN_QUEUE_ID);
            self.notice = Some(format!("{added} address(es) added to the queue, {skipped} already in the list."));
        } else if ok && net::looks_like_url(url) {
            let u = url.clone();
            self.add_url = None;
            self.open_file_info(u);
        }
    }

    fn file_info_dialog(&mut self, ctx: &egui::Context) {
        let Some(fi) = &mut self.file_info else { return };
        if let Some(rx) = &fi.waiting {
            if let Ok(res) = rx.try_recv() {
                fi.waiting = None;
                match res {
                    Ok(p) => {
                        if !fi.name_fixed {
                            fi.file_name = p.file_name.clone();
                        } else if !fi.file_name.contains('.') {
                            if let Some((_, ext)) = p.file_name.rsplit_once('.') {
                                fi.file_name = format!("{}.{ext}", fi.file_name);
                            }
                        }
                        let c = Category::for_file(&fi.file_name);
                        if !fi.category_fixed && c != fi.category {
                            fi.category = c;
                            fi.save_dir = self.settings.folder_for(c).display().to_string();
                        }
                        fi.probe = Some(p);
                    }
                    Err(e) => fi.error = Some(e),
                }
            }
        }
        let mut action = None;
        let mut cancel = false;
        const DLG_SIZE: egui::Vec2 = egui::vec2(545.0, 240.0);
        let mut vp = egui::ViewportBuilder::default().with_title("Download File Info").with_inner_size(DLG_SIZE).with_min_inner_size([420.0, 220.0]).with_resizable(true).with_minimize_button(false);
        // Centered on the monitor, not the top-left corner
        if let Some(mon) = ctx.input(|i| i.viewport().monitor_size) {
            vp = vp.with_position(egui::pos2(((mon.x - DLG_SIZE.x) / 2.0).max(0.0), ((mon.y - DLG_SIZE.y) / 2.0).max(0.0)));
        }
        let mut content = |ui: &mut egui::Ui| {
            // Pop to the front for the first frames only, then behave like a normal window
            if fi.top_frames > 0 {
                fi.top_frames -= 1;
                let c = ui.ctx();
                c.send_viewport_cmd(egui::ViewportCommand::Focus);
                crate::tray::raise_window("Download File Info");
                c.request_repaint();
            }
            egui::Grid::new("fi").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                ui.label(tr("URL"));
                ui.add(egui::TextEdit::singleline(&mut fi.url.clone()).desired_width(430.0).interactive(false));
                ui.end_row();
                ui.label(tr("Category"));
                let before = fi.category;
                egui::ComboBox::from_id_salt("fi_cat").selected_text(fi.category.name()).width(200.0).show_ui(ui, |ui| {
                    for c in Category::ALL.into_iter().chain([Category::General]) {
                        ui.selectable_value(&mut fi.category, c, tr(c.name()));
                    }
                });
                if before != fi.category {
                    fi.category_fixed = true;
                    fi.save_dir = self.settings.folder_for(fi.category).display().to_string();
                }
                ui.end_row();
                ui.label(tr("Save To"));
                ui.add(egui::TextEdit::singleline(&mut fi.save_dir).desired_width(430.0));
                ui.end_row();
                ui.label(tr("File name"));
                if ui.add(egui::TextEdit::singleline(&mut fi.file_name).desired_width(430.0)).changed() {
                    fi.name_fixed = true;
                }
                ui.end_row();
                ui.label(tr("Description"));
                ui.add(egui::TextEdit::singleline(&mut fi.description).desired_width(430.0));
                ui.end_row();
                ui.label(tr("Size"));
                match (&fi.probe, &fi.error, fi.waiting.is_some()) {
                    (_, _, true) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(tr("Getting file information..."));
                        });
                    }
                    (Some(p), _, _) => {
                        let resume = tr(if p.resumable { "Yes" } else { "No" });
                        let size = p.size.map(widgets::fmt_size).unwrap_or_else(|| tr("Unknown"));
                        ui.label(format!("{size}   ({}: {resume})", tr("Resume capability")));
                    }
                    (_, Some(e), _) => {
                        ui.colored_label(Color32::from_rgb(190, 40, 30), e);
                    }
                    _ => {
                        ui.label(tr("Unknown"));
                    }
                }
                ui.end_row();
            });
            if fi.duplicate {
                ui.colored_label(Color32::from_rgb(170, 100, 0), tr("This address is already in the download list. It will be downloaded again with a new name."));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let ok = !fi.file_name.trim().is_empty() && !fi.save_dir.trim().is_empty();
                if ui.add_enabled(ok, egui::Button::new(RichText::new(tr("Start Download")).strong())).clicked() {
                    action = Some(true);
                }
                if ui.add_enabled(ok, egui::Button::new(tr("Download Later"))).clicked() {
                    action = Some(false);
                }
                cancel = ui.button(tr("Cancel")).clicked();
                // "Start Download" is the default button
                if ok && !cancel && action.is_none() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    action = Some(true);
                }
            });
        };
        // Own OS window: movable and independent of the main window
        let mut close_req = false;
        ctx.show_viewport_immediate(egui::ViewportId::from_hash_of("file_info"), vp, |ctx, class| {
            if class == egui::ViewportClass::Embedded {
                egui::Window::new(tr("Download File Info")).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| content(ui));
            } else {
                egui::CentralPanel::default().show(ctx, |ui| content(ui));
                close_req = ctx.input(|i| i.viewport().close_requested());
            }
        });
        cancel |= close_req;
        if cancel {
            self.file_info = None;
        }
        if let Some(now) = action {
            let fi = self.file_info.take().unwrap();
            if self.settings.remember_last_dir && fi.category != Category::General {
                let dir = PathBuf::from(fi.save_dir.trim());
                if !dir.as_os_str().is_empty() && dir != self.settings.folder_for(fi.category) {
                    self.settings.category_dirs.insert(fi.category.name().to_string(), dir);
                }
            }
            let h = self.new_download(&fi.url, &fi.file_name, fi.category, PathBuf::from(fi.save_dir.trim()), fi.description, fi.probe.as_ref());
            let id = h.d.lock().unwrap().id;
            if now {
                engine::start(&h);
                self.progress.push(id);
            } else {
                h.d.lock().unwrap().in_queue = true;
                if self.settings.queue_panel_on_later && self.settings.queues.len() > 1 {
                    self.queue_pick = Some((vec![id], MAIN_QUEUE_ID));
                }
            }
        }
    }

    fn progress_windows(&mut self, ctx: &egui::Context) {
        let ids = self.progress.clone();
        for id in ids {
            let Some(h) = self.find(id) else { continue };
            let mut open = true;
            let mut toggle = false;
            let mut cancel = false;
            let d = h.d.lock().unwrap().clone();
            let pct = d.progress().map(|p| format!("{:.0}% ", p * 100.0)).unwrap_or_default();
            let closed = popup::dialog(ctx, ("progress", id), format!("{pct}{}", d.file_name), 500.0, |ui| {
                ui.horizontal(|ui| {
                    let done_tab = self.progress_tab_done.contains(&id);
                    let limiter = self.progress_tab_limiter.contains(&id) && !done_tab;
                    if ui.selectable_label(!limiter && !done_tab, tr("Download status")).clicked() {
                        self.progress_tab_limiter.remove(&id);
                        self.progress_tab_done.remove(&id);
                    }
                    if ui.selectable_label(limiter, tr("Speed Limiter")).clicked() {
                        self.progress_tab_limiter.insert(id);
                        self.progress_tab_done.remove(&id);
                    }
                    if ui.selectable_label(done_tab, tr("When done")).clicked() {
                        self.progress_tab_done.insert(id);
                    }
                });
                ui.separator();
                if self.progress_tab_done.contains(&id) {
                    ui.label(format!("Save To: {}", d.save_dir.join(&d.file_name).display()));
                    ui.add_space(6.0);
                    ui.label(tr("After all downloads are finished:"));
                    ui.radio_value(&mut self.after_all, AfterAll::Nothing, AfterAll::Nothing.label());
                    ui.radio_value(&mut self.after_all, AfterAll::ExitApp, AfterAll::ExitApp.label());
                    ui.radio_value(&mut self.after_all, AfterAll::Disconnect, AfterAll::Disconnect.label());
                    ui.horizontal(|ui| {
                        let power = AfterAll::POWER.contains(&self.after_all);
                        if ui.radio(power, tr("Turn off / restart the computer:")).clicked() && !power {
                            self.after_all = AfterAll::Shutdown;
                        }
                        egui::ComboBox::from_id_salt(("after_all", id)).selected_text(if power { self.after_all.label() } else { "Shut down" }).show_ui(ui, |ui| {
                            for a in AfterAll::POWER {
                                ui.selectable_value(&mut self.after_all, a, a.label());
                            }
                        });
                    });
                    ui.add_enabled(AfterAll::POWER.contains(&self.after_all), egui::Checkbox::new(&mut self.after_force, tr("Force close running applications")));
                    ui.label(RichText::new(tr("A 30 second countdown with a Cancel button is shown before the computer is turned off.")).small().weak());
                } else if self.progress_tab_limiter.contains(&id) {
                    let mut on = d.speed_limit_kbps.is_some();
                    let mut kbps = d.speed_limit_kbps.unwrap_or(500);
                    ui.checkbox(&mut on, tr("Use Speed Limiter"));
                    ui.add_enabled_ui(on, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(tr("Maximum download speed"));
                            ui.add(egui::DragValue::new(&mut kbps).range(1..=1_000_000).speed(10));
                            ui.label(tr("KBytes/sec"));
                        });
                    });
                    ui.label(RichText::new(tr("The setting is kept for this file when it is stopped and resumed.")).small().weak());
                    h.d.lock().unwrap().speed_limit_kbps = on.then_some(kbps);
                } else {
                    ui.label(RichText::new(&d.url).small().color(Color32::from_rgb(20, 70, 160)));
                    ui.add_space(4.0);
                    egui::Grid::new(("pg", id)).num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
                        ui.label(tr("Status"));
                        ui.label(if d.message.is_empty() { status_text(&d) } else { d.message.clone() });
                        ui.end_row();
                        ui.label(tr("File size"));
                        ui.label(d.size.map(widgets::fmt_size).unwrap_or_else(|| "Unknown".into()));
                        ui.end_row();
                        ui.label(tr("Downloaded"));
                        ui.label(match d.progress() {
                            Some(p) => format!("{}  ( {:.2} % )", widgets::fmt_size(d.downloaded()), p * 100.0),
                            None => widgets::fmt_size(d.downloaded()),
                        });
                        ui.end_row();
                        ui.label(tr("Transfer rate"));
                        ui.label(widgets::fmt_speed(d.speed));
                        ui.end_row();
                        ui.label(tr("Time left"));
                        ui.label(d.time_left_secs().map(widgets::fmt_time_left).unwrap_or_default());
                        ui.end_row();
                        ui.label(tr("Resume capability"));
                        ui.label(tr(if d.parts.is_empty() && d.size.is_none() { "Unknown" } else if d.resumable { "Yes" } else { "No" }));
                        ui.end_row();
                    });
                    ui.add_space(6.0);
                    ui.add(egui::ProgressBar::new(d.progress().unwrap_or(0.0)).fill(widgets::PROGRESS_BLUE).desired_height(16.0));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let showing = self.details.contains(&id);
                        if ui.button(tr(if showing { "<< Hide details" } else { "Show details >>" })).clicked() {
                            if showing {
                                self.details.remove(&id);
                            } else {
                                self.details.insert(id);
                            }
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            cancel = ui.button(tr("Cancel")).clicked();
                            toggle = ui.button(tr(if d.is_running() { "Pause" } else { "Resume" })).clicked();
                        });
                    });
                    if self.details.contains(&id) {
                        ui.add_space(6.0);
                        ui.label(format!("Start positions and download progress by connections ({} active)", d.active_connections));
                        widgets::segment_bar(ui, &d.parts, d.size, self.settings.theme);
                        let mut parts: Vec<&Part> = d.parts.iter().collect();
                        parts.sort_by_key(|p| p.start);
                        egui::ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
                            egui::Grid::new(("conns", id)).striped(true).num_columns(3).spacing([24.0, 2.0]).show(ui, |ui| {
                                ui.strong(tr("N."));
                                ui.strong(tr("Downloaded"));
                                ui.strong(tr("Info"));
                                ui.end_row();
                                for (i, p) in parts.iter().enumerate() {
                                    ui.label((i + 1).to_string());
                                    ui.label(widgets::fmt_size(p.pos - p.start));
                                    ui.label(&p.info);
                                    ui.end_row();
                                }
                            });
                        });
                    }
                }
            });
            if closed { open = false; }
            if toggle {
                if d.is_running() { self.pause(&h) } else { self.resume(&h) }
            }
            if cancel {
                self.pause(&h);
                open = false;
            }
            if !open {
                self.progress.retain(|x| *x != id);
            }
        }
    }

    fn complete_dialogs(&mut self, ctx: &egui::Context) {
        let ids = self.complete.clone();
        for id in ids {
            let Some(h) = self.find(id) else { continue };
            let d = h.d.lock().unwrap().clone();
            let mut close = false;
            // Its own OS window, compact, and offset a little for each open one
            let size = egui::vec2(520.0, 170.0);
            let mut vp = egui::ViewportBuilder::default().with_title(tr("Download complete")).with_inner_size(size).with_min_inner_size([380.0, 150.0]).with_resizable(true).with_minimize_button(false);
            if let Some(mon) = ctx.input(|i| i.viewport().monitor_size) {
                let n = self.complete.iter().position(|x| *x == id).unwrap_or(0) as f32;
                vp = vp.with_position(egui::pos2(((mon.x - size.x) / 2.0 + 30.0 * n).max(0.0), ((mon.y - size.y) / 2.0 + 30.0 * n).max(0.0)));
            }
            let first_frame = ctx.data_mut(|data| {
                let key = egui::Id::new(("done_raised", id));
                let seen = data.get_temp::<bool>(key).unwrap_or(false);
                data.insert_temp(key, true);
                !seen
            });
            let mut content = |ui: &mut egui::Ui| {
                if first_frame {
                    crate::tray::raise_window(&tr("Download complete"));
                }
                egui::Grid::new(("dg", id)).num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
                    ui.label(tr("Address"));
                    ui.add(egui::Label::new(RichText::new(&d.url).small()).truncate()).on_hover_text(&d.url);
                    ui.end_row();
                    ui.label(tr("Downloaded"));
                    ui.label(format!("{} ({} Bytes)", widgets::fmt_size(d.downloaded()), d.downloaded()));
                    ui.end_row();
                    ui.label(tr("The file saved as"));
                    ui.label(d.final_path().display().to_string());
                    ui.end_row();
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button(tr("Open")).clicked() {
                        open_in_shell(&d.final_path(), false);
                        close = true;
                    }
                    if ui.button(tr("Open folder")).clicked() {
                        open_in_shell(&d.final_path(), true);
                        close = true;
                    }
                    close |= ui.button(tr("Close")).clicked();
                });
            };
            let mut close_req = false;
            ctx.show_viewport_immediate(egui::ViewportId::from_hash_of(("done", id)), vp, |ctx, class| {
                if class == egui::ViewportClass::Embedded {
                    egui::Window::new(tr("Download complete")).id(egui::Id::new(("done", id))).collapsible(false).resizable(false).show(ctx, |ui| content(ui));
                } else {
                    egui::CentralPanel::default().show(ctx, |ui| content(ui));
                    close_req = ctx.input(|i| i.viewport().close_requested());
                }
            });
            close |= close_req;
            if close {
                self.complete.retain(|x| *x != id);
            }
        }
    }

    fn options_dialog(&mut self, ctx: &egui::Context) {
        let Some((s, tab)) = &mut self.options else { return };
        let mut result = None;
        let mut window_open = true;
        let closed = popup::dialog(ctx, "options", tr("Options"), 920.0, |ui| {
            egui::Frame::group(ui.style()).inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| { ui.horizontal(|ui| {
                ui.selectable_value(tab, OptionsTab::General, tr("General"));
                ui.selectable_value(tab, OptionsTab::Connection, tr("Connection"));
                ui.selectable_value(tab, OptionsTab::Downloads, tr("Downloads"));
                ui.selectable_value(tab, OptionsTab::SaveTo, tr("Save To"));
                ui.selectable_value(tab, OptionsTab::FileTypes, tr("File Types"));
                ui.selectable_value(tab, OptionsTab::Proxy, tr("Proxy"));
                ui.selectable_value(tab, OptionsTab::Sounds, tr("Sounds"));
                ui.selectable_value(tab, OptionsTab::Passwords, tr("Password Sites"));
                ui.selectable_value(tab, OptionsTab::Antivirus, tr("Antivirus"));
            }); });
            ui.add_space(4.0);
            egui::Frame::group(ui.style()).fill(ui.visuals().faint_bg_color).inner_margin(egui::Margin::same(12)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            match tab {
                OptionsTab::General => {
                    ui.checkbox(&mut s.watch_clipboard, tr("Automatically start downloading of URLs placed to clipboard"));
                    ui.label(RichText::new(tr("Copied links to known file types open the Download File Info dialog.")).small().weak());
                    ui.add_space(6.0);
                    ui.checkbox(&mut s.run_on_startup, tr("Run Iran Download Manager when Windows starts"));
                    ui.checkbox(&mut s.confirm_before_delete, tr("Ask before deleting downloads"));
                    ui.horizontal(|ui| {
                        ui.label(tr("Language"));
                        egui::ComboBox::from_id_salt("language").selected_text(s.language.label()).show_ui(ui, |ui| {
                            for l in [Language::English, Language::Persian] {
                                ui.selectable_value(&mut s.language, l, l.label());
                            }
                        });
                    });
                    ui.add_space(10.0);
                    ui.group(|ui| {
                    ui.strong(tr("Browser integration"));
                    match crate::server::seconds_since_extension_seen() {
                        Some(secs) if secs < 600 => ui.colored_label(Color32::from_rgb(0, 150, 90), format!("Browser extension: connected (last seen {secs} s ago)")),
                        Some(secs) => ui.colored_label(Color32::from_rgb(170, 100, 0), format!("Browser extension: last seen {} min ago", secs / 60)),
                        None => ui.colored_label(Color32::from_rgb(170, 100, 0), "Browser extension: not seen yet since the program started"),
                    };
                    ui.label(RichText::new(tr("Install it from the Chrome/Edge or Firefox package in the Release\\Extensions folder, then reload the browser tab.")).small().weak());
                    ui.checkbox(&mut s.ext_intercept, tr("Take over downloads of the file types listed in the File Types tab"));
                    ui.checkbox(&mut s.ext_video_button, tr("Show the \"Download this video\" button on videos"));
                    ui.horizontal(|ui| {
                        ui.label(tr("Hold this key while clicking a link to let the browser download it:"));
                        egui::ComboBox::from_id_salt("block_key").selected_text(s.block_key.name()).show_ui(ui, |ui| {
                            for k in [BlockKey::Alt, BlockKey::Ctrl, BlockKey::Shift, BlockKey::Off] {
                                ui.selectable_value(&mut s.block_key, k, k.name());
                            }
                        });
                    });
                    });
                }
                OptionsTab::Connection => {
                    ui.horizontal(|ui| {
                        ui.label(tr("Default max. conn. number"));
                        egui::ComboBox::from_id_salt("conns").selected_text(s.connections.to_string()).show_ui(ui, |ui| {
                            for n in CONNECTION_CHOICES {
                                ui.selectable_value(&mut s.connections, n, n.to_string());
                            }
                        });
                    });
                    if s.connections > DEFAULT_CONNECTIONS {
                        ui.colored_label(Color32::from_rgb(170, 100, 0), "Use many connections with care: some servers limit or block clients that open too many.");
                    }
                    ui.horizontal(|ui| {
                        ui.label(tr("Speed limit for all downloads together (0 = no limit)"));
                        ui.add(egui::DragValue::new(&mut s.global_speed_limit_kbps).range(0..=10_000_000).speed(10));
                        ui.label(tr("KBytes/sec"));
                    });
                    ui.add_space(8.0);
                    ui.checkbox(&mut s.slow_mode, tr("Slow mode"));
                    ui.add_enabled_ui(s.slow_mode, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(tr("Slow mode limit"));
                            ui.add(egui::DragValue::new(&mut s.slow_mode_limit_kbps).range(1..=10_000_000));
                            ui.label(tr("KBytes/sec"));
                        });
                    });
                    ui.checkbox(&mut s.quota.enabled, tr("Limit downloads"));
                    ui.add_enabled_ui(s.quota.enabled, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(tr("Stop after more than"));
                            ui.add(egui::DragValue::new(&mut s.quota.megabytes).range(1..=10_000_000));
                            ui.label(tr("MB in each"));
                            ui.add(egui::DragValue::new(&mut s.quota.hours).range(1..=720));
                            ui.label(tr("hour(s)"));
                        });
                    });
                    ui.add_space(8.0);
                    ui.strong(tr("Exceptions (max. connections for specific servers)"));
                    let mut remove = None;
                    egui::Grid::new("server_limits").num_columns(3).spacing([10.0, 4.0]).show(ui, |ui| {
                        for (i, l) in s.server_limits.iter_mut().enumerate() {
                            ui.add_sized([260.0, 22.0], egui::TextEdit::singleline(&mut l.host).hint_text(tr("server or *.domain.com")));
                            ui.add(egui::DragValue::new(&mut l.connections).range(1..=32));
                            if ui.button(tr("Delete")).clicked() {
                                remove = Some(i);
                            }
                            ui.end_row();
                        }
                    });
                    if let Some(i) = remove {
                        s.server_limits.remove(i);
                    }
                    if ui.button(tr("New")).clicked() {
                        s.server_limits.push(ServerLimit { host: String::new(), connections: DEFAULT_CONNECTIONS });
                    }
                    ui.horizontal(|ui| {
                        ui.label(tr("Files downloaded at the same time in the queue"));
                        ui.add(egui::DragValue::new(&mut s.max_at_once).range(1..=20));
                    });
                }
                OptionsTab::Downloads => {
                    ui.checkbox(&mut s.ignore_date_change_on_resume, tr("Ignore file date changes when resuming"));
                    ui.checkbox(&mut s.show_start_dialog, tr("Show the \"Download File Info\" window when a download starts"));
                    ui.add_enabled_ui(!s.show_start_dialog, |ui| {
                        ui.indent("q_only", |ui| {
                            ui.checkbox(&mut s.add_to_queue_only, tr("Do not start the download, only add the file to the queue"));
                        });
                    });
                    ui.checkbox(&mut s.show_complete_dialog, tr("Show the \"Download complete\" window"));
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut s.auto_retry, tr("Retry a failed download after 30 seconds"));
                        ui.add_enabled(s.auto_retry, egui::DragValue::new(&mut s.auto_retries).range(1..=100));
                        ui.label(tr("times at most"));
                    });
                    ui.horizontal(|ui| {
                        ui.label(tr("On double-click:"));
                        egui::ComboBox::from_id_salt("double_click").selected_text(match s.double_click_action {
                            DoubleClickAction::OpenFile => tr("Open file"),
                            DoubleClickAction::OpenFolder => tr("Open folder"),
                            DoubleClickAction::ShowProgress => tr("Show progress"),
                        }).show_ui(ui, |ui| {
                            ui.selectable_value(&mut s.double_click_action, DoubleClickAction::OpenFile, tr("Open file"));
                            ui.selectable_value(&mut s.double_click_action, DoubleClickAction::OpenFolder, tr("Open folder"));
                            ui.selectable_value(&mut s.double_click_action, DoubleClickAction::ShowProgress, tr("Show progress"));
                        });
                    });
                    ui.label(RichText::new(tr("These settings do not apply to the scheduler.")).small().weak());
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.label(tr("If the address is already in the list:"));
                        egui::ComboBox::from_id_salt("dup").selected_text(match s.duplicate_action {
                            DuplicateAction::Ask => "Show a warning in the info window",
                            DuplicateAction::AutoRename => "Download again with a new name",
                            DuplicateAction::Skip => "Do not add it, select the existing one",
                        }).show_ui(ui, |ui| {
                            ui.selectable_value(&mut s.duplicate_action, DuplicateAction::Ask, tr("Show a warning in the info window"));
                            ui.selectable_value(&mut s.duplicate_action, DuplicateAction::AutoRename, tr("Download again with a new name"));
                            ui.selectable_value(&mut s.duplicate_action, DuplicateAction::Skip, tr("Do not add it, select the existing one"));
                        });
                    });
                    ui.add_space(8.0);
                    ui.label(tr("User-Agent for downloads (empty = default):"));
                    ui.add_sized([520.0, 22.0], egui::TextEdit::singleline(&mut s.user_agent).hint_text(tr("Mozilla/5.0 (Windows NT 10.0; Win64; x64) ...")));
                    ui.add_space(8.0);
                    ui.checkbox(&mut s.queue_panel_on_later, tr("Ask which queue to use after \"Download Later\""));
                    ui.checkbox(&mut s.queue_panel_on_batch, tr("Ask which queue to use when adding a group of files"));
                }
                OptionsTab::Antivirus => {
                    ui.checkbox(&mut s.antivirus_enabled, tr("Scan finished files with a virus scanner"));
                    ui.add_enabled_ui(s.antivirus_enabled, |ui| {
                        ui.label(tr("Program to run ({path} = the finished file):"));
                        ui.add_sized([560.0, 22.0], egui::TextEdit::singleline(&mut s.antivirus_cmd));
                        ui.horizontal(|ui| {
                            if ui.button(tr("Use Windows Defender")).clicked() {
                                s.antivirus_cmd = "\"%ProgramFiles%\\Windows Defender\\MpCmdRun.exe\" -Scan -ScanType 3 -File \"{path}\" -DisableRemediation".into();
                            }
                        });
                        ui.add_space(6.0);
                        ui.label(tr("Scan only files with these extensions (empty = every file):"));
                        ui.add(egui::TextEdit::multiline(&mut s.antivirus_extensions).desired_width(f32::INFINITY).desired_rows(2));
                        if ui.button(tr("Default settings")).clicked() {
                            s.antivirus_extensions = default_scan_extensions();
                        }
                    });
                    ui.add_space(6.0);
                    ui.label(RichText::new(tr("The scanner runs in the background after each download finishes; its result is not shown here.")).small().weak());
                }
                OptionsTab::Proxy => {
                    ui.radio_value(&mut s.proxy.mode, ProxyMode::None, tr("Do not use a proxy"));
                    ui.radio_value(&mut s.proxy.mode, ProxyMode::System, tr("Use the Windows proxy settings"));
                    ui.radio_value(&mut s.proxy.mode, ProxyMode::Pac, tr("Use an automatic configuration script (PAC)"));
                    ui.add_enabled_ui(s.proxy.mode == ProxyMode::Pac, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(tr("Script address"));
                            ui.add_sized([420.0, 22.0], egui::TextEdit::singleline(&mut s.proxy.pac_url).hint_text(tr("http://server/proxy.pac")));
                        });
                    });
                    ui.radio_value(&mut s.proxy.mode, ProxyMode::Manual, tr("Manual proxy settings"));
                    ui.add_enabled_ui(s.proxy.mode == ProxyMode::Manual, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(tr("Type"));
                            ui.selectable_value(&mut s.proxy.kind, ProxyKind::Http, tr("HTTP"));
                            ui.selectable_value(&mut s.proxy.kind, ProxyKind::Socks5, tr("SOCKS5"));
                        });
                        egui::Grid::new("proxy").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                            ui.label(tr("Proxy"));
                            ui.add_sized([260.0, 22.0], egui::TextEdit::singleline(&mut s.proxy.host).hint_text(tr("host")));
                            ui.end_row();
                            ui.label(tr("Port"));
                            ui.add_sized([80.0, 22.0], egui::TextEdit::singleline(&mut s.proxy.port).hint_text(tr("8080")));
                            ui.end_row();
                            ui.label(tr("User name"));
                            ui.add_sized([260.0, 22.0], egui::TextEdit::singleline(&mut s.proxy.user));
                            ui.end_row();
                            ui.label(tr("Password"));
                            ui.add_sized([260.0, 22.0], egui::TextEdit::singleline(&mut s.proxy.pass).password(true));
                            ui.end_row();
                        });
                        if ui.button(tr("Get from Windows")).clicked() {
                            if let Some((h, p)) = net::system_proxy() {
                                s.proxy.host = h;
                                s.proxy.port = p;
                            }
                        }
                        ui.label(RichText::new(tr("The password is kept only while the program runs; it is not saved to disk.")).small().weak());
                    });
                }
                OptionsTab::Passwords => {
                    ui.label(tr("Sites that need a user name and password to download:"));
                    let mut remove = None;
                    egui::Grid::new("creds").striped(true).num_columns(4).spacing([10.0, 6.0]).show(ui, |ui| {
                        ui.strong(tr("Site / path"));
                        ui.strong(tr("User name"));
                        ui.strong(tr("Password"));
                        ui.strong(tr(""));
                        ui.end_row();
                        for (i, c) in s.credentials.iter_mut().enumerate() {
                            ui.add_sized([280.0, 22.0], egui::TextEdit::singleline(&mut c.pattern).hint_text(tr("http://192.168.10.21")));
                            ui.add_sized([140.0, 22.0], egui::TextEdit::singleline(&mut c.user));
                            ui.add_sized([140.0, 22.0], egui::TextEdit::singleline(&mut c.pass).password(true));
                            if ui.button(tr("Delete")).clicked() {
                                remove = Some(i);
                            }
                            ui.end_row();
                        }
                    });
                    if let Some(i) = remove {
                        s.credentials.remove(i);
                    }
                    if ui.button(tr("New...")).clicked() {
                        s.credentials.push(Credential::default());
                    }
                    ui.label(RichText::new(tr("Passwords are encrypted with your Windows account.")).small().weak());
                }
                OptionsTab::Sounds => {
                    ui.label(tr("Play a sound when:"));
                    egui::Grid::new("sounds").num_columns(4).spacing([10.0, 6.0]).show(ui, |ui| {
                        let rows: [(&str, &mut SoundSetting); 4] = [
                            ("A download is complete", &mut s.sounds.complete),
                            ("A download failed", &mut s.sounds.failed),
                            ("The scheduler started", &mut s.sounds.scheduler_start),
                            ("The scheduler stopped", &mut s.sounds.scheduler_stop),
                        ];
                        for (label, snd) in rows {
                            ui.checkbox(&mut snd.enabled, label);
                            ui.add_sized([300.0, 22.0], egui::TextEdit::singleline(&mut snd.path).hint_text(tr("empty = system beep, or a .wav file")));
                            if ui.button(tr("Play")).clicked() {
                                sound::play_path(&snd.path);
                            }
                            ui.end_row();
                        }
                    });
                }
                OptionsTab::FileTypes => {
                    ui.label(tr("Start downloading automatically files with these extensions (separated by spaces):"));
                    ui.add(egui::TextEdit::multiline(&mut s.auto_extensions).desired_width(f32::INFINITY).desired_rows(4));
                    if ui.button(tr("Default settings")).clicked() {
                        s.auto_extensions = default_auto_extensions();
                    }
                    ui.add_space(8.0);
                    ui.label(tr("Do not start downloading automatically from these sites (separated by spaces, * allowed):"));
                    ui.add(egui::TextEdit::multiline(&mut s.excluded_sites).desired_width(f32::INFINITY).desired_rows(3));
                    if ui.button(tr("Default settings")).on_hover_text(tr("Restore the default site list")).clicked() {
                        s.excluded_sites = default_excluded_sites();
                    }
                }
                OptionsTab::SaveTo => {
                    let mut base = s.base_dir.display().to_string();
                    ui.horizontal(|ui| {
                        ui.label(tr("Main download folder"));
                        if ui.add(egui::TextEdit::singleline(&mut base).desired_width(600.0)).changed() {
                            s.base_dir = PathBuf::from(&base);
                        }
                        if ui.button(tr("...")).clicked() {
                            if let Some(path) = pick_folder(&s.base_dir) {
                                s.base_dir = path;
                            }
                        }
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(tr("Temporary folder for unfinished files"));
                        ui.add_sized([360.0, 22.0], egui::TextEdit::singleline(&mut s.temp_dir).hint_text(tr("empty = next to the final file")));
                        if ui.button(tr("...")).clicked() {
                            let start = PathBuf::from(&s.temp_dir);
                            if let Some(p) = pick_folder(&start) {
                                s.temp_dir = p.display().to_string();
                            }
                        }
                    });
                    ui.checkbox(&mut s.use_server_date, tr("Give the file the date reported by the server"));
                    ui.checkbox(&mut s.remember_last_dir, tr("Remember the last folder chosen for each category"));
                    ui.add_space(4.0);
                    egui::ScrollArea::horizontal().auto_shrink([false, true]).show(ui, |ui| { egui::Grid::new("cats").striped(true).num_columns(4).spacing([6.0, 4.0]).show(ui, |ui| {
                        ui.strong(tr("Category"));
                        ui.strong(tr("Folder"));
                        ui.strong(tr(""));
                        ui.strong(tr("File types"));
                        ui.end_row();
                        for c in Category::ALL {
                            ui.label(tr(c.name()));
                            let current = s.folder_for(c);
                            let mut dir_str = current.display().to_string();
                            if ui.add_sized([360.0, 22.0], egui::TextEdit::singleline(&mut dir_str)).changed() {
                                s.category_dirs.insert(c.name().to_string(), PathBuf::from(&dir_str));
                            }
                            if ui.button(tr("...")).on_hover_text(tr("Browse folder")).clicked() {
                                let start = s.folder_for(c);
                                if let Some(path) = pick_folder(&start) {
                                    s.category_dirs.insert(c.name().to_string(), path);
                                }
                            }
                            ui.label(RichText::new(c.extensions()).small());
                            ui.end_row();
                        }
                    }); });
                }
            }
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button(tr("    OK    ")).clicked() {
                    result = Some(true);
                }
                if ui.button(tr("Cancel")).clicked() {
                    result = Some(false);
                }
            });
        });
        if closed { window_open = false; }
        if !window_open && result.is_none() {
            result = Some(false);
        }
        match result {
            Some(true) => {
                let (mut new_settings, _) = self.options.take().unwrap();
                // these change outside this window while it is open: keep their current values
                new_settings.queues = self.settings.queues.clone();
                new_settings.theme = self.settings.theme;
                new_settings.grabber_types = self.settings.grabber_types.clone();
                new_settings.tidy_folders(&self.settings.base_dir);
                set_run_on_startup(new_settings.run_on_startup);
                apply_runtime_settings(&new_settings);
                self.settings = new_settings;
                self.save_state();
            }
            Some(false) => self.options = None,
            None => {}
        }
    }

    fn small_dialogs(&mut self, ctx: &egui::Context) {
        if let Some(id) = self.confirm_redownload {
            let mut answer = None;
            let closed = popup::dialog(ctx, "redownload", tr("Confirm"), 440.0, |ui| {
                ui.label(tr("Delete the existing file and download it again from the beginning?"));
                ui.horizontal(|ui| {
                    if ui.button(tr("  Yes  ")).clicked() { answer = Some(true); }
                    if ui.button(tr("  No  ")).clicked() { answer = Some(false); }
                });
            });
            if closed { answer = Some(false); }
            if let Some(confirmed) = answer {
                self.confirm_redownload = None;
                if confirmed { self.context_action(id, "Confirm redownload"); }
            }
        }
        if !self.settings.confirm_before_delete {
            if let Some((ids, _)) = self.confirm_delete.take() {
                self.delete(&ids, self.settings.delete_files_without_asking);
            }
        }
        if let Some((ids, with_files)) = &mut self.confirm_delete {
            let mut answer = None;
            let closed = popup::dialog(ctx, "confirm", tr("Confirm"), 440.0, |ui| {
                ui.label(format!("{} ({})", tr("Delete the selected downloads from the list?"), ids.len()));
                ui.checkbox(with_files, tr("Also delete finished files from disk"));
                ui.checkbox(&mut self.delete_remember, tr("Remember my choice and do not ask again"));
                ui.horizontal(|ui| {
                    if ui.button(tr("  Yes  ")).clicked() {
                        answer = Some(true);
                    }
                    if ui.button(tr("  No  ")).clicked() {
                        answer = Some(false);
                    }
                });
                // Enter presses the default button, unless another button was just clicked
                if answer.is_none() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    answer = Some(true);
                }
            });
            if closed { answer = Some(false); }
            match answer {
                Some(true) => {
                    let (ids, with_files) = self.confirm_delete.take().unwrap();
                    if std::mem::take(&mut self.delete_remember) {
                        self.settings.confirm_before_delete = false;
                        self.settings.delete_files_without_asking = with_files;
                    }
                    self.delete(&ids, with_files);
                }
                Some(false) => {
                    self.confirm_delete = None;
                    self.delete_remember = false;
                }
                None => {}
            }
        }
        if self.tell_friend {
            let mut open = true;
            let message = "I use Iran Download Manager to download files faster, with pause and resume. Give it a try!";
            let closed = popup::dialog(ctx, "tell", tr("Tell a Friend"), 440.0, |ui| {
                ui.label(message);
                if ui.button(tr("Copy message")).clicked() {
                    ui.ctx().copy_text(message.to_string());
                }
            });
            if closed { open = false; }
            self.tell_friend = open;
        }
        if self.about {
            let mut open = true;
            let closed = popup::dialog(ctx, "about", tr("About"), 440.0, |ui| {
                ui.heading(tr("Iran Download Manager"));
                ui.label(format!("Version {}", env!("CARGO_PKG_VERSION")));
                ui.label(tr("Splits each file into parts and downloads them at the same time, with pause and resume, categories, a queue, a scheduler and a speed limiter."));
            });
            if closed { open = false; }
            self.about = open;
        }
    }

    fn screenshot(&mut self, ctx: &egui::Context) {
        let Some(shot) = &mut self.shot else { return };
        shot.frames += 1;
        ctx.request_repaint();
        if shot.frames == SCREENSHOT_FRAME {
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        }
        let image = ctx.input(|i| i.raw.events.iter().find_map(|e| if let egui::Event::Screenshot { image, .. } = e { Some(image.clone()) } else { None }));
        if let Some(img) = image {
            let [w, h] = img.size;
            let bytes: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
            if let Some(buf) = image::RgbaImage::from_raw(w as u32, h as u32, bytes) {
                if let Some(dir) = shot.path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                if let Err(e) = buf.save(&shot.path) {
                    eprintln!("Cannot save screenshot: {e}");
                }
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if shot.frames > SCREENSHOT_FRAME * 5 {
            eprintln!("Screenshot was not delivered");
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

fn status_text(d: &Download) -> String {
    tr(&status_text_en(d))
}

fn status_text_en(d: &Download) -> String {
    match d.status {
        Status::Complete => "Complete".into(),
        Status::Error => "Error".into(),
        Status::Connecting => "Connecting...".into(),
        Status::Downloading | Status::Stopped => match d.progress() {
            Some(p) if d.downloaded() > 0 => format!("{:.2}%", p * 100.0),
            _ if d.is_running() => "Receiving data...".into(),
            _ if d.in_queue => "Queued".into(),
            _ => String::new(),
        },
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // System tray: X button hides to tray; tray signals control show/exit
        #[cfg(windows)]
        {
            use std::sync::atomic::Ordering;
            if !self.really_exit && self.tray.exit_requested.load(Ordering::Relaxed) {
                self.really_exit = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            if self.tray.show_requested.swap(false, Ordering::Relaxed) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                self.force_top_frames = 3;
            }
            if ctx.input(|i| i.viewport().close_requested()) {
                if self.really_exit {
                    // allow normal close
                } else {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    crate::tray::hide_main();
                }
            }
        }
        // Briefly force window to front (after tray restore or extension trigger)
        if self.force_top_frames > 0 {
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(egui::WindowLevel::AlwaysOnTop));
            self.force_top_frames -= 1;
            if self.force_top_frames == 0 {
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(egui::WindowLevel::Normal));
            }
        }
        if ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::M)) && self.selected.len() == 1 && self.rename_dlg.is_none() {
            let id = *self.selected.iter().next().unwrap();
            self.open_rename(id);
        }
        if ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::A)) && !ctx.wants_keyboard_input() {
            let ids: Vec<u64> = self.downloads.iter().filter_map(|h| { let d = h.d.lock().unwrap(); self.matches_view(&d).then_some(d.id) }).collect();
            self.selected = ids.into_iter().collect();
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Delete)) && !ctx.wants_keyboard_input() && !self.selected.is_empty() && self.confirm_delete.is_none() {
            self.confirm_delete = Some((self.selected.iter().copied().collect(), false));
        }
        // eframe shows the window after its first frames, so the move to the tray waits for that
        if self.hide_after > 0 {
            self.hide_after -= 1;
            if self.hide_after == 0 {
                crate::tray::hide_main();
            }
            ctx.request_repaint();
        }
        // a link file dropped on the window goes to the grabber, a saved list is imported
        let dropped = ctx.input(|i| i.raw.dropped_files.iter().find_map(|f| f.path.clone()));
        if let Some(file) = dropped {
            let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            if ext == "json" {
                self.import_file(&file);
            } else if crate::link_list::INPUT_EXTENSIONS.contains(&ext.as_str()) {
                self.open_link_file(&file);
            } else {
                self.notice = Some(tr("Drop a text or Excel file with links, or a saved download list."));
            }
        }
        self.tick(ctx);
        let menu_bg = widgets::palette(self.settings.theme).menu_bg;
        egui::TopBottomPanel::top("menu").frame(egui::Frame::new().fill(menu_bg)).show(ctx, |ui| self.menu_bar(ui, ctx));
        let toolbar_bg = widgets::palette(self.settings.theme).toolbar_bg;
        egui::TopBottomPanel::top("toolbar").frame(egui::Frame::new().fill(toolbar_bg).inner_margin(egui::Margin::symmetric(6, 3))).show(ctx, |ui| self.toolbar(ui, ctx));
        let pal = widgets::palette(self.settings.theme);
        egui::TopBottomPanel::bottom("status").frame(egui::Frame::new().fill(pal.status_bg).inner_margin(egui::Margin::symmetric(6, 3))).show(ctx, |ui| {
            let running = self.downloads.iter().filter(|h| h.d.lock().unwrap().is_running()).count();
            let speed: f64 = self.downloads.iter().map(|h| h.d.lock().unwrap().speed).sum();
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(format!("{} {}", self.downloads.len(), tr("downloads"))).color(pal.text_dim));
                ui.separator();
                ui.label(egui::RichText::new(format!("{running} {}", tr("active"))).color(pal.text_dim));
                // Total size of the files shown in the table (unknown sizes count as 0)
                let (total, unknown) = self.downloads.iter().fold((0u64, 0usize), |(t, u), h| {
                    let d = h.d.lock().unwrap();
                    if !self.matches_view(&d) { return (t, u); }
                    match d.size { Some(s) => (t + s, u), None => (t, u + 1) }
                });
                let suffix = if unknown > 0 { format!(" (+{unknown} unknown)") } else { String::new() };
                let total_text = egui::RichText::new(format!("{}: {}{suffix}", tr("Total size"), widgets::fmt_size(total))).color(pal.text_dim);
                match self.size_col_x {
                    // placed right under the Size column
                    Some((x, _)) => {
                        let rect = egui::Rect::from_min_size(egui::pos2(x, ui.min_rect().top()), egui::vec2(260.0, ui.min_rect().height().max(18.0)));
                        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(rect), |ui| ui.label(total_text));
                    }
                    None => {
                        ui.separator();
                        ui.label(total_text);
                    }
                }
                if speed > 0.0 {
                    ui.separator();
                    ui.label(egui::RichText::new(widgets::fmt_speed(speed)).color(pal.progress_fill));
                }
                if !self.queues_running.is_empty() {
                    ui.separator();
                    ui.label(egui::RichText::new(tr("Queue running")).color(pal.progress_fill));
                }
                // a search goes on with its window closed: show it, and bring the window back on click
                let mut reopen = None;
                for (mode, grabber) in [(GrabberMode::Site, &self.site_grabber), (GrabberMode::List, &self.list_grabber)] {
                    if let Some(g) = grabber.as_ref().filter(|g| g.searching()) {
                        ui.separator();
                        let text = format!("{} ({} {})", tr("Grabber is searching"), g.found_count(), tr("files found"));
                        if ui.link(egui::RichText::new(text).color(pal.progress_fill)).clicked() {
                            reopen = Some(mode);
                        }
                    }
                }
                if let Some(mode) = reopen {
                    self.open_grabber(mode);
                }
            });
        });
        egui::SidePanel::left("cats").resizable(true).default_width(200.0).frame(egui::Frame::new().fill(pal.sidebar_bg).stroke(egui::Stroke::new(1.0_f32, pal.border))).show(ctx, |ui| self.categories(ui));
        egui::CentralPanel::default().frame(egui::Frame::new().fill(pal.list_bg)).show(ctx, |ui| self.list(ui));
        self.dialogs(ctx);
        self.screenshot(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        for h in &self.downloads {
            engine::stop(h);
        }
        std::thread::sleep(Duration::from_millis(300));
        self.save_state();
        crate::tray::remove_icon();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_in_text_reads_one_link_per_line_without_duplicates() {
        let text = "https://c.com/a.mp4\r\n\r\nnot a link\r\nhttps://c.com/b.mp4\r\nhttps://c.com/a.mp4";
        assert_eq!(urls_in_text(text), ["https://c.com/a.mp4", "https://c.com/b.mp4"]);
    }

    #[test]
    fn a_numbered_range_becomes_one_address_per_number() {
        assert_eq!(batch_urls("https://a.com/p[08-10].zip"), ["https://a.com/p08.zip", "https://a.com/p09.zip", "https://a.com/p10.zip"]);
        assert_eq!(batch_urls("https://a.com/p[9-10].zip"), ["https://a.com/p9.zip", "https://a.com/p10.zip"]);
        assert_eq!(expand_range("https://a.com/p[10-1].zip"), None);
        assert_eq!(expand_range("https://a.com/p[0-5000].zip"), None);
        assert_eq!(expand_range("http://[::1]/file.zip"), None);
    }

    #[test]
    fn a_taken_name_gets_a_number_before_the_extension() {
        let taken = ["a.zip", "a (2).zip", "readme"];
        let free = |name: &str| free_name(name, |candidate| taken.contains(&candidate));
        assert_eq!(free("b.zip"), "b.zip");
        assert_eq!(free("a.zip"), "a (3).zip");
        assert_eq!(free("readme"), "readme (2)");
    }

    #[test]
    fn the_scanner_receives_the_path_through_a_late_expanded_variable() {
        assert_eq!(scanner_command_line("scan.exe -f {path}"), "/V:ON /S /C \"scan.exe -f \"!IDM_FILE!\"\"");
        assert_eq!(scanner_command_line("\"C:\\a b\\s.exe\" \"{path}\""), "/V:ON /S /C \"\"C:\\a b\\s.exe\" \"!IDM_FILE!\"\"");
    }

    #[test]
    fn parse_hash_reads_both_certutil_layouts() {
        let hash = "0123456789abcdef".repeat(4);
        let spaced: String = hash.as_bytes().chunks(2).map(|p| String::from_utf8_lossy(p).into_owned()).collect::<Vec<_>>().join(" ");
        for line in [hash.clone(), spaced] {
            assert_eq!(parse_hash(&format!("SHA256 hash of file x:\r\n{line}\r\nCertUtil: done")), Some(hash.clone()));
        }
        assert_eq!(parse_hash("error"), None);
    }
}
