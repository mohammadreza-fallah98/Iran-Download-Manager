use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

/// Values from MECHANICS.md (the decompiled original); keep both in sync.
pub const PART_TAKEOVER_BYTES: u64 = 50; // function 0x5a4df0
pub const MIN_STORED_SPEED: f64 = 100.0; // function 0x5ba210
pub const DEFAULT_CONNECTIONS: u32 = 8; // estimated
pub const CONNECTION_CHOICES: [u32; 7] = [1, 2, 4, 8, 16, 24, 32]; // estimated
pub const DEFAULT_MAX_AT_ONCE: u32 = 4; // estimated
pub const MIN_SPLIT_BYTES: u64 = 256 * 1024; // estimated: smallest half a part may be cut into
pub const MAX_RETRIES: u32 = 5; // estimated

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Category {
    Compressed,
    Documents,
    Music,
    Programs,
    Video,
    General,
}

impl Category {
    pub const ALL: [Category; 5] = [Category::Compressed, Category::Documents, Category::Music, Category::Programs, Category::Video];

    pub fn name(self) -> &'static str {
        match self {
            Category::Compressed => "Compressed",
            Category::Documents => "Documents",
            Category::Music => "Music",
            Category::Programs => "Programs",
            Category::Video => "Video",
            Category::General => "General",
        }
    }

    /// Default extension lists, function 0x4c94f0.
    pub fn extensions(self) -> &'static str {
        match self {
            Category::Compressed => "zip rar r0* r1* arj gz sit sitx sea ace bz2 7z",
            Category::Documents => "doc pdf ppt pps docx pptx",
            Category::Music => "mp3 wav wma mpa ram ra aac aif m4a tsa",
            Category::Programs => "exe msi",
            Category::Video => "avi mpg mpe mpeg asf wmv mov qt rm mp4 flv m4v webm ogv ogg mkv ts tsv",
            Category::General => "",
        }
    }

    pub fn for_file(file_name: &str) -> Category {
        let ext = match file_name.rsplit_once('.') {
            Some((_, e)) => e.to_ascii_lowercase(),
            None => return Category::General,
        };
        Category::ALL
            .into_iter()
            .find(|c| c.extensions().split(' ').any(|p| extension_matches(p, &ext)))
            .unwrap_or(Category::General)
    }
}

/// `r0*` style patterns match any extension with that prefix.
pub fn extension_matches(pattern: &str, ext: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => ext.starts_with(prefix),
        None => pattern == ext,
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Stopped,
    Connecting,
    Downloading,
    Complete,
    Error,
}

/// One byte range of the file; `end` is exclusive, `None` while the size is unknown.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Part {
    pub start: u64,
    pub end: Option<u64>,
    pub pos: u64,
    #[serde(skip)]
    pub owner: u64,
    #[serde(skip)]
    pub info: String,
}

impl Part {
    pub fn remaining(&self) -> Option<u64> {
        self.end.map(|e| e.saturating_sub(self.pos))
    }

    pub fn is_done(&self) -> bool {
        matches!(self.remaining(), Some(0))
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct HlsState {
    pub total: usize,
    pub done: usize,
    pub bytes: u64,
    /// Segments are fMP4 (init + fragments), so the result is an .mp4.
    #[serde(default)]
    pub fragmented: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Download {
    pub id: u64,
    #[serde(default)]
    pub priority: DownloadPriority,
    /// Where the download came from; each grabber has its own view.
    #[serde(default)]
    pub source: Source,
    pub url: String,
    pub file_name: String,
    pub save_dir: PathBuf,
    pub category: Category,
    pub size: Option<u64>,
    pub resumable: bool,
    pub parts: Vec<Part>,
    pub status: Status,
    pub last_try: String,
    pub description: String,
    pub connections: u32,
    pub speed_limit_kbps: Option<u32>,
    pub in_queue: bool,
    #[serde(default)]
    pub queue_id: u32,
    /// Page the link came from; some sites refuse downloads without it.
    #[serde(default)]
    pub referer: String,
    #[serde(default)]
    pub user_agent: String,
    /// Set for HLS streams: progress is counted in segments.
    #[serde(default)]
    pub hls: Option<HlsState>,
    /// Folder holding the unfinished file; `None` means next to the final file.
    #[serde(default)]
    pub temp_dir: Option<PathBuf>,
    /// `Last-Modified` of the file on the server.
    #[serde(default)]
    pub server_date: Option<String>,
    pub message: String,
    pub last_speed: f64,
    #[serde(skip)]
    pub speed: f64,
    #[serde(skip)]
    pub active_connections: u32,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Debug)]
pub enum DownloadPriority {
    Low,
    #[default]
    Normal,
    High,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Source {
    #[default]
    Manual,
    /// Found by the site grabber.
    Site,
    /// Found by the link list grabber.
    LinkList,
}

impl Download {
    pub fn downloaded(&self) -> u64 {
        match &self.hls {
            Some(h) => h.bytes,
            None => self.parts.iter().map(|p| p.pos - p.start).sum(),
        }
    }

    pub fn final_path(&self) -> PathBuf {
        self.save_dir.join(&self.file_name)
    }

    pub fn temp_path(&self) -> PathBuf {
        match &self.temp_dir {
            // the id keeps two files with the same name apart in a shared folder
            Some(dir) => dir.join(format!("{}-{}.part", self.id, self.file_name)),
            None => self.save_dir.join(format!("{}.part", self.file_name)),
        }
    }

    pub fn is_running(&self) -> bool {
        matches!(self.status, Status::Connecting | Status::Downloading)
    }

    pub fn progress(&self) -> Option<f32> {
        if let Some(h) = self.hls.as_ref().filter(|h| h.total > 0) {
            return Some(if self.status == Status::Complete { 1.0 } else { h.done as f32 / h.total as f32 });
        }
        match (self.status, self.size) {
            (Status::Complete, _) => Some(1.0),
            (_, Some(s)) if s > 0 => Some(self.downloaded() as f32 / s as f32),
            _ => None,
        }
    }

    pub fn time_left_secs(&self) -> Option<u64> {
        if let Some(h) = self.hls.as_ref().filter(|h| h.total > 0 && h.done > 0) {
            // Estimated from the average segment size
            let per_seg = h.bytes as f64 / h.done as f64;
            if self.speed < 1.0 || !self.is_running() {
                return None;
            }
            return Some((per_seg * (h.total - h.done) as f64 / self.speed) as u64);
        }
        let size = self.size?;
        if self.speed < 1.0 || !self.is_running() {
            return None;
        }
        Some((size.saturating_sub(self.downloaded()) as f64 / self.speed) as u64)
    }
}

/// Shared between the window and the download threads.
pub struct Shared {
    pub d: Mutex<Download>,
    pub stop: AtomicBool,
    pub limiter: Mutex<Limiter>,
}

pub type Handle = Arc<Shared>;

pub fn new_handle(d: Download) -> Handle {
    Arc::new(Shared { d: Mutex::new(d), stop: AtomicBool::new(false), limiter: Mutex::new(Limiter::default()) })
}

#[derive(Default)]
pub struct Limiter {
    pub tokens: f64,
    pub last: Option<std::time::Instant>,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Theme {
    Dark,
    Light,
}

impl Default for Theme {
    fn default() -> Self { Theme::Dark }
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Settings {
    pub base_dir: PathBuf,
    pub connections: u32,
    pub max_at_once: u32,
    pub watch_clipboard: bool,
    pub start_at_enabled: bool,
    pub start_at: String,
    pub stop_at_enabled: bool,
    pub stop_at: String,
    #[serde(default)]
    pub theme: Theme,
    #[serde(default)]
    pub run_on_startup: bool,
    #[serde(default)]
    pub category_dirs: HashMap<String, PathBuf>,
    #[serde(default = "default_true")]
    pub show_start_dialog: bool,
    #[serde(default = "default_true")]
    pub confirm_before_delete: bool,
    /// The remembered answer to "also delete finished files", used when nothing is asked.
    #[serde(default)]
    pub delete_files_without_asking: bool,
    #[serde(default)]
    pub add_to_queue_only: bool,
    #[serde(default = "default_true")]
    pub show_complete_dialog: bool,
    #[serde(default = "default_auto_extensions")]
    pub auto_extensions: String,
    #[serde(default = "default_excluded_sites")]
    pub excluded_sites: String,
    #[serde(default)]
    pub proxy: ProxyConfig,
    #[serde(default)]
    pub server_limits: Vec<ServerLimit>,
    #[serde(default)]
    pub sounds: Sounds,
    #[serde(default)]
    pub credentials: Vec<Credential>,
    #[serde(default)]
    pub quota: Quota,
    #[serde(default = "default_queues")]
    pub queues: Vec<QueueDef>,
    /// Overall speed limit in KB/s for all downloads together; 0 means no limit.
    #[serde(default)]
    pub global_speed_limit_kbps: u32,
    #[serde(default)]
    pub slow_mode: bool,
    #[serde(default = "default_slow_mode_limit")]
    pub slow_mode_limit_kbps: u32,
    #[serde(default)]
    pub duplicate_action: DuplicateAction,
    #[serde(default)]
    pub double_click_action: DoubleClickAction,
    #[serde(default)]
    pub ignore_date_change_on_resume: bool,
    /// Empty means the built-in User-Agent.
    #[serde(default)]
    pub user_agent: String,
    /// Program run on every finished file; `{path}` is replaced by the file path. Empty means none.
    #[serde(default)]
    pub antivirus_cmd: String,
    /// Folder for unfinished `.part` files; empty means next to the final file.
    #[serde(default)]
    pub temp_dir: String,
    #[serde(default)]
    pub use_server_date: bool,
    #[serde(default = "default_true")]
    pub remember_last_dir: bool,
    #[serde(default)]
    pub block_key: BlockKey,
    #[serde(default = "default_true")]
    pub ext_intercept: bool,
    #[serde(default = "default_true")]
    pub ext_video_button: bool,
    #[serde(default)]
    pub language: crate::i18n::Language,
    /// Ask which queue to use after "Download Later".
    #[serde(default = "default_true")]
    pub queue_panel_on_later: bool,
    /// Ask which queue to use after adding a group of files (Grabber).
    #[serde(default = "default_true")]
    pub queue_panel_on_batch: bool,
    #[serde(default)]
    pub antivirus_enabled: bool,
    /// Only files with these extensions are scanned; empty means every file.
    #[serde(default = "default_scan_extensions")]
    pub antivirus_extensions: String,
    /// File types last ticked in the grabber windows (space separated).
    #[serde(default = "crate::crawler::default_types")]
    pub grabber_types: String,
    /// Start a failed download again after a while.
    #[serde(default = "default_true")]
    pub auto_retry: bool,
    #[serde(default = "default_auto_retries")]
    pub auto_retries: u32,
}

fn default_auto_retries() -> u32 { 5 }

pub fn default_scan_extensions() -> String {
    "exe msi zip rar 7z iso apk scr bat cmd js vbs ps1 doc docx xls xlsx pdf".into()
}

/// What to do when the same address is added twice.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum DuplicateAction {
    #[default]
    Ask,
    AutoRename,
    Skip,
}

fn default_slow_mode_limit() -> u32 { 128 }

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum DoubleClickAction {
    #[default]
    OpenFile,
    OpenFolder,
    ShowProgress,
}

/// Key that, held while clicking a link, keeps the browser from handing the download over.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum BlockKey {
    #[default]
    Alt,
    Ctrl,
    Shift,
    Off,
}

impl BlockKey {
    pub fn name(self) -> &'static str {
        match self {
            BlockKey::Alt => "Alt",
            BlockKey::Ctrl => "Ctrl",
            BlockKey::Shift => "Shift",
            BlockKey::Off => "None",
        }
    }
}

/// Set from the settings so the engine can use it without a reference to them.
pub static USE_SERVER_DATE: AtomicBool = AtomicBool::new(false);

/// The queue every download without an explicit queue belongs to.
pub const MAIN_QUEUE_ID: u32 = 0;

/// When a queue starts and stops by itself, and what happens after its last file.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct QueueSchedule {
    /// 0 means the global setting.
    pub max_at_once: u32,
    /// False: the start time fires once. True: on the chosen days, optionally repeating.
    pub periodic: bool,
    pub start_on_launch: bool,
    pub start_enabled: bool,
    pub start_at: String,
    pub repeat_enabled: bool,
    pub repeat_hours: u32,
    pub repeat_minutes: u32,
    /// Bit 0 is Saturday.
    pub days: u8,
    pub stop_enabled: bool,
    pub stop_at: String,
    pub retry_enabled: bool,
    pub retries: u32,
    pub open_enabled: bool,
    pub open_file: String,
    pub disconnect: bool,
    pub exit_app: bool,
    pub power_enabled: bool,
    pub power_action: u8,
    pub force: bool,
}

impl Default for QueueSchedule {
    fn default() -> Self {
        QueueSchedule {
            max_at_once: 0, periodic: false, start_on_launch: false, start_enabled: false, start_at: "02:00".into(),
            repeat_enabled: false, repeat_hours: 2, repeat_minutes: 0, days: 0x7F, stop_enabled: false, stop_at: "08:00".into(),
            retry_enabled: false, retries: 10, open_enabled: false, open_file: String::new(), disconnect: false,
            exit_app: false, power_enabled: false, power_action: 0, force: false,
        }
    }
}

impl QueueSchedule {
    /// `day` counts from Saturday = 0; `since_start` is the minutes since the queue was last started.
    pub fn should_start(&self, time: &str, day: u32, since_start: Option<u64>) -> bool {
        if self.periodic && self.days & (1 << day) == 0 {
            return false;
        }
        let interval = u64::from(self.repeat_hours) * 60 + u64::from(self.repeat_minutes);
        let repeat = self.periodic && self.repeat_enabled && interval > 0 && since_start.is_some_and(|m| m >= interval);
        repeat || (self.start_enabled && time == self.start_at.trim())
    }

    pub fn should_stop(&self, time: &str) -> bool {
        self.stop_enabled && time == self.stop_at.trim()
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct QueueDef {
    pub id: u32,
    pub name: String,
    #[serde(default)]
    pub schedule: QueueSchedule,
}

fn default_queues() -> Vec<QueueDef> {
    vec![QueueDef { id: MAIN_QUEUE_ID, name: "Main download queue".into(), schedule: QueueSchedule::default() }]
}

/// Login for sites that ask for a user name and password. On disk only `pass_enc` (DPAPI) is stored.
#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Credential {
    pub pattern: String,
    pub user: String,
    #[serde(skip)]
    pub pass: String,
    #[serde(default)]
    pub pass_enc: String,
}

/// Limit on how much may be downloaded in a time window.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Quota {
    pub enabled: bool,
    pub megabytes: u64,
    pub hours: u64,
}

impl Default for Quota {
    fn default() -> Self {
        Quota { enabled: false, megabytes: 200, hours: 5 }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum ProxyMode {
    #[default]
    None,
    System,
    /// An automatic configuration script (`.pac`), resolved by Windows.
    Pac,
    Manual,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum ProxyKind {
    #[default]
    Http,
    Socks5,
}

/// The password is never written to disk.
#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct ProxyConfig {
    pub mode: ProxyMode,
    #[serde(default)]
    pub kind: ProxyKind,
    #[serde(default)]
    pub pac_url: String,
    pub host: String,
    pub port: String,
    pub user: String,
    #[serde(skip)]
    pub pass: String,
}

/// Max connections for one server (`*.example.com` allowed).
#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct ServerLimit {
    pub host: String,
    pub connections: u32,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct SoundSetting {
    pub enabled: bool,
    /// Empty means the system beep.
    pub path: String,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Sounds {
    pub complete: SoundSetting,
    pub failed: SoundSetting,
    pub scheduler_start: SoundSetting,
    pub scheduler_stop: SoundSetting,
}

fn default_true() -> bool { true }

pub fn default_auto_extensions() -> String {
    Category::ALL.iter().map(|c| c.extensions()).collect::<Vec<_>>().join(" ")
}

pub fn default_excluded_sites() -> String {
    "*.update.microsoft.com download.windowsupdate.com siteseal.thawte.com ecom.cimetz.com *.voice2page.com karboom.io".into()
}

/// Renames, or copies then deletes when the target is on another drive.
pub fn move_file_any(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    std::fs::copy(from, to)?;
    std::fs::remove_file(from)
}

/// Gives the file the date the server reported (`Last-Modified`), when it can be read.
pub fn apply_server_date(path: &std::path::Path, http_date: &str) {
    let Ok(t) = chrono::DateTime::parse_from_rfc2822(http_date.trim()) else { return };
    let secs = t.timestamp();
    if secs <= 0 {
        return;
    }
    let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs as u64);
    if let Ok(f) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = f.set_modified(when);
    }
}

pub fn host_of(url: &str) -> String {
    let rest = url.split("://").nth(1).unwrap_or(url);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or("");
    authority.split(':').next().unwrap_or("").to_ascii_lowercase()
}

/// `*.example.com` matches the domain and all of its subdomains.
pub fn host_matches(pattern: &str, host: &str) -> bool {
    let pattern = pattern.to_ascii_lowercase();
    match pattern.strip_prefix("*.") {
        Some(domain) => host == domain || host.ends_with(&format!(".{domain}")),
        None => host == pattern,
    }
}

impl Default for Settings {
    fn default() -> Self {
        let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        Settings {
            base_dir: home.join("Downloads"),
            connections: DEFAULT_CONNECTIONS,
            max_at_once: DEFAULT_MAX_AT_ONCE,
            watch_clipboard: true,
            start_at_enabled: false,
            start_at: "02:00".into(),
            stop_at_enabled: false,
            stop_at: "08:00".into(),
            theme: Theme::Dark,
            run_on_startup: false,
            category_dirs: HashMap::new(),
            show_start_dialog: true,
            confirm_before_delete: true,
            delete_files_without_asking: false,
            add_to_queue_only: false,
            show_complete_dialog: true,
            auto_extensions: default_auto_extensions(),
            excluded_sites: default_excluded_sites(),
            proxy: ProxyConfig::default(),
            server_limits: Vec::new(),
            sounds: Sounds::default(),
            credentials: Vec::new(),
            quota: Quota::default(),
            queues: default_queues(),
            global_speed_limit_kbps: 0,
            slow_mode: false,
            slow_mode_limit_kbps: default_slow_mode_limit(),
            duplicate_action: DuplicateAction::Ask,
            double_click_action: DoubleClickAction::OpenFile,
            ignore_date_change_on_resume: false,
            user_agent: String::new(),
            antivirus_cmd: String::new(),
            temp_dir: String::new(),
            use_server_date: false,
            remember_last_dir: true,
            block_key: BlockKey::Alt,
            ext_intercept: true,
            ext_video_button: true,
            language: crate::i18n::Language::English,
            queue_panel_on_later: true,
            queue_panel_on_batch: true,
            antivirus_enabled: false,
            antivirus_extensions: default_scan_extensions(),
            grabber_types: crate::crawler::default_types(),
            auto_retry: true,
            auto_retries: default_auto_retries(),
        }
    }
}

impl Settings {
    pub fn effective_speed_limit(&self) -> u32 {
        if !self.slow_mode {
            return self.global_speed_limit_kbps;
        }
        let slow = self.slow_mode_limit_kbps.max(1);
        if self.global_speed_limit_kbps == 0 { slow } else { slow.min(self.global_speed_limit_kbps) }
    }

    /// True when a finished file should be handed to the scanner program.
    pub fn should_scan(&self, file_name: &str) -> bool {
        if !self.antivirus_enabled || self.antivirus_cmd.trim().is_empty() {
            return false;
        }
        if self.antivirus_extensions.trim().is_empty() {
            return true;
        }
        let Some((_, ext)) = file_name.rsplit_once('.') else { return false };
        let ext = ext.to_ascii_lowercase();
        self.antivirus_extensions.split_whitespace().any(|p| extension_matches(&p.to_ascii_lowercase(), &ext))
    }

    pub fn queue_name(&self, id: u32) -> String {
        self.queues.iter().find(|q| q.id == id).map(|q| q.name.clone()).unwrap_or_else(|| "Main download queue".into())
    }

    /// Adds a queue and returns its id.
    /// Moves the old single scheduler (before per-queue schedules) to the main queue, once.
    pub fn migrate_schedule(&mut self) {
        let (start, stop) = (self.start_at_enabled, self.stop_at_enabled);
        if let Some(q) = self.queues.iter_mut().find(|q| q.id == MAIN_QUEUE_ID).filter(|_| start || stop) {
            q.schedule.periodic = true;
            q.schedule.start_enabled = start;
            q.schedule.start_at = self.start_at.clone();
            q.schedule.stop_enabled = stop;
            q.schedule.stop_at = self.stop_at.clone();
        }
        self.start_at_enabled = false;
        self.stop_at_enabled = false;
    }

    pub fn add_queue(&mut self, name: &str) -> u32 {
        let id = self.queues.iter().map(|q| q.id).max().map_or(MAIN_QUEUE_ID, |m| m + 1);
        self.queues.push(QueueDef { id, name: name.trim().to_string(), schedule: QueueSchedule::default() });
        id
    }

    /// Cleans the folder fields after they were typed by hand: an empty one must not mean "here".
    pub fn tidy_folders(&mut self, previous_base: &std::path::Path) {
        let base = self.base_dir.to_string_lossy().trim().to_string();
        self.base_dir = if base.is_empty() { previous_base.to_path_buf() } else { PathBuf::from(base) };
        self.category_dirs.retain(|_, dir| !dir.to_string_lossy().trim().is_empty());
        for dir in self.category_dirs.values_mut() {
            let clean = dir.to_string_lossy().trim().to_string();
            *dir = PathBuf::from(clean);
        }
        self.temp_dir = self.temp_dir.trim().to_string();
    }

    /// Fills in passwords after loading (they are stored encrypted).
    pub fn decrypt_secrets(&mut self) {
        for c in &mut self.credentials {
            c.pass = crate::secret::unprotect(&c.pass_enc);
        }
    }

    /// A copy that is safe to write to disk: plain passwords are replaced by their encrypted form.
    pub fn for_disk(&self) -> Settings {
        let mut s = self.clone();
        for c in &mut s.credentials {
            c.pass_enc = crate::secret::protect(&c.pass);
        }
        s
    }

    /// Connection count for this URL: a matching server exception, else the default.
    pub fn connections_for(&self, url: &str) -> u32 {
        let host = host_of(url);
        self.server_limits
            .iter()
            .find(|l| !l.host.trim().is_empty() && l.connections > 0 && host_matches(l.host.trim(), &host))
            .map(|l| l.connections)
            .unwrap_or(self.connections)
    }

    /// True when the file extension is in the user's auto-download list.
    pub fn is_auto_type(&self, file_name: &str) -> bool {
        let Some((_, ext)) = file_name.rsplit_once('.') else { return false };
        let ext = ext.to_ascii_lowercase();
        self.auto_extensions.split_whitespace().any(|p| extension_matches(&p.to_ascii_lowercase(), &ext))
    }

    /// True when the URL's site is in the "never download automatically" list.
    pub fn is_excluded_site(&self, url: &str) -> bool {
        let host = host_of(url);
        !host.is_empty() && self.excluded_sites.split_whitespace().any(|p| host_matches(p, &host))
    }

    /// One folder per category; respects per-category overrides.
    pub fn folder_for(&self, c: Category) -> PathBuf {
        if let Some(p) = self.category_dirs.get(c.name()) {
            return p.clone();
        }
        match c {
            Category::General => self.base_dir.clone(),
            other => self.base_dir.join(other.name()),
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
pub struct SavedState {
    pub settings: Settings,
    pub downloads: Vec<Download>,
    pub next_id: u64,
}

impl SavedState {
    /// Reads a saved file as far as it can. The second value counts the pieces that had to be
    /// skipped, so the caller can keep a copy of the file before it is overwritten.
    pub fn load(text: &str) -> (SavedState, usize) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else { return (SavedState::default(), 1) };
        let mut problems = 0;
        let settings = match value.get("settings").map(Settings::deserialize) {
            Some(Ok(settings)) => settings,
            Some(Err(_)) => {
                problems += 1;
                Settings::default()
            }
            None => Settings::default(),
        };
        let mut downloads: Vec<Download> = Vec::new();
        for item in value.get("downloads").and_then(|v| v.as_array()).into_iter().flatten() {
            match Download::deserialize(item) {
                Ok(download) => downloads.push(download),
                Err(_) => problems += 1,
            }
        }
        let used = downloads.iter().map(|d| d.id + 1).max().unwrap_or(0);
        let next_id = value.get("next_id").and_then(|v| v.as_u64()).unwrap_or(0).max(used);
        (SavedState { settings, downloads, next_id }, problems)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_mode_respects_the_global_limit() {
        let mut settings = Settings::default();
        settings.global_speed_limit_kbps = 64;
        assert_eq!(settings.effective_speed_limit(), 64);
        settings.slow_mode = true;
        assert_eq!(settings.effective_speed_limit(), 64);
        settings.global_speed_limit_kbps = 0;
        assert_eq!(settings.effective_speed_limit(), 128);
    }

    #[test]
    fn temp_path_uses_temp_dir_with_id_prefix_when_set() {
        let mut d = Download { priority: DownloadPriority::Normal, source: Source::Manual, id: 7, url: String::new(), file_name: "a.zip".into(), save_dir: PathBuf::from("D:/dl"), category: Category::General, size: None, resumable: false, parts: vec![], status: Status::Stopped, last_try: String::new(), description: String::new(), connections: 1, speed_limit_kbps: None, in_queue: false, queue_id: 0, referer: String::new(), user_agent: String::new(), hls: None, temp_dir: None, server_date: None, message: String::new(), last_speed: 0.0, speed: 0.0, active_connections: 0 };
        assert_eq!(d.temp_path(), PathBuf::from("D:/dl").join("a.zip.part"));
        d.temp_dir = Some(PathBuf::from("T:/tmp"));
        assert_eq!(d.temp_path(), PathBuf::from("T:/tmp").join("7-a.zip.part"));
    }

    #[test]
    fn move_file_any_moves_within_a_drive_and_keeps_content() {
        let dir = std::env::temp_dir().join(format!("idm-move-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.bin"), dir.join("b.bin"));
        std::fs::write(&a, b"xyz").unwrap();
        move_file_any(&a, &b).unwrap();
        assert!(!a.exists());
        assert_eq!(std::fs::read(&b).unwrap(), b"xyz");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn should_scan_needs_switch_command_and_matching_extension() {
        let mut s = Settings::default();
        assert!(!s.should_scan("a.exe"));
        s.antivirus_enabled = true;
        assert!(!s.should_scan("a.exe"), "no command yet");
        s.antivirus_cmd = "scan {path}".into();
        assert!(s.should_scan("setup.EXE"));
        assert!(!s.should_scan("movie.mp4"));
        s.antivirus_extensions = String::new();
        assert!(s.should_scan("movie.mp4"));
    }

    #[test]
    fn schedule_starts_on_time_chosen_days_and_repeat() {
        let mut s = QueueSchedule { start_enabled: true, start_at: "02:00".into(), ..Default::default() };
        assert!(s.should_start("02:00", 0, None));
        assert!(!s.should_start("02:01", 0, Some(500)));
        s.periodic = true;
        s.days = 0b10;
        assert!(!s.should_start("02:00", 0, None));
        s.repeat_enabled = true;
        assert!(s.should_start("05:00", 1, Some(120)));
        assert!(!s.should_start("05:00", 1, Some(119)));
    }

    #[test]
    fn load_keeps_the_good_entries_of_a_partly_broken_file() {
        let (state, problems) = SavedState::load(r#"{"settings":{},"downloads":[{"bad":true}],"next_id":3}"#);
        assert_eq!(problems, 1);
        assert!(state.downloads.is_empty());
        assert_eq!(state.next_id, 3);
        assert_eq!(state.settings.connections, DEFAULT_CONNECTIONS);
    }

    #[test]
    fn load_reports_a_damaged_file_and_reads_its_own_output() {
        assert_eq!(SavedState::load("{oops").1, 1);
        let text = serde_json::to_string(&SavedState { next_id: 9, ..Default::default() }).unwrap();
        let (state, problems) = SavedState::load(&text);
        assert_eq!((problems, state.next_id), (0, 9));
    }

    #[test]
    fn tidy_folders_drops_empty_entries_and_keeps_the_previous_main_folder() {
        let mut s = Settings::default();
        s.base_dir = PathBuf::from("   ");
        s.category_dirs.insert("Video".into(), PathBuf::new());
        s.category_dirs.insert("Music".into(), PathBuf::from("D:/My Music "));
        s.tidy_folders(std::path::Path::new("D:/old"));
        assert_eq!(s.base_dir, PathBuf::from("D:/old"));
        assert!(!s.category_dirs.contains_key("Video"));
        assert_eq!(s.category_dirs["Music"], PathBuf::from("D:/My Music"));
    }

    #[test]
    fn add_queue_gives_unique_ids_and_names() {
        let mut s = Settings::default();
        let a = s.add_queue(" Night ");
        let b = s.add_queue("Work");
        assert_ne!(a, b);
        assert_eq!(s.queue_name(a), "Night");
        assert_eq!(s.queue_name(999), "Main download queue");
    }

    #[test]
    fn server_limit_overrides_default_connections_for_matching_host() {
        let mut s = Settings::default();
        s.server_limits.push(ServerLimit { host: "*.cdn.ir".into(), connections: 2 });
        assert_eq!(s.connections_for("https://edge1.cdn.ir/a.rar"), 2);
        assert_eq!(s.connections_for("https://other.com/a.rar"), s.connections);
    }

    #[test]
    fn excluded_site_wildcard_matches_subdomains_only_for_star_patterns() {
        let s = Settings::default();
        assert!(s.is_excluded_site("https://x.update.microsoft.com/a.exe"));
        assert!(s.is_excluded_site("http://download.windowsupdate.com/a.cab"));
        assert!(!s.is_excluded_site("https://evil-download.windowsupdate.com.example.org/a.exe"));
        assert!(!s.is_excluded_site("https://example.com/a.zip"));
    }

    #[test]
    fn auto_type_uses_editable_extension_list() {
        let mut s = Settings::default();
        assert!(s.is_auto_type("a.ZIP"));
        assert!(!s.is_auto_type("a.html"));
        s.auto_extensions = "html".into();
        assert!(s.is_auto_type("a.html"));
        assert!(!s.is_auto_type("a.zip"));
    }

    #[test]
    fn category_for_file_known_extension_matches_original_lists() {
        assert_eq!(Category::for_file("a.ZIP"), Category::Compressed);
        assert_eq!(Category::for_file("movie.part.r01"), Category::Compressed);
        assert_eq!(Category::for_file("song.mp3"), Category::Music);
        assert_eq!(Category::for_file("setup.msi"), Category::Programs);
        assert_eq!(Category::for_file("clip.webm"), Category::Video);
        assert_eq!(Category::for_file("paper.pdf"), Category::Documents);
    }

    #[test]
    fn category_for_file_unknown_or_missing_extension_is_general() {
        assert_eq!(Category::for_file("readme"), Category::General);
        assert_eq!(Category::for_file("page.html"), Category::General);
        assert_eq!(Category::for_file(""), Category::General);
    }
}
