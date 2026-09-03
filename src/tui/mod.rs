//! The full-screen terminal UI: event loop, application state, and rendering.

mod ui;

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::io::{self, Stdout, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use base64::Engine;
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, Event as CEvent, EventStream, KeyCode, KeyEvent,
    KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use futures_util::StreamExt;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::Terminal;
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::sync::Semaphore;

use crate::config::{update_cache_host, update_cache_key, Config, State};
use crate::docker::model::{UpdateInfo, UpdateStatus};
use crate::docker::{
    ApplyProgress, ApplyStage, ContainerInfo, ContainerStats, DiskUsage, DockerClient, ImageInfo,
    StageState,
};
use crate::registry;
use crate::theme::Theme;

/// Top-level view tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Images,
    Containers,
    Space,
}

impl Tab {
    pub const ALL: [Tab; 3] = [Tab::Images, Tab::Containers, Tab::Space];

    pub fn title(&self) -> &'static str {
        match self {
            Tab::Images => "Images",
            Tab::Containers => "Containers",
            Tab::Space => "Space",
        }
    }

    fn index(&self) -> usize {
        Self::ALL.iter().position(|t| t == self).unwrap_or(0)
    }

    fn next(&self) -> Tab {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    fn prev(&self) -> Tab {
        Self::ALL[(self.index() + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// A sortable list column. Which columns are valid depends on the active tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Version,
    Date,
    Source,
    Size,
    Update,
    Image,
    State,
    Cpu,
    Mem,
}

impl SortKey {
    /// The ordered sortable columns for a tab, each paired with its header label.
    pub fn columns(tab: Tab) -> &'static [(&'static str, SortKey)] {
        match tab {
            Tab::Images => &[
                ("IMAGE", SortKey::Name),
                ("VERSION", SortKey::Version),
                ("DATE", SortKey::Date),
                ("SOURCE", SortKey::Source),
                ("SIZE", SortKey::Size),
                ("UPDATE", SortKey::Update),
            ],
            Tab::Containers => &[
                ("NAME", SortKey::Name),
                ("IMAGE", SortKey::Image),
                ("STATE", SortKey::State),
                ("CPU%", SortKey::Cpu),
                ("MEM", SortKey::Mem),
                ("UPDATE", SortKey::Update),
            ],
            Tab::Space => &[],
        }
    }

    /// Short label for status messages.
    fn label(self) -> &'static str {
        match self {
            SortKey::Name => "name",
            SortKey::Version => "version",
            SortKey::Date => "date",
            SortKey::Source => "source",
            SortKey::Size => "size",
            SortKey::Update => "update",
            SortKey::Image => "image",
            SortKey::State => "state",
            SortKey::Cpu => "cpu",
            SortKey::Mem => "mem",
        }
    }
}

/// Which modal overlay (if any) is currently active.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Overlay {
    None,
    Help,
    Logs,
    Changelog,
    HostPicker,
    Prune,
    /// Fuzzy command palette.
    Palette,
    /// Details of the selected image's update check (versions, dates, changelog).
    UpdateDetails,
    /// Live progress of an in-flight container update.
    ApplyProgress,
    /// Live progress of an in-flight prune operation.
    PruneProgress,
    /// A single-line text input (e.g. pinning a changelog source).
    Input,
    /// Inspect details for the selected container.
    ContainerInfo,
    /// A yes/no confirmation, carrying the action to run on confirm.
    Confirm(ConfirmAction),
}

/// What a text-input overlay is collecting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputPurpose {
    /// Pin the GitHub `owner/repo` changelog source for an image reference.
    ChangelogSource(String),
    /// Rename a container by id.
    RenameContainer(String),
    /// Filter the active container log buffer.
    LogSearch,
    /// Add a new tag to the source image id.
    TagImage(String),
    /// Run an interactive command in a container by id.
    ExecCommand(String),
}

#[derive(Debug, Clone, Copy)]
pub enum ContainerRow<'a> {
    Project {
        name: &'a str,
        count: usize,
        collapsed: bool,
    },
    Container(&'a ContainerInfo),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TerminalRequest {
    Shell(String),
    Exec { id: String, command: String },
    Attach(String),
}

impl TerminalRequest {
    fn label(&self) -> &'static str {
        match self {
            Self::Shell(_) => "container shell",
            Self::Exec { .. } => "container command",
            Self::Attach(_) => "container attach",
        }
    }
}

/// An action invokable from the command palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteAction {
    Refresh,
    CheckAll,
    CancelChecks,
    OpenPrune,
    PruneAll,
    CycleTheme,
    GotoImages,
    GotoContainers,
    GotoSpace,
    ApplySelected,
    ApplyAll,
    LogsSelected,
    ShellSelected,
    ExecSelected,
    AttachSelected,
    ComposeCommands,
    RestartSelected,
    PauseSelected,
    KillSelected,
    RenameSelected,
    StartStopSelected,
    DeferSelected,
    ChangelogSelected,
    TagSelectedImage,
    PushSelectedImage,
    CopySelectedReference,
    NextHost,
    NotifyTest,
    ClearDeferrals,
    ShowMessages,
    Quit,
}

impl PaletteAction {
    /// The full catalog of palette actions with display labels.
    pub fn catalog() -> &'static [(&'static str, PaletteAction)] {
        &[
            ("Refresh data", PaletteAction::Refresh),
            ("Check all for updates", PaletteAction::CheckAll),
            ("Cancel running update checks", PaletteAction::CancelChecks),
            ("Prune menu", PaletteAction::OpenPrune),
            ("Prune everything unused", PaletteAction::PruneAll),
            ("Cycle theme", PaletteAction::CycleTheme),
            ("Go to: Images", PaletteAction::GotoImages),
            ("Go to: Containers", PaletteAction::GotoContainers),
            ("Go to: Space", PaletteAction::GotoSpace),
            (
                "Apply update to selected container",
                PaletteAction::ApplySelected,
            ),
            ("Apply all available updates", PaletteAction::ApplyAll),
            ("Logs of selected container", PaletteAction::LogsSelected),
            (
                "Open shell in selected container",
                PaletteAction::ShellSelected,
            ),
            (
                "Run command in selected container",
                PaletteAction::ExecSelected,
            ),
            (
                "Attach to selected container",
                PaletteAction::AttachSelected,
            ),
            (
                "Show Compose update commands",
                PaletteAction::ComposeCommands,
            ),
            ("Restart selected container", PaletteAction::RestartSelected),
            (
                "Pause/resume selected container",
                PaletteAction::PauseSelected,
            ),
            ("Kill selected container", PaletteAction::KillSelected),
            ("Rename selected container", PaletteAction::RenameSelected),
            (
                "Start/stop selected container",
                PaletteAction::StartStopSelected,
            ),
            ("Changelog of selection", PaletteAction::ChangelogSelected),
            ("Tag selected image", PaletteAction::TagSelectedImage),
            ("Push selected image", PaletteAction::PushSelectedImage),
            (
                "Copy selected image reference",
                PaletteAction::CopySelectedReference,
            ),
            ("Defer selected 30 days", PaletteAction::DeferSelected),
            ("Switch to next host", PaletteAction::NextHost),
            ("Send test notification", PaletteAction::NotifyTest),
            ("Clear all deferrals", PaletteAction::ClearDeferrals),
            ("Show activity messages", PaletteAction::ShowMessages),
            ("Quit", PaletteAction::Quit),
        ]
    }
}

/// Actions that require confirmation before running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmAction {
    RemoveContainer(String, String),
    RemoveImage(String, String),
    PruneImages(bool),
    PruneContainers,
    PruneVolumes,
    PruneBuildCache,
    PruneAll,
    ApplyUpdate(String, String),
    ApplyAll(Vec<(String, String)>),
    KillContainer(String, String),
}

impl ConfirmAction {
    /// Whether the action risks data loss and so should default to "No".
    pub fn is_destructive(&self) -> bool {
        matches!(
            self,
            ConfirmAction::RemoveContainer(..)
                | ConfirmAction::RemoveImage(..)
                | ConfirmAction::KillContainer(..)
                | ConfirmAction::PruneVolumes
                | ConfirmAction::PruneAll
        )
    }
}

/// A UI action triggerable by a key or a mouse click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiAction {
    Refresh,
    CheckSelected,
    CheckAll,
    Details,
    Apply,
    ApplyAll,
    Pull,
    Info,
    Filter,
    ClearFilter,
    DismissStatus,
    NextHost,
    StartStop,
    Restart,
    Pause,
    Kill,
    Rename,
    Logs,
    Changelog,
    Remove,
    Defer,
    OpenPrune,
    CycleTheme,
    CycleSort,
    ToggleMouse,
    Help,
    OpenPalette,
    Quit,
    PruneImages(bool),
    PruneContainers,
    PruneVolumes,
    PruneBuildCache,
    PruneAll,
    ConfirmYes,
    ConfirmNo,
    CloseOverlay,
    CancelOperation,
    CommitInput,
    CancelInput,
    EditChangelogSource,
    ToggleLogFollow,
    ToggleLogTimestamps,
    SearchLogs,
    PaletteItem(usize),
}

/// What a clickable screen region maps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickTarget {
    Tab(Tab),
    Row(usize),
    Host(usize),
    ListScroll(usize),
    OverlayScroll(usize),
    Action(UiAction),
    /// A column header; clicking sorts by that column.
    Header(SortKey),
    /// A non-interactive region (e.g. an overlay backdrop) that absorbs clicks
    /// so they neither act nor dismiss the overlay.
    Inert,
}

/// A rectangular hit region recorded during rendering.
#[derive(Debug, Clone, Copy)]
pub struct ClickRegion {
    pub rect: Rect,
    pub target: ClickTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusSeverity {
    Info,
    Success,
    Warning,
    Error,
}

fn status_severity(message: &str) -> StatusSeverity {
    let normalized = message.to_lowercase();
    if normalized.contains("error") || normalized.contains("failed") {
        StatusSeverity::Error
    } else if normalized.contains("cancel")
        || normalized.starts_with("no ")
        || normalized.contains("disabled")
        || normalized.contains("cannot")
        || normalized.contains("must ")
    {
        StatusSeverity::Warning
    } else if normalized.starts_with("removed ")
        || normalized.starts_with("started ")
        || normalized.starts_with("stopped ")
        || normalized.starts_with("restarted ")
        || normalized.starts_with("copied ")
        || normalized.contains(" complete")
    {
        StatusSeverity::Success
    } else {
        StatusSeverity::Info
    }
}

impl ClickRegion {
    /// Whether the given screen coordinate falls inside this region.
    fn contains(&self, x: u16, y: u16) -> bool {
        x >= self.rect.x
            && x < self.rect.x + self.rect.width
            && y >= self.rect.y
            && y < self.rect.y + self.rect.height
    }
}

/// The status of a single apply step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepStatus {
    Pending,
    Running,
    Done,
    Failed,
}

/// Live state of an in-progress (or finished) container update.
#[derive(Debug, Clone)]
pub struct ApplyState {
    pub title: String,
    pub steps: Vec<(ApplyStage, StepStatus)>,
    pub rollback: Option<StepStatus>,
    pub log: Vec<String>,
    pub error: Option<String>,
    pub finished: bool,
    pub success: bool,
}

impl ApplyState {
    fn new(title: String) -> Self {
        Self {
            title,
            steps: ApplyStage::SEQUENCE
                .iter()
                .map(|s| (*s, StepStatus::Pending))
                .collect(),
            rollback: None,
            log: Vec::new(),
            error: None,
            finished: false,
            success: false,
        }
    }

    /// Fold a progress event into the state.
    fn apply(&mut self, progress: ApplyProgress) {
        match progress {
            ApplyProgress::Log(line) => {
                self.log.push(line);
                if self.log.len() > 300 {
                    let excess = self.log.len() - 300;
                    self.log.drain(0..excess);
                }
            }
            ApplyProgress::Stage(ApplyStage::Done, state) => {
                self.finished = true;
                self.success = matches!(state, StageState::Done);
                if let StageState::Failed(m) = state {
                    if self.error.is_none() {
                        self.error = Some(m);
                    }
                }
            }
            ApplyProgress::Stage(ApplyStage::Rollback, state) => {
                self.rollback = Some(step_status(&state));
            }
            ApplyProgress::Stage(stage, state) => {
                if let Some(entry) = self.steps.iter_mut().find(|(s, _)| *s == stage) {
                    entry.1 = step_status(&state);
                }
                if let StageState::Failed(m) = state {
                    self.error = Some(m);
                }
            }
        }
    }
}

fn step_status(state: &StageState) -> StepStatus {
    match state {
        StageState::Start => StepStatus::Running,
        StageState::Done => StepStatus::Done,
        StageState::Failed(_) => StepStatus::Failed,
    }
}

/// One category of unused data to prune.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PruneKind {
    Containers,
    Images(bool),
    Volumes,
    BuildCache,
}

impl PruneKind {
    pub fn label(self) -> &'static str {
        match self {
            PruneKind::Containers => "Remove stopped containers",
            PruneKind::Images(false) => "Remove dangling images",
            PruneKind::Images(true) => "Remove unused images",
            PruneKind::Volumes => "Remove unused volumes",
            PruneKind::BuildCache => "Clear build cache",
        }
    }
}

/// One step of a prune run: its label, live status, and result detail.
#[derive(Debug, Clone)]
pub struct PruneStep {
    pub label: &'static str,
    pub status: StepStatus,
    /// Freed amount on success, or the error message on failure.
    pub detail: String,
}

/// Live state of an in-progress (or finished) prune run.
#[derive(Debug, Clone)]
pub struct PruneState {
    pub title: String,
    pub steps: Vec<PruneStep>,
    pub total_freed: i64,
    pub failures: usize,
    pub finished: bool,
}

impl PruneState {
    fn new(title: String, kinds: &[PruneKind]) -> Self {
        Self {
            title,
            steps: kinds
                .iter()
                .map(|k| PruneStep {
                    label: k.label(),
                    status: StepStatus::Pending,
                    detail: String::new(),
                })
                .collect(),
            total_freed: 0,
            failures: 0,
            finished: false,
        }
    }
}

/// A progress event from a background prune task.
#[derive(Debug, Clone)]
pub enum PruneEvent {
    Start(usize),
    Done(usize, i64),
    Failed(usize, String),
    Cancelled,
    Finished,
}

/// A subsequence fuzzy score: `Some(score)` if every query char appears in order,
/// with a bonus for consecutive matches. Higher is better. Empty query matches all.
fn fuzzy_score(query: &str, text: &str) -> Option<i32> {
    let q: Vec<char> = query.to_lowercase().chars().collect();
    if q.is_empty() {
        return Some(0);
    }
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let mut qi = 0;
    let mut score = 0;
    let mut prev: Option<usize> = None;
    for (i, &c) in t.iter().enumerate() {
        if qi < q.len() && c == q[qi] {
            if prev == Some(i.wrapping_sub(1)) {
                score += 5;
            }
            score += 1;
            prev = Some(i);
            qi += 1;
        }
    }
    (qi == q.len()).then_some(score)
}

/// Compare two optional strings, ordering `None` last.
fn opt_cmp(a: &Option<String>, b: &Option<String>) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (Some(x), Some(y)) => x.to_lowercase().cmp(&y.to_lowercase()),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// A sort rank for an update status: most actionable first, unknown last.
fn update_rank(info: Option<&UpdateInfo>) -> u8 {
    match info.map(|i| &i.status) {
        Some(UpdateStatus::UpdateAvailable) => 0,
        Some(UpdateStatus::Checking) => 1,
        Some(UpdateStatus::UpToDate) => 2,
        Some(UpdateStatus::LocalOnly) => 3,
        Some(UpdateStatus::ComparisonUnavailable) => 4,
        Some(UpdateStatus::Error(_)) => 5,
        None => 6,
    }
}

fn char_byte_index(value: &str, character_index: usize) -> usize {
    value
        .char_indices()
        .nth(character_index)
        .map(|(byte, _)| byte)
        .unwrap_or(value.len())
}

/// Messages delivered to the main loop from background tasks and input.
enum AppEvent {
    Input(CEvent),
    Tick,
    /// An update check completed for a host/reference/local-image cache key.
    UpdateResult(Option<u64>, String, String, UpdateInfo),
    /// Data reloaded from the daemon.
    Reloaded(u64, u64, ReloadData),
    /// A host-bound task requested a fresh reload.
    RequestReload(u64),
    /// Container logs loaded.
    Logs(u64, u64, Vec<String>),
    /// One line from an active log-follow stream.
    LogLine(u64, u64, String),
    /// The active log-follow stream ended.
    LogFollowEnded(u64, u64, Option<String>),
    /// Changelog releases loaded.
    Changelog(u64, u64, String, Vec<registry::Release>),
    /// A stats sample for a container.
    Stats(u64, String, ContainerStats),
    /// A newly connected client after a host switch (request, index, client).
    HostConnected(u64, usize, DockerClient),
    /// A host connection attempt failed (request, message).
    HostConnectFailed(u64, String),
    /// Inspect details for a container (title, label/value pairs).
    ContainerDetails(u64, u64, String, Vec<(String, String)>),
    /// A structured container-update progress event.
    Apply(u64, ApplyProgress),
    /// A structured prune progress event.
    Prune(u64, PruneEvent),
    /// A transient status message.
    Message(String),
}

/// A batch of freshly loaded daemon data.
struct ReloadData {
    images: Vec<ImageInfo>,
    containers: Vec<ContainerInfo>,
    usage: DiskUsage,
}

/// The application state.
pub struct App {
    client: DockerClient,
    config: Config,
    state: State,
    theme: Theme,
    tab: Tab,
    overlay: Overlay,

    images: Vec<ImageInfo>,
    containers: Vec<ContainerInfo>,
    usage: Option<DiskUsage>,

    /// Selection index per tab.
    selected: usize,
    /// Remembered selection per list tab, restored on tab switch.
    sel_images: usize,
    sel_containers: usize,

    /// Sort column and direction (`true` = descending) for each list tab.
    sort_images: (SortKey, bool),
    sort_containers: (SortKey, bool),
    collapsed_projects: HashSet<String>,

    /// host/reference/local-image key -> latest known update status.
    updates: HashMap<String, UpdateInfo>,
    /// image reference -> latest stats sample.
    stats: HashMap<String, ContainerStats>,

    /// Scrollback (styled) for the logs / changelog overlay.
    overlay_view: Vec<Line<'static>>,
    overlay_scroll: Cell<usize>,
    overlay_title: String,
    log_lines: Vec<String>,
    log_query: String,
    log_container: Option<String>,
    log_follow: bool,
    log_timestamps: bool,
    log_cancel: Option<tokio::sync::oneshot::Sender<()>>,

    status_message: String,
    sticky_error: Option<String>,
    status_history: Vec<(StatusSeverity, String)>,
    should_quit: bool,
    terminal_requested: Option<TerminalRequest>,

    /// Command palette query and selected index.
    palette_query: String,
    palette_index: usize,

    /// Incremental list filter and whether the input is currently focused.
    filter: String,
    filter_active: bool,

    /// Configured hosts as `(name, endpoint)`; `None` endpoint means the local socket.
    hosts: Vec<(String, Option<String>)>,
    host_index: usize,
    /// Incremented whenever the active Docker host changes.
    host_generation: u64,
    /// Latest requested host connection; stale results are ignored.
    host_switch_generation: u64,
    host_picker_index: usize,
    /// Latest reload request for the active host.
    reload_generation: u64,
    /// Latest details/logs/changelog request.
    request_generation: u64,
    /// Latest apply operation; late progress from older operations is ignored.
    apply_generation: u64,
    /// Cooperative cancellation token for the active pull/apply/prune operation.
    operation_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,

    /// Pending batch-apply queue of `(container_id, image)`.
    apply_queue: Vec<(String, String)>,

    /// Text-input overlay buffer, prompt, and purpose.
    input_buffer: String,
    input_cursor: usize,
    input_prompt: String,
    input_purpose: Option<InputPurpose>,

    /// Whether a full update check should run after the first data load.
    pending_startup_check: bool,

    /// State of an in-progress or finished container update.
    apply: Option<ApplyState>,

    /// State of an in-progress or finished prune run.
    prune: Option<PruneState>,

    /// Clickable regions recorded during the last render.
    regions: Vec<ClickRegion>,

    /// Whether mouse capture is on. Turning it off lets the terminal select text.
    mouse_enabled: bool,

    /// Row scroll offset of the active list, written during render.
    list_offset: Cell<usize>,

    /// Whether runtime state has unsaved changes, and when it was last flushed.
    state_dirty: bool,
    last_state_save: Instant,
    config_modified: Option<std::time::SystemTime>,

    /// Shared cap for manual/startup registry checks.
    update_limit: Arc<Semaphore>,
    /// Abort handles for outstanding manual update-check tasks.
    update_tasks: Vec<tokio::task::AbortHandle>,

    tx: UnboundedSender<AppEvent>,
}

/// Run the TUI. Sets up the terminal, runs the loop, and always restores it.
pub async fn run(config: Config) -> Result<()> {
    let client = DockerClient::connect_local().await?;

    let mut terminal = setup_terminal()?;
    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();

    let theme = Theme::by_name(&config.theme);
    let mut state = State::load();
    let mut configured_host_names = vec!["local".to_string()];
    configured_host_names.extend(config.hosts.iter().map(|host| host.name.clone()));
    state.prune_update_cache(&configured_host_names);
    // Restore previously fetched update results so they show immediately.
    let updates = state.update_cache.clone();
    // Host list: the local socket first, then any configured remotes.
    let mut hosts: Vec<(String, Option<String>)> = vec![("local".to_string(), None)];
    for h in &config.hosts {
        hosts.push((h.name.clone(), Some(h.endpoint.clone())));
    }
    let pending_startup_check = config.check_on_start;
    let config_modified = Config::modified_time();
    let mut app = App {
        client,
        state,
        theme,
        tab: Tab::Images,
        overlay: Overlay::None,
        images: Vec::new(),
        containers: Vec::new(),
        usage: None,
        selected: 0,
        sel_images: 0,
        sel_containers: 0,
        sort_images: (SortKey::Name, false),
        sort_containers: (SortKey::Name, false),
        collapsed_projects: HashSet::new(),
        updates,
        stats: HashMap::new(),
        overlay_view: Vec::new(),
        overlay_scroll: Cell::new(0),
        overlay_title: String::new(),
        log_lines: Vec::new(),
        log_query: String::new(),
        log_container: None,
        log_follow: false,
        log_timestamps: false,
        log_cancel: None,
        status_message: "Loading…".to_string(),
        sticky_error: None,
        status_history: Vec::new(),
        should_quit: false,
        terminal_requested: None,
        palette_query: String::new(),
        palette_index: 0,
        filter: String::new(),
        filter_active: false,
        hosts,
        host_index: 0,
        host_generation: 0,
        host_switch_generation: 0,
        host_picker_index: 0,
        reload_generation: 0,
        request_generation: 0,
        apply_generation: 0,
        operation_cancel: None,
        apply_queue: Vec::new(),
        input_buffer: String::new(),
        input_cursor: 0,
        input_prompt: String::new(),
        input_purpose: None,
        pending_startup_check,
        apply: None,
        prune: None,
        regions: Vec::new(),
        mouse_enabled: true,
        list_offset: Cell::new(0),
        state_dirty: false,
        last_state_save: Instant::now(),
        config_modified,
        update_limit: Arc::new(Semaphore::new(4)),
        update_tasks: Vec::new(),
        config,
        tx: tx.clone(),
    };

    let mut input_task = spawn_input_reader(tx.clone());

    // Initial data load.
    app.spawn_reload();

    // Scheduled background update checks + notifications.
    if app.config.schedule.enabled {
        let local_client = app.client.clone();
        let mut scheduled_hosts = vec![("local".to_string(), None)];
        scheduled_hosts.extend(
            app.config
                .hosts
                .iter()
                .map(|host| (host.name.clone(), Some(host.endpoint.clone()))),
        );
        let interval = Duration::from_secs(
            app.config
                .schedule
                .interval_minutes
                .clamp(1, 525_600)
                .saturating_mul(60),
        );
        let notify = app.config.notify.clone();
        let scheduler_tx = tx.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.tick().await; // consume the immediate first tick (no startup spam)
                                 // Latest version already notified per image, so the same update isn't
                                 // re-announced on every interval.
            let mut notified: HashMap<String, String> = HashMap::new();
            loop {
                ticker.tick().await;
                // Reload state each tick so runtime deferrals are respected.
                let state = State::load();
                let mut fresh = Vec::new();
                for (host_name, endpoint) in &scheduled_hosts {
                    let client = match endpoint {
                        Some(endpoint) => match DockerClient::connect(endpoint).await {
                            Ok(client) => client,
                            Err(error) => {
                                let _ = scheduler_tx.send(AppEvent::Message(format!(
                                    "scheduler: {host_name}: {error}"
                                )));
                                continue;
                            }
                        },
                        None => local_client.clone(),
                    };
                    let containers = match client.list_containers(true).await {
                        Ok(containers) => containers,
                        Err(error) => {
                            let _ = scheduler_tx.send(AppEvent::Message(format!(
                                "scheduler: {host_name}: listing containers failed: {error}"
                            )));
                            continue;
                        }
                    };
                    let checks = futures_util::stream::iter(
                        containers
                            .into_iter()
                            .filter(|c| c.updates_enabled && !state.is_deferred(&c.image)),
                    )
                    .map(|container| {
                        let client = client.clone();
                        async move {
                            let info = client
                                .check_update_detailed(&container.image_id, &container.image)
                                .await;
                            (container, info)
                        }
                    })
                    .buffer_unordered(4)
                    .collect::<Vec<_>>()
                    .await;
                    for (container, info) in checks {
                        let key =
                            update_cache_key(host_name, &container.image, &container.image_id);
                        let _ = scheduler_tx.send(AppEvent::UpdateResult(
                            None,
                            key.clone(),
                            container.image.clone(),
                            info.clone(),
                        ));
                        if info.status == UpdateStatus::UpdateAvailable {
                            let signature = format!(
                                "{}:{:?}:{:?}:{:?}",
                                container.image_id,
                                info.remote_digest,
                                info.latest_label(),
                                info.latest_date
                            );
                            if notified.get(&key) != Some(&signature) {
                                notified.insert(key, signature);
                                fresh.push(format!(
                                    "{host_name}: {} ({})",
                                    container.name, container.image
                                ));
                            }
                        }
                    }
                }
                if !fresh.is_empty() {
                    if let Some(url) = &notify.url {
                        let body = fresh.join("\n");
                        let _ = crate::notify::notify(
                            url,
                            notify.kind,
                            "Docker updates available",
                            &body,
                        )
                        .await;
                    }
                    let _ = scheduler_tx.send(AppEvent::Message(format!(
                        "scheduler: {} new update(s) available",
                        fresh.len()
                    )));
                }
            }
        });
    }

    // Main loop.
    let result = loop {
        if app.should_quit {
            break Ok(());
        }
        let mut regions: Vec<ClickRegion> = Vec::new();
        if let Err(e) = terminal.draw(|f| ui::draw(f, &app, &mut regions)) {
            break Err(e.into());
        }
        app.regions = regions;
        match rx.recv().await {
            Some(event) => {
                if let Err(e) = app.handle_event(event).await {
                    app.set_status(format!("error: {e}"));
                }
                if let Some(request) = app.terminal_requested.take() {
                    input_task.abort();
                    restore_terminal(&mut terminal)?;
                    let endpoint = app.hosts[app.host_index].1.as_deref();
                    let label = request.label();
                    let result = run_container_terminal(&request, endpoint);
                    terminal = enter_terminal()?;
                    input_task = spawn_input_reader(tx.clone());
                    let message = match result {
                        Ok(()) => format!("{label} closed"),
                        Err(error) => format!("{label} error: {error}"),
                    };
                    app.set_status(message);
                    app.spawn_reload();
                }
            }
            None => break Ok(()),
        }
    };

    restore_terminal(&mut terminal)?;
    // Persist runtime state (deferred updates, changelog sources).
    let _ = app.state.save();
    result
}

impl App {
    fn refresh_log_view(&mut self) {
        let query = self.log_query.trim().to_lowercase();
        self.overlay_view = self
            .log_lines
            .iter()
            .filter(|line| query.is_empty() || fuzzy_score(&query, line).is_some())
            .cloned()
            .map(Line::from)
            .collect();
    }

    // ── Accessors used by the renderer ─────────────────────────────────────
    pub fn theme(&self) -> &Theme {
        &self.theme
    }
    pub fn ascii(&self) -> bool {
        self.config.ascii
    }
    pub fn tab(&self) -> Tab {
        self.tab
    }
    pub fn overlay(&self) -> &Overlay {
        &self.overlay
    }
    pub fn usage(&self) -> Option<&DiskUsage> {
        self.usage.as_ref()
    }
    pub fn selected(&self) -> usize {
        self.selected
    }
    /// The active sort column and direction for the current tab.
    pub fn sort(&self) -> (SortKey, bool) {
        self.sort_state(self.tab)
    }
    fn host_name(&self) -> &str {
        &self.hosts[self.host_index].0
    }
    pub fn image_update(&self, image: &ImageInfo) -> Option<&UpdateInfo> {
        let reference = image.primary_reference()?;
        self.updates
            .get(&update_cache_key(self.host_name(), &reference, &image.id))
    }
    pub fn container_update(&self, container: &ContainerInfo) -> Option<&UpdateInfo> {
        self.updates.get(&update_cache_key(
            self.host_name(),
            &container.image,
            &container.image_id,
        ))
    }
    pub fn update_is_stale(&self, info: &UpdateInfo) -> bool {
        let Some(checked_at) = info.checked_at else {
            return !matches!(info.status, UpdateStatus::Checking);
        };
        let ttl = chrono::Duration::minutes(self.config.cache_ttl_minutes as i64);
        chrono::Utc::now().signed_duration_since(checked_at) > ttl
    }

    /// The selected row's image reference plus its update info, if any.
    pub fn selected_update(&self) -> Option<(String, Option<&UpdateInfo>)> {
        match self.tab {
            Tab::Images => {
                let image = self.selected_image()?;
                let reference = image.primary_reference()?;
                Some((reference, self.image_update(&image)))
            }
            Tab::Containers => {
                let container = self.selected_container()?;
                Some((container.image.clone(), self.container_update(&container)))
            }
            Tab::Space => None,
        }
    }
    pub fn stats(&self) -> &HashMap<String, ContainerStats> {
        &self.stats
    }
    pub fn status_message(&self) -> &str {
        self.sticky_error.as_deref().unwrap_or(&self.status_message)
    }
    pub fn status_severity(&self) -> StatusSeverity {
        status_severity(self.status_message())
    }
    pub fn overlay_view(&self) -> &[Line<'static>] {
        &self.overlay_view
    }
    pub fn overlay_scroll(&self) -> usize {
        self.overlay_scroll.get()
    }
    /// Record the (clamped) overlay scroll position chosen during render.
    pub fn set_overlay_scroll(&self, v: usize) {
        self.overlay_scroll.set(v);
    }
    pub fn overlay_title(&self) -> &str {
        &self.overlay_title
    }
    pub fn log_follow(&self) -> bool {
        self.log_follow
    }
    pub fn log_query(&self) -> &str {
        &self.log_query
    }
    pub fn palette_query(&self) -> &str {
        &self.palette_query
    }
    pub fn apply(&self) -> Option<&ApplyState> {
        self.apply.as_ref()
    }
    pub fn prune(&self) -> Option<&PruneState> {
        self.prune.as_ref()
    }
    pub fn palette_index(&self) -> usize {
        self.palette_index
    }

    /// The list scroll offset recorded at the last render.
    pub fn list_offset(&self) -> usize {
        self.list_offset.get()
    }
    /// Record the list scroll offset chosen during render.
    pub fn set_list_offset(&self, offset: usize) {
        self.list_offset.set(offset);
    }

    /// Whether select mode (mouse capture off) is active.
    pub fn select_mode(&self) -> bool {
        !self.mouse_enabled
    }

    /// The active filter query.
    pub fn filter(&self) -> &str {
        &self.filter
    }
    /// Whether the filter input is currently focused.
    pub fn filter_active(&self) -> bool {
        self.filter_active
    }
    /// The current host's display name.
    pub fn current_host_name(&self) -> &str {
        self.hosts
            .get(self.host_index)
            .map(|(n, _)| n.as_str())
            .unwrap_or("local")
    }
    /// Whether more than one host is configured.
    pub fn multi_host(&self) -> bool {
        self.hosts.len() > 1
    }
    pub fn host_count(&self) -> usize {
        self.hosts.len()
    }
    /// The text-input overlay's prompt and buffer.
    pub fn input_prompt(&self) -> &str {
        &self.input_prompt
    }
    pub fn input_buffer(&self) -> &str {
        &self.input_buffer
    }
    pub fn input_cursor(&self) -> usize {
        self.input_cursor
    }
    /// Total (unfiltered) counts for list titles.
    pub fn total_images(&self) -> usize {
        self.images.len()
    }
    pub fn total_containers(&self) -> usize {
        self.containers.len()
    }
    /// Whether the selected image has a pinned (non-guessed) changelog source.
    pub fn changelog_is_pinned(&self, image: &str) -> bool {
        self.state.changelog_sources.contains_key(image)
    }

    /// Days left on an active deferral for `image`, if any.
    pub fn deferred_days_left(&self, image: &str) -> Option<i64> {
        self.state.deferred.get(image).and_then(|until| {
            let secs = until
                .signed_duration_since(chrono::Utc::now())
                .num_seconds();
            (secs > 0).then(|| secs / 86_400 + 1)
        })
    }

    /// Palette actions whose label fuzzy-matches the query, best first.
    pub fn palette_matches(&self) -> Vec<(&'static str, PaletteAction)> {
        let mut scored: Vec<(i32, (&'static str, PaletteAction))> = PaletteAction::catalog()
            .iter()
            .filter_map(|(label, action)| {
                fuzzy_score(&self.palette_query, label).map(|s| (s, (*label, *action)))
            })
            .collect();
        scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        scored.into_iter().map(|(_, entry)| entry).collect()
    }

    fn run_palette_action(&mut self, action: PaletteAction) {
        match action {
            PaletteAction::Refresh => {
                self.status_message = "Refreshing…".to_string();
                self.spawn_reload();
            }
            PaletteAction::CheckAll => self.check_all_updates(),
            PaletteAction::CancelChecks => self.cancel_update_checks(),
            PaletteAction::OpenPrune => self.overlay = Overlay::Prune,
            PaletteAction::PruneAll => self.overlay = Overlay::Confirm(ConfirmAction::PruneAll),
            PaletteAction::CycleTheme => self.cycle_theme(),
            PaletteAction::GotoImages => self.set_tab(Tab::Images),
            PaletteAction::GotoContainers => self.set_tab(Tab::Containers),
            PaletteAction::GotoSpace => self.set_tab(Tab::Space),
            PaletteAction::ApplySelected => self.apply_selected_update(),
            PaletteAction::ApplyAll => self.apply_all_updates(),
            PaletteAction::LogsSelected => self.open_logs(),
            PaletteAction::ShellSelected => self.open_exec_shell(),
            PaletteAction::ExecSelected => self.prompt_exec_command(),
            PaletteAction::AttachSelected => self.attach_selected(),
            PaletteAction::ComposeCommands => self.open_compose_commands(),
            PaletteAction::RestartSelected => self.restart_selected(),
            PaletteAction::PauseSelected => self.toggle_pause(),
            PaletteAction::KillSelected => self.confirm_kill_selected(),
            PaletteAction::RenameSelected => self.rename_selected(),
            PaletteAction::StartStopSelected => self.toggle_start_stop(),
            PaletteAction::DeferSelected => self.defer_selected(),
            PaletteAction::ChangelogSelected => self.open_changelog(),
            PaletteAction::TagSelectedImage => self.tag_selected_image(),
            PaletteAction::PushSelectedImage => self.push_selected_image(),
            PaletteAction::CopySelectedReference => self.copy_selected_reference(),
            PaletteAction::NextHost => self.open_host_picker(),
            PaletteAction::NotifyTest => self.send_test_notification(),
            PaletteAction::ClearDeferrals => {
                let n = self.state.deferred.len();
                self.state.deferred.clear();
                let _ = self.state.save();
                self.status_message = format!("cleared {n} deferral(s)");
            }
            PaletteAction::ShowMessages => self.open_status_history(),
            PaletteAction::Quit => self.should_quit = true,
        }
    }

    /// Number of rows in the currently active list.
    fn row_count(&self) -> usize {
        match self.tab {
            Tab::Images => self.visible_images().len(),
            Tab::Containers => self.visible_container_rows().len(),
            Tab::Space => 0,
        }
    }

    /// Images matching the active filter, in display order.
    pub fn visible_images(&self) -> Vec<&ImageInfo> {
        let normalized_filter = self.filter.to_lowercase();
        let tokens: Vec<_> = normalized_filter.split_whitespace().collect();
        self.images
            .iter()
            .filter(|image| {
                let searchable = format!(
                    "{} {} {}",
                    image.short_name(),
                    image.display_name(),
                    image.source_short()
                );
                tokens.iter().all(|token| match *token {
                    "is:update" => matches!(
                        self.image_update(image).map(|info| &info.status),
                        Some(UpdateStatus::UpdateAvailable)
                    ),
                    "is:local" => matches!(
                        self.image_update(image).map(|info| &info.status),
                        Some(UpdateStatus::LocalOnly)
                    ),
                    "is:unknown" => matches!(
                        self.image_update(image).map(|info| &info.status),
                        Some(UpdateStatus::ComparisonUnavailable)
                    ),
                    "is:error" => matches!(
                        self.image_update(image).map(|info| &info.status),
                        Some(UpdateStatus::Error(_))
                    ),
                    "is:deferred" => image
                        .primary_reference()
                        .is_some_and(|reference| self.state.is_deferred(&reference)),
                    query if query.starts_with("is:") => false,
                    query => fuzzy_score(query, &searchable).is_some(),
                })
            })
            .collect()
    }

    /// Containers matching the active filter, in display order.
    pub fn visible_containers(&self) -> Vec<&ContainerInfo> {
        let normalized_filter = self.filter.to_lowercase();
        let tokens: Vec<_> = normalized_filter.split_whitespace().collect();
        let mut visible: Vec<_> = self
            .containers
            .iter()
            .filter(|container| {
                let searchable = format!(
                    "{} {} {} {}",
                    container.name,
                    container.image,
                    container.compose_project.as_deref().unwrap_or_default(),
                    container.compose_service.as_deref().unwrap_or_default()
                );
                tokens.iter().all(|token| match *token {
                    "is:running" => container.is_running(),
                    "is:stopped" => !container.is_running() && container.state != "paused",
                    "is:paused" => container.state == "paused",
                    "is:update" => matches!(
                        self.container_update(container).map(|info| &info.status),
                        Some(UpdateStatus::UpdateAvailable)
                    ),
                    "is:compose" => container.compose_project.is_some(),
                    "is:auto" => container.auto_apply,
                    "is:disabled" => !container.updates_enabled,
                    "is:error" => matches!(
                        self.container_update(container).map(|info| &info.status),
                        Some(UpdateStatus::Error(_))
                    ),
                    query if query.starts_with("is:") => false,
                    query => fuzzy_score(query, &searchable).is_some(),
                })
            })
            .collect();
        visible.sort_by(
            |left, right| match (&left.compose_project, &right.compose_project) {
                (Some(left), Some(right)) => left.to_lowercase().cmp(&right.to_lowercase()),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            },
        );
        visible
    }

    pub fn visible_container_rows(&self) -> Vec<ContainerRow<'_>> {
        let containers = self.visible_containers();
        let mut rows = Vec::with_capacity(containers.len());
        let mut index = 0;
        while index < containers.len() {
            let container = containers[index];
            let Some(project) = container.compose_project.as_deref() else {
                rows.push(ContainerRow::Container(container));
                index += 1;
                continue;
            };
            let end = containers[index..]
                .iter()
                .position(|candidate| candidate.compose_project.as_deref() != Some(project))
                .map_or(containers.len(), |offset| index + offset);
            let collapsed = self.collapsed_projects.contains(project);
            rows.push(ContainerRow::Project {
                name: project,
                count: end - index,
                collapsed,
            });
            if !collapsed {
                rows.extend(
                    containers[index..end]
                        .iter()
                        .map(|container| ContainerRow::Container(container)),
                );
            }
            index = end;
        }
        rows
    }

    fn selected_image(&self) -> Option<ImageInfo> {
        self.visible_images()
            .into_iter()
            .nth(self.selected)
            .cloned()
    }

    fn selected_container(&self) -> Option<ContainerInfo> {
        match self.visible_container_rows().get(self.selected) {
            Some(ContainerRow::Container(container)) => Some((*container).clone()),
            _ => None,
        }
    }

    fn selected_project(&self) -> Option<String> {
        match self.visible_container_rows().get(self.selected) {
            Some(ContainerRow::Project { name, .. }) => Some((*name).to_string()),
            _ => None,
        }
    }

    /// The image reference for the current selection, if applicable.
    fn selected_image_ref(&self) -> Option<String> {
        match self.tab {
            Tab::Images => self.selected_image().and_then(|i| i.primary_reference()),
            Tab::Containers => self.selected_container().map(|c| c.image.clone()),
            Tab::Space => None,
        }
    }

    /// The `(local_image, registry_ref)` pair for checking the current selection.
    ///
    /// For containers the local side is the *running* image id so a container still
    /// on an old image is detected even after its tag moved.
    fn selected_check_target(&self) -> Option<(String, String)> {
        match self.tab {
            Tab::Images => {
                let img = self.selected_image()?;
                Some((img.id.clone(), img.primary_reference()?))
            }
            Tab::Containers => {
                let c = self.selected_container()?;
                if !c.updates_enabled {
                    return None;
                }
                Some((c.image_id.clone(), c.image.clone()))
            }
            Tab::Space => None,
        }
    }

    // ── Event handling ─────────────────────────────────────────────────────
    async fn handle_event(&mut self, event: AppEvent) -> Result<()> {
        match event {
            AppEvent::Input(CEvent::Key(key)) => self.handle_key(key).await?,
            AppEvent::Input(CEvent::Mouse(mouse)) => self.handle_mouse(mouse),
            AppEvent::Input(_) => {}
            AppEvent::Tick => {
                self.reload_config_if_changed();
                // Refresh stats for visible running containers on the Containers tab.
                if self.tab == Tab::Containers && self.overlay == Overlay::None {
                    self.spawn_stats_refresh();
                }
                // Flush debounced runtime-state writes.
                if self.state_dirty && self.last_state_save.elapsed() >= Duration::from_secs(2) {
                    let _ = self.state.save();
                    self.state_dirty = false;
                    self.last_state_save = Instant::now();
                }
            }
            AppEvent::UpdateResult(host_generation, key, reference, info) => {
                if host_generation.is_some_and(|generation| generation != self.host_generation) {
                    return Ok(());
                }
                if host_generation.is_some() && info.status == UpdateStatus::UpdateAvailable {
                    let detail = info
                        .transition()
                        .map(|t| format!(": {t}"))
                        .unwrap_or_default();
                    self.status_message = format!("update available: {reference}{detail}");
                }
                // Persist conclusive results (not transient errors) so they
                // survive restarts. Debounced via the tick loop to avoid churn.
                if !matches!(info.status, UpdateStatus::Error(_)) {
                    self.state.update_cache.insert(key.clone(), info.clone());
                    if let Some(host) = update_cache_host(&key) {
                        self.state
                            .last_checks
                            .insert(host.to_string(), chrono::Utc::now());
                    }
                    self.state_dirty = true;
                }
                self.updates.insert(key, info);
            }
            AppEvent::Reloaded(host_generation, reload_generation, data) => {
                if host_generation != self.host_generation
                    || reload_generation != self.reload_generation
                {
                    return Ok(());
                }
                self.images = data.images;
                self.containers = data.containers;
                self.usage = Some(data.usage);
                self.invalidate_stale_updates();
                self.apply_sort();
                self.clamp_selection();
                let checked = self
                    .state
                    .last_check_for(self.host_name())
                    .map(|t| format!(" · checked {}", crate::util::format_relative(t)))
                    .unwrap_or_default();
                self.status_message = format!(
                    "{} images · {} containers{checked}",
                    self.images.len(),
                    self.containers.len()
                );
                if self.pending_startup_check {
                    self.pending_startup_check = false;
                    self.start_full_check();
                }
            }
            AppEvent::RequestReload(host_generation) => {
                if host_generation == self.host_generation {
                    self.spawn_reload();
                }
            }
            AppEvent::Logs(host_generation, request_generation, lines) => {
                if host_generation != self.host_generation
                    || request_generation != self.request_generation
                {
                    return Ok(());
                }
                self.log_lines = lines;
                self.refresh_log_view();
                // usize::MAX means "bottom"; the renderer clamps it to a full last page.
                self.overlay_scroll.set(usize::MAX);
                self.overlay = Overlay::Logs;
                self.status_message = self.overlay_title.clone();
            }
            AppEvent::LogLine(host_generation, request_generation, line) => {
                if host_generation == self.host_generation
                    && request_generation == self.request_generation
                {
                    self.log_lines.push(line);
                    if self.log_lines.len() > 10_000 {
                        let excess = self.log_lines.len() - 10_000;
                        self.log_lines.drain(0..excess);
                    }
                    self.refresh_log_view();
                    self.overlay_scroll.set(usize::MAX);
                }
            }
            AppEvent::LogFollowEnded(host_generation, request_generation, error) => {
                if host_generation == self.host_generation
                    && request_generation == self.request_generation
                {
                    self.log_follow = false;
                    self.log_cancel = None;
                    if let Some(error) = error {
                        self.set_status(format!("log follow ended: {error}"));
                    }
                }
            }
            AppEvent::Changelog(host_generation, request_generation, title, releases) => {
                if host_generation != self.host_generation
                    || request_generation != self.request_generation
                {
                    return Ok(());
                }
                self.overlay_title = title;
                self.overlay_view = self.changelog_lines(&releases);
                self.overlay_scroll.set(0);
                self.overlay = Overlay::Changelog;
            }
            AppEvent::Stats(host_generation, id, stats) => {
                if host_generation == self.host_generation {
                    self.stats.insert(id, stats);
                }
            }
            AppEvent::HostConnected(host_switch_generation, index, client) => {
                if host_switch_generation != self.host_switch_generation {
                    return Ok(());
                }
                if let Some(cancel) = self.operation_cancel.take() {
                    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                self.host_generation = self.host_generation.wrapping_add(1);
                self.apply_generation = self.apply_generation.wrapping_add(1);
                self.client = client;
                self.host_index = index;
                self.stats.clear();
                self.filter.clear();
                self.filter_active = false;
                self.selected = 0;
                self.apply_queue.clear();
                self.abort_update_checks();
                self.apply = None;
                self.prune = None;
                self.pending_startup_check = self.config.check_on_start;
                self.status_message = format!("host: {}", self.hosts[index].0);
                self.spawn_reload();
            }
            AppEvent::HostConnectFailed(host_switch_generation, message) => {
                if host_switch_generation == self.host_switch_generation {
                    self.set_status(message);
                }
            }
            AppEvent::ContainerDetails(host_generation, request_generation, title, pairs) => {
                if host_generation != self.host_generation
                    || request_generation != self.request_generation
                {
                    return Ok(());
                }
                self.overlay_title = title;
                self.overlay_view = self.detail_lines(&pairs);
                self.overlay_scroll.set(0);
                self.overlay = Overlay::ContainerInfo;
                self.status_message = self.overlay_title.clone();
            }
            AppEvent::Apply(apply_generation, progress) => {
                if apply_generation != self.apply_generation {
                    return Ok(());
                }
                let mut finished = false;
                if let Some(a) = self.apply.as_mut() {
                    a.apply(progress);
                    finished = a.finished;
                }
                if finished {
                    self.operation_cancel = None;
                    // Refresh, then continue any queued batch updates.
                    self.spawn_reload();
                    if !self.apply_queue.is_empty() {
                        self.start_next_apply();
                    }
                }
            }
            AppEvent::Prune(operation_generation, event) => {
                if operation_generation != self.apply_generation {
                    return Ok(());
                }
                if let Some(p) = self.prune.as_mut() {
                    match event {
                        PruneEvent::Start(i) => {
                            if let Some(s) = p.steps.get_mut(i) {
                                s.status = StepStatus::Running;
                            }
                        }
                        PruneEvent::Done(i, freed) => {
                            if let Some(s) = p.steps.get_mut(i) {
                                s.status = StepStatus::Done;
                                s.detail = format!("freed {}", crate::util::format_bytes(freed));
                            }
                            p.total_freed += freed;
                        }
                        PruneEvent::Failed(i, err) => {
                            if let Some(s) = p.steps.get_mut(i) {
                                s.status = StepStatus::Failed;
                                s.detail = err;
                            }
                            p.failures += 1;
                        }
                        PruneEvent::Cancelled => {
                            p.finished = true;
                            self.status_message = "prune cancelled".to_string();
                            self.operation_cancel = None;
                        }
                        PruneEvent::Finished => {
                            p.finished = true;
                            self.operation_cancel = None;
                            self.spawn_reload();
                        }
                    }
                }
            }
            AppEvent::Message(msg) => self.set_status(msg),
        }
        Ok(())
    }

    fn reload_config_if_changed(&mut self) {
        let modified = Config::modified_time();
        if modified.is_none() || modified == self.config_modified {
            return;
        }
        self.config_modified = modified;
        match Config::load() {
            Ok(config) => {
                let active_name = self.host_name().to_string();
                let active_endpoint = self.hosts[self.host_index].1.clone();
                let mut hosts = vec![("local".to_string(), None)];
                hosts.extend(
                    config
                        .hosts
                        .iter()
                        .map(|host| (host.name.clone(), Some(host.endpoint.clone()))),
                );
                let active_index = hosts.iter().position(|(name, _)| name == &active_name);
                let next_index = active_index.unwrap_or(0);
                let reconnect = active_index.is_none() || hosts[next_index].1 != active_endpoint;
                self.host_index = next_index;
                self.hosts = hosts;
                self.theme = Theme::by_name(&config.theme);
                self.config = config;
                if reconnect {
                    self.connect_host(next_index);
                } else {
                    self.status_message = "configuration reloaded".to_string();
                }
            }
            Err(error) => {
                self.set_status(format!("config reload failed: {error}"));
            }
        }
    }

    async fn handle_key(&mut self, key: KeyEvent) -> Result<()> {
        if key.kind == KeyEventKind::Release {
            return Ok(());
        }

        // Ctrl+C always quits, even from text entry or an overlay.
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.should_quit = true;
            return Ok(());
        }

        // An open overlay owns the keyboard — even if a list filter is still active
        // underneath it (e.g. an async event opened logs while typing a filter).
        if self.overlay != Overlay::None {
            self.handle_overlay_key(key).await?;
            return Ok(());
        }

        // Filter input mode captures typing until Enter/Esc.
        if self.filter_active {
            match key.code {
                KeyCode::Esc => {
                    self.filter.clear();
                    self.filter_active = false;
                    self.selected = 0;
                }
                KeyCode::Enter => self.filter_active = false,
                KeyCode::Backspace => {
                    self.filter.pop();
                    self.selected = 0;
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.filter.push(c);
                    self.selected = 0;
                }
                _ => {}
            }
            return Ok(());
        }

        // Select mode toggle. Only from the base view, where 'y' isn't text input
        // or a menu key. (Overlay case already returned above.)
        if key.code == KeyCode::Char('y') && key.modifiers.is_empty() {
            self.toggle_mouse_capture();
            return Ok(());
        }

        match (key.code, key.modifiers) {
            (KeyCode::Char('q'), _) | (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                self.should_quit = true;
            }
            (KeyCode::Tab, _) | (KeyCode::Char('l'), KeyModifiers::CONTROL) => {
                self.set_tab(self.tab.next());
            }
            (KeyCode::BackTab, _) => {
                self.set_tab(self.tab.prev());
            }
            (KeyCode::Char('1'), _) => self.set_tab(Tab::Images),
            (KeyCode::Char('2'), _) => self.set_tab(Tab::Containers),
            (KeyCode::Char('3'), _) => self.set_tab(Tab::Space),
            (KeyCode::Down, _) | (KeyCode::Char('j'), _) => self.move_selection(1),
            (KeyCode::Up, _) | (KeyCode::Char('k'), _) => self.move_selection(-1),
            (KeyCode::PageDown, _) => self.move_selection_clamped(10),
            (KeyCode::PageUp, _) => self.move_selection_clamped(-10),
            (KeyCode::Home, _) | (KeyCode::Char('g'), _) => self.selected = 0,
            (KeyCode::End, _) | (KeyCode::Char('G'), _) => {
                self.selected = self.row_count().saturating_sub(1);
            }
            (KeyCode::Char('r'), _) => {
                self.status_message = "Refreshing…".to_string();
                self.spawn_reload();
            }
            (KeyCode::Char('u'), _) => self.check_selected_update(),
            (KeyCode::Char('U'), _) => self.check_all_updates(),
            (KeyCode::Char('c'), _) => self.cancel_update_checks(),
            (KeyCode::Enter, _) => self.open_details(),
            (KeyCode::Char('a'), _) => match self.tab {
                Tab::Images => self.pull_selected_image(),
                _ => self.apply_selected_update(),
            },
            (KeyCode::Char('A'), _) => self.apply_all_updates(),
            (KeyCode::Char('i'), _) => self.open_container_info(),
            (KeyCode::Char('h'), _) => self.open_host_picker(),
            (KeyCode::Char('/'), _) if self.tab != Tab::Space => {
                self.filter_active = true;
                self.selected = 0;
            }
            (KeyCode::Char('L'), _) => self.open_logs(),
            (KeyCode::Char('w'), _) => self.open_changelog(),
            (KeyCode::Char('s'), _) => self.toggle_start_stop(),
            (KeyCode::Char('R'), _) => self.restart_selected(),
            (KeyCode::Char('P'), _) => self.toggle_pause(),
            (KeyCode::Char('E'), _) => self.open_exec_shell(),
            (KeyCode::Char('e'), _) => self.prompt_exec_command(),
            (KeyCode::Char('B'), _) => self.attach_selected(),
            (KeyCode::Char('M'), _) => self.open_compose_commands(),
            (KeyCode::Char('t'), _) => self.tag_selected_image(),
            (KeyCode::Char('v'), _) => self.push_selected_image(),
            (KeyCode::Char('C'), _) => self.copy_selected_reference(),
            (KeyCode::Char('K'), _) => self.confirm_kill_selected(),
            (KeyCode::Char('N'), _) => self.rename_selected(),
            (KeyCode::Char('x'), _) => self.confirm_remove_selected(),
            (KeyCode::Char('d'), _) => self.defer_selected(),
            (KeyCode::Char('p'), KeyModifiers::CONTROL) => {
                self.palette_query.clear();
                self.palette_index = 0;
                self.overlay = Overlay::Palette;
            }
            (KeyCode::Char('p'), _) => self.overlay = Overlay::Prune,
            (KeyCode::Char('T'), _) => self.cycle_theme(),
            (KeyCode::Char('o'), _) => self.cycle_sort(),
            (KeyCode::Char('O'), _) => self.toggle_sort_dir(),
            (KeyCode::Char('?'), _) => {
                self.overlay_scroll.set(0);
                self.overlay = Overlay::Help;
            }
            (KeyCode::Char(':'), _) => {
                self.palette_query.clear();
                self.palette_index = 0;
                self.overlay = Overlay::Palette;
            }
            _ => {}
        }
        Ok(())
    }

    async fn handle_overlay_key(&mut self, key: KeyEvent) -> Result<()> {
        match &self.overlay {
            Overlay::Confirm(action) => {
                // Destructive actions require an explicit 'y'; Enter/Esc cancel so a
                // stray double-Enter can't delete anything.
                let destructive = action.is_destructive();
                match key.code {
                    KeyCode::Char('y') => {
                        let action = action.clone();
                        self.overlay = Overlay::None;
                        self.run_confirmed(action);
                    }
                    KeyCode::Enter if !destructive => {
                        let action = action.clone();
                        self.overlay = Overlay::None;
                        self.run_confirmed(action);
                    }
                    KeyCode::Char('n') | KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => {
                        self.overlay = Overlay::None;
                    }
                    _ => {}
                }
            }
            Overlay::Prune => match key.code {
                KeyCode::Char('i') => {
                    self.overlay = Overlay::Confirm(ConfirmAction::PruneImages(false))
                }
                KeyCode::Char('I') => {
                    self.overlay = Overlay::Confirm(ConfirmAction::PruneImages(true))
                }
                KeyCode::Char('c') => {
                    self.overlay = Overlay::Confirm(ConfirmAction::PruneContainers)
                }
                KeyCode::Char('v') => self.overlay = Overlay::Confirm(ConfirmAction::PruneVolumes),
                KeyCode::Char('b') => {
                    self.overlay = Overlay::Confirm(ConfirmAction::PruneBuildCache)
                }
                KeyCode::Char('a') => self.overlay = Overlay::Confirm(ConfirmAction::PruneAll),
                KeyCode::Esc | KeyCode::Char('q') => self.overlay = Overlay::None,
                _ => {}
            },
            Overlay::HostPicker => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => self.overlay = Overlay::None,
                KeyCode::Down | KeyCode::Char('j') if !self.hosts.is_empty() => {
                    self.host_picker_index = (self.host_picker_index + 1).min(self.hosts.len() - 1);
                    self.refresh_host_picker_view();
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.host_picker_index = self.host_picker_index.saturating_sub(1);
                    self.refresh_host_picker_view();
                }
                KeyCode::Enter => {
                    let index = self.host_picker_index;
                    self.overlay = Overlay::None;
                    self.connect_host(index);
                }
                _ => {}
            },
            Overlay::Logs => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    self.stop_log_follow();
                    self.overlay = Overlay::None;
                    self.overlay_view.clear();
                }
                KeyCode::Char('f') => self.toggle_log_follow(),
                KeyCode::Char('t') => self.toggle_log_timestamps(),
                KeyCode::Char('/') => self.begin_log_search(),
                KeyCode::Down | KeyCode::Char('j') => {
                    self.set_overlay_scroll(self.overlay_scroll.get().saturating_add(1));
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.set_overlay_scroll(self.overlay_scroll.get().saturating_sub(1));
                }
                KeyCode::PageDown => {
                    self.set_overlay_scroll(self.overlay_scroll.get().saturating_add(10));
                }
                KeyCode::PageUp => {
                    self.set_overlay_scroll(self.overlay_scroll.get().saturating_sub(10));
                }
                KeyCode::Home | KeyCode::Char('g') => self.set_overlay_scroll(0),
                KeyCode::End | KeyCode::Char('G') => self.set_overlay_scroll(usize::MAX),
                _ => {}
            },
            Overlay::Changelog | Overlay::Help | Overlay::ContainerInfo => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    self.overlay = Overlay::None;
                    self.overlay_view.clear();
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.set_overlay_scroll(self.overlay_scroll.get().saturating_add(1));
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.set_overlay_scroll(self.overlay_scroll.get().saturating_sub(1));
                }
                KeyCode::PageDown => {
                    self.set_overlay_scroll(self.overlay_scroll.get().saturating_add(10));
                }
                KeyCode::PageUp => {
                    self.set_overlay_scroll(self.overlay_scroll.get().saturating_sub(10));
                }
                KeyCode::Home | KeyCode::Char('g') => self.set_overlay_scroll(0),
                KeyCode::End | KeyCode::Char('G') => self.set_overlay_scroll(usize::MAX),
                _ => {}
            },
            Overlay::UpdateDetails => match key.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => {
                    self.overlay = Overlay::None;
                }
                KeyCode::Char('w') => {
                    self.overlay = Overlay::None;
                    self.open_changelog();
                }
                KeyCode::Char('u') => {
                    self.overlay = Overlay::None;
                    self.check_selected_update();
                }
                KeyCode::Char('e') => self.edit_changelog_source(),
                _ => {}
            },
            Overlay::Input => match key.code {
                KeyCode::Esc => self.cancel_input(),
                KeyCode::Enter => self.commit_input(),
                KeyCode::Left => self.input_cursor = self.input_cursor.saturating_sub(1),
                KeyCode::Right => {
                    self.input_cursor =
                        (self.input_cursor + 1).min(self.input_buffer.chars().count());
                }
                KeyCode::Home => self.input_cursor = 0,
                KeyCode::End => self.input_cursor = self.input_buffer.chars().count(),
                KeyCode::Backspace => self.input_backspace(),
                KeyCode::Delete => self.input_delete(),
                KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.input_delete_word()
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    let byte = char_byte_index(&self.input_buffer, self.input_cursor);
                    self.input_buffer.insert(byte, c);
                    self.input_cursor += 1;
                }
                _ => {}
            },
            Overlay::ApplyProgress => {
                let finished = self.apply.as_ref().map(|a| a.finished).unwrap_or(true);
                if matches!(key.code, KeyCode::Esc | KeyCode::Char('c')) && !finished {
                    if let Some(cancel) = &self.operation_cancel {
                        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                        self.apply_queue.clear();
                        self.status_message = "cancellation requested…".to_string();
                    }
                } else if matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) && finished {
                    self.overlay = Overlay::None;
                }
            }
            Overlay::PruneProgress => {
                let finished = self.prune.as_ref().map(|p| p.finished).unwrap_or(true);
                if matches!(key.code, KeyCode::Esc | KeyCode::Char('c')) && !finished {
                    if let Some(cancel) = &self.operation_cancel {
                        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                        self.status_message = "prune cancellation requested…".to_string();
                    }
                } else if matches!(key.code, KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter)
                    && finished
                {
                    self.overlay = Overlay::None;
                }
            }
            Overlay::Palette => match key.code {
                KeyCode::Esc => self.overlay = Overlay::None,
                KeyCode::Enter => {
                    let matches = self.palette_matches();
                    if let Some((_, action)) = matches.get(self.palette_index).copied() {
                        self.overlay = Overlay::None;
                        self.run_palette_action(action);
                    }
                }
                KeyCode::Backspace => {
                    self.palette_query.pop();
                    self.palette_index = 0;
                }
                KeyCode::Down => {
                    let len = self.palette_matches().len();
                    if len > 0 {
                        self.palette_index = (self.palette_index + 1) % len;
                    }
                }
                KeyCode::Up => {
                    let len = self.palette_matches().len();
                    if len > 0 {
                        self.palette_index = (self.palette_index + len - 1) % len;
                    }
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.palette_query.push(c);
                    self.palette_index = 0;
                }
                _ => {}
            },
            Overlay::None => {}
        }
        Ok(())
    }

    // ── Mouse ──────────────────────────────────────────────────────────────
    fn handle_mouse(&mut self, mouse: MouseEvent) {
        if !self.mouse_enabled {
            return;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left) => {
                let hit = self
                    .regions
                    .iter()
                    .rev()
                    .find(|r| r.contains(mouse.column, mouse.row))
                    .map(|r| r.target);
                match hit {
                    Some(ClickTarget::Tab(tab)) => self.set_tab(tab),
                    Some(ClickTarget::Row(i)) => self.click_row(i),
                    Some(ClickTarget::Host(i)) => {
                        self.overlay = Overlay::None;
                        self.connect_host(i);
                    }
                    Some(ClickTarget::ListScroll(i)) => {
                        self.selected = i.min(self.row_count().saturating_sub(1));
                    }
                    Some(ClickTarget::OverlayScroll(i)) => self.set_overlay_scroll(i),
                    Some(ClickTarget::Action(a)) => self.run_ui_action(a),
                    Some(ClickTarget::Header(key)) => self.sort_by(key),
                    Some(ClickTarget::Inert) => {}
                    None => {
                        // A click outside every hit region dismisses a dismissable
                        // overlay (confirmations and in-flight updates must not be
                        // dismissed by a stray click).
                        let apply_running = matches!(self.overlay, Overlay::ApplyProgress)
                            && self.apply.as_ref().map(|a| !a.finished).unwrap_or(false);
                        let prune_running = matches!(self.overlay, Overlay::PruneProgress)
                            && self.prune.as_ref().map(|p| !p.finished).unwrap_or(false);
                        if self.overlay == Overlay::Input {
                            self.cancel_input();
                        } else if self.overlay != Overlay::None
                            && !matches!(self.overlay, Overlay::Confirm(_))
                            && !apply_running
                            && !prune_running
                        {
                            self.close_overlay();
                        }
                    }
                }
            }
            MouseEventKind::ScrollDown => {
                if self.overlay == Overlay::HostPicker && !self.hosts.is_empty() {
                    self.host_picker_index = (self.host_picker_index + 1).min(self.hosts.len() - 1);
                    self.refresh_host_picker_view();
                } else if self.overlay == Overlay::Palette {
                    let len = self.palette_matches().len();
                    if len > 0 {
                        self.palette_index = (self.palette_index + 1).min(len - 1);
                    }
                } else if self.overlay_is_scrollable() {
                    self.set_overlay_scroll(self.overlay_scroll.get().saturating_add(1));
                } else if self.overlay == Overlay::None {
                    self.move_selection_clamped(1);
                }
            }
            MouseEventKind::ScrollUp => {
                if self.overlay == Overlay::HostPicker {
                    self.host_picker_index = self.host_picker_index.saturating_sub(1);
                    self.refresh_host_picker_view();
                } else if self.overlay == Overlay::Palette {
                    self.palette_index = self.palette_index.saturating_sub(1);
                } else if self.overlay_is_scrollable() {
                    self.set_overlay_scroll(self.overlay_scroll.get().saturating_sub(1));
                } else if self.overlay == Overlay::None {
                    self.move_selection_clamped(-1);
                }
            }
            _ => {}
        }
    }

    fn overlay_is_scrollable(&self) -> bool {
        matches!(
            self.overlay,
            Overlay::Logs
                | Overlay::Changelog
                | Overlay::Help
                | Overlay::ContainerInfo
                | Overlay::HostPicker
        )
    }

    /// Clicking a row selects it; clicking the already-selected row opens details.
    fn click_row(&mut self, i: usize) {
        if self.tab == Tab::Space {
            return;
        }
        if self.selected == i {
            self.open_details();
        } else {
            self.selected = i;
        }
    }

    /// Run a UI action originating from a key binding or a mouse click.
    fn run_ui_action(&mut self, action: UiAction) {
        match action {
            UiAction::Refresh => {
                self.status_message = "Refreshing…".to_string();
                self.spawn_reload();
            }
            UiAction::CheckSelected => self.check_selected_update(),
            UiAction::CheckAll => self.check_all_updates(),
            UiAction::Details => self.open_details(),
            UiAction::Apply => self.apply_selected_update(),
            UiAction::ApplyAll => self.apply_all_updates(),
            UiAction::Pull => self.pull_selected_image(),
            UiAction::Info => self.open_container_info(),
            UiAction::Filter => {
                if self.tab != Tab::Space {
                    self.filter_active = true;
                    self.selected = 0;
                }
            }
            UiAction::ClearFilter => {
                self.filter.clear();
                self.filter_active = false;
                self.selected = 0;
            }
            UiAction::DismissStatus => {
                self.sticky_error = None;
                if status_severity(&self.status_message) == StatusSeverity::Error {
                    self.status_message = "status message dismissed".to_string();
                }
            }
            UiAction::NextHost => self.open_host_picker(),
            UiAction::StartStop => self.toggle_start_stop(),
            UiAction::Restart => self.restart_selected(),
            UiAction::Pause => self.toggle_pause(),
            UiAction::Kill => self.confirm_kill_selected(),
            UiAction::Rename => self.rename_selected(),
            UiAction::Logs => self.open_logs(),
            UiAction::Changelog => self.open_changelog(),
            UiAction::Remove => self.confirm_remove_selected(),
            UiAction::Defer => self.defer_selected(),
            UiAction::OpenPrune => self.overlay = Overlay::Prune,
            UiAction::CycleTheme => self.cycle_theme(),
            UiAction::CycleSort => self.cycle_sort(),
            UiAction::ToggleMouse => self.toggle_mouse_capture(),
            UiAction::Help => {
                self.overlay_scroll.set(0);
                self.overlay = Overlay::Help;
            }
            UiAction::OpenPalette => {
                self.palette_query.clear();
                self.palette_index = 0;
                self.overlay = Overlay::Palette;
            }
            UiAction::Quit => self.should_quit = true,
            UiAction::PruneImages(all) => {
                self.overlay = Overlay::Confirm(ConfirmAction::PruneImages(all))
            }
            UiAction::PruneContainers => {
                self.overlay = Overlay::Confirm(ConfirmAction::PruneContainers)
            }
            UiAction::PruneVolumes => self.overlay = Overlay::Confirm(ConfirmAction::PruneVolumes),
            UiAction::PruneBuildCache => {
                self.overlay = Overlay::Confirm(ConfirmAction::PruneBuildCache)
            }
            UiAction::PruneAll => self.overlay = Overlay::Confirm(ConfirmAction::PruneAll),
            UiAction::ConfirmYes => {
                if let Overlay::Confirm(action) = self.overlay.clone() {
                    self.overlay = Overlay::None;
                    self.run_confirmed(action);
                }
            }
            UiAction::ConfirmNo => self.overlay = Overlay::None,
            UiAction::CloseOverlay => self.close_overlay(),
            UiAction::CancelOperation => self.cancel_operation(),
            UiAction::CommitInput => self.commit_input(),
            UiAction::CancelInput => self.cancel_input(),
            UiAction::EditChangelogSource => self.edit_changelog_source(),
            UiAction::ToggleLogFollow => self.toggle_log_follow(),
            UiAction::ToggleLogTimestamps => self.toggle_log_timestamps(),
            UiAction::SearchLogs => self.begin_log_search(),
            UiAction::PaletteItem(i) => {
                if let Some((_, act)) = self.palette_matches().get(i).copied() {
                    self.overlay = Overlay::None;
                    self.run_palette_action(act);
                }
            }
        }
    }

    // ── Actions ────────────────────────────────────────────────────────────
    fn set_tab(&mut self, tab: Tab) {
        // Remember the current tab's selection, then restore the target's.
        match self.tab {
            Tab::Images => self.sel_images = self.selected,
            Tab::Containers => self.sel_containers = self.selected,
            Tab::Space => {}
        }
        self.tab = tab;
        self.selected = match tab {
            Tab::Images => self.sel_images,
            Tab::Containers => self.sel_containers,
            Tab::Space => 0,
        };
        self.clamp_selection();
    }

    fn set_status(&mut self, message: String) {
        let severity = status_severity(&message);
        if severity == StatusSeverity::Error {
            self.sticky_error = Some(message.clone());
        }
        self.status_history.push((severity, message.clone()));
        if self.status_history.len() > 100 {
            self.status_history.remove(0);
        }
        self.status_message = message;
    }

    fn open_status_history(&mut self) {
        self.overlay_title = "Activity".to_string();
        self.overlay_view = if self.status_history.is_empty() {
            vec![Line::from("No activity messages yet.")]
        } else {
            self.status_history
                .iter()
                .rev()
                .map(|(severity, message)| {
                    let label = match severity {
                        StatusSeverity::Info => "INFO",
                        StatusSeverity::Success => "OK",
                        StatusSeverity::Warning => "WARN",
                        StatusSeverity::Error => "ERROR",
                    };
                    Line::from(format!("{label:<5} {message}"))
                })
                .collect()
        };
        self.overlay_scroll.set(0);
        self.overlay = Overlay::ContainerInfo;
    }

    /// Open the update-details overlay for the selection, if there is one.
    fn open_details(&mut self) {
        if let Some(project) = self.selected_project() {
            if !self.collapsed_projects.remove(&project) {
                self.collapsed_projects.insert(project);
            }
            self.clamp_selection();
            return;
        }
        if self.tab != Tab::Space && self.selected_image_ref().is_some() {
            self.overlay = Overlay::UpdateDetails;
        }
    }

    fn move_selection(&mut self, delta: i32) {
        let count = self.row_count();
        if count == 0 {
            return;
        }
        let cur = self.selected as i32;
        let next = (cur + delta).rem_euclid(count as i32);
        self.selected = next as usize;
    }

    fn move_selection_clamped(&mut self, delta: i32) {
        let last = self.row_count().saturating_sub(1) as i32;
        self.selected = (self.selected as i32 + delta).clamp(0, last) as usize;
    }

    fn cancel_operation(&mut self) {
        let running = self.apply.as_ref().is_some_and(|state| !state.finished)
            || self.prune.as_ref().is_some_and(|state| !state.finished);
        if running {
            if let Some(cancel) = &self.operation_cancel {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                self.apply_queue.clear();
                self.status_message = "cancellation requested…".to_string();
            }
        } else {
            self.overlay = Overlay::None;
        }
    }

    fn cancel_input(&mut self) {
        let was_log_search = self.input_purpose == Some(InputPurpose::LogSearch);
        let was_changelog_source =
            matches!(self.input_purpose, Some(InputPurpose::ChangelogSource(_)));
        self.input_purpose = None;
        self.overlay = if was_log_search {
            Overlay::Logs
        } else if was_changelog_source {
            Overlay::UpdateDetails
        } else {
            Overlay::None
        };
    }

    fn close_overlay(&mut self) {
        if self.overlay == Overlay::Logs {
            self.stop_log_follow();
        }
        self.overlay = Overlay::None;
        self.overlay_view.clear();
    }

    fn begin_log_search(&mut self) {
        self.input_buffer = self.log_query.clone();
        self.input_cursor = self.input_buffer.chars().count();
        self.input_prompt = "Search logs".to_string();
        self.input_purpose = Some(InputPurpose::LogSearch);
        self.overlay = Overlay::Input;
    }

    fn input_backspace(&mut self) {
        if self.input_cursor == 0 {
            return;
        }
        let start = char_byte_index(&self.input_buffer, self.input_cursor - 1);
        let end = char_byte_index(&self.input_buffer, self.input_cursor);
        self.input_buffer.replace_range(start..end, "");
        self.input_cursor -= 1;
    }

    fn input_delete(&mut self) {
        if self.input_cursor >= self.input_buffer.chars().count() {
            return;
        }
        let start = char_byte_index(&self.input_buffer, self.input_cursor);
        let end = char_byte_index(&self.input_buffer, self.input_cursor + 1);
        self.input_buffer.replace_range(start..end, "");
    }

    fn input_delete_word(&mut self) {
        while self.input_cursor > 0
            && self
                .input_buffer
                .chars()
                .nth(self.input_cursor - 1)
                .is_some_and(char::is_whitespace)
        {
            self.input_backspace();
        }
        while self.input_cursor > 0
            && self
                .input_buffer
                .chars()
                .nth(self.input_cursor - 1)
                .is_some_and(|character| !character.is_whitespace())
        {
            self.input_backspace();
        }
    }

    fn clamp_selection(&mut self) {
        let count = self.row_count();
        if count == 0 {
            self.selected = 0;
        } else if self.selected >= count {
            self.selected = count - 1;
        }
    }

    // ── Sorting ──────────────────────────────────────────────────────────────
    /// The sort column and direction for a given tab.
    fn sort_state(&self, tab: Tab) -> (SortKey, bool) {
        match tab {
            Tab::Images => self.sort_images,
            Tab::Containers => self.sort_containers,
            Tab::Space => (SortKey::Name, false),
        }
    }

    /// Cycle the sort column forward through the current tab's columns.
    fn cycle_sort(&mut self) {
        let cols = SortKey::columns(self.tab);
        if cols.is_empty() {
            return;
        }
        let (cur, _) = self.sort_state(self.tab);
        let idx = cols.iter().position(|(_, k)| *k == cur).unwrap_or(0);
        let next = cols[(idx + 1) % cols.len()].1;
        self.set_sort(next, false);
    }

    /// Toggle ascending/descending for the current tab's sort column.
    fn toggle_sort_dir(&mut self) {
        let (key, desc) = self.sort_state(self.tab);
        self.set_sort(key, !desc);
    }

    /// Sort by a specific column. Clicking the active column flips its direction.
    fn sort_by(&mut self, key: SortKey) {
        let (cur, desc) = self.sort_state(self.tab);
        let desc = if cur == key { !desc } else { false };
        self.set_sort(key, desc);
    }

    /// Set the sort state for the current tab and re-sort the list.
    fn set_sort(&mut self, key: SortKey, desc: bool) {
        match self.tab {
            Tab::Images => self.sort_images = (key, desc),
            Tab::Containers => self.sort_containers = (key, desc),
            Tab::Space => return,
        }
        self.apply_sort();
        self.clamp_selection();
        let arrow = if desc { "↓" } else { "↑" };
        self.status_message = format!("sorted by {} {arrow}", key.label());
    }

    /// Re-sort both lists in place, keeping the current selection on the same item.
    fn apply_sort(&mut self) {
        let keep = self.selected_id();
        let host = self.host_name().to_string();

        let (ikey, idesc) = self.sort_images;
        let updates = std::mem::take(&mut self.updates);
        let mut images = std::mem::take(&mut self.images);
        images.sort_by(|a, b| {
            let ord = match ikey {
                SortKey::Name => a
                    .short_name()
                    .to_lowercase()
                    .cmp(&b.short_name().to_lowercase()),
                SortKey::Version => opt_cmp(&a.version, &b.version),
                SortKey::Date => a.created.cmp(&b.created),
                SortKey::Source => a.source_short().cmp(&b.source_short()),
                SortKey::Size => a.size.cmp(&b.size),
                SortKey::Update => {
                    let ra = a
                        .primary_reference()
                        .and_then(|r| updates.get(&update_cache_key(&host, &r, &a.id)));
                    let rb = b
                        .primary_reference()
                        .and_then(|r| updates.get(&update_cache_key(&host, &r, &b.id)));
                    update_rank(ra).cmp(&update_rank(rb))
                }
                _ => a
                    .short_name()
                    .to_lowercase()
                    .cmp(&b.short_name().to_lowercase()),
            };
            if idesc {
                ord.reverse()
            } else {
                ord
            }
        });
        self.images = images;

        let (ckey, cdesc) = self.sort_containers;
        let stats = std::mem::take(&mut self.stats);
        let mut containers = std::mem::take(&mut self.containers);
        containers.sort_by(|a, b| {
            let ord = match ckey {
                SortKey::Name => a
                    .display_name()
                    .to_lowercase()
                    .cmp(&b.display_name().to_lowercase()),
                SortKey::Image => a.image.to_lowercase().cmp(&b.image.to_lowercase()),
                SortKey::State => a.state.cmp(&b.state),
                SortKey::Cpu => {
                    let ca = stats.get(&a.id).map(|s| s.cpu_percent).unwrap_or(-1.0);
                    let cb = stats.get(&b.id).map(|s| s.cpu_percent).unwrap_or(-1.0);
                    ca.partial_cmp(&cb).unwrap_or(std::cmp::Ordering::Equal)
                }
                SortKey::Mem => {
                    let ma = stats.get(&a.id).map(|s| s.mem_usage).unwrap_or(-1);
                    let mb = stats.get(&b.id).map(|s| s.mem_usage).unwrap_or(-1);
                    ma.cmp(&mb)
                }
                SortKey::Update => {
                    let ra = updates.get(&update_cache_key(&host, &a.image, &a.image_id));
                    let rb = updates.get(&update_cache_key(&host, &b.image, &b.image_id));
                    update_rank(ra).cmp(&update_rank(rb))
                }
                _ => a
                    .display_name()
                    .to_lowercase()
                    .cmp(&b.display_name().to_lowercase()),
            };
            if cdesc {
                ord.reverse()
            } else {
                ord
            }
        });
        self.containers = containers;

        self.updates = updates;
        self.stats = stats;

        // Restore the selection onto the same item after reordering.
        if let Some(id) = keep {
            let pos = match self.tab {
                Tab::Images => self.visible_images().iter().position(|i| i.id == id),
                Tab::Containers => self.visible_container_rows().iter().position(
                    |row| matches!(row, ContainerRow::Container(container) if container.id == id),
                ),
                Tab::Space => None,
            };
            self.selected = pos.unwrap_or(0);
        }
    }

    /// Identity of the currently selected item (for preserving selection across sorts).
    fn selected_id(&self) -> Option<String> {
        match self.tab {
            Tab::Images => self.selected_image().map(|i| i.id.clone()),
            Tab::Containers => self.selected_container().map(|c| c.id.clone()),
            Tab::Space => None,
        }
    }

    fn cycle_theme(&mut self) {
        let next = Theme::next(self.theme.name);
        self.theme = Theme::by_name(next);
        self.config.theme = next.to_string();
        let message = match self.config.save() {
            Ok(()) => format!("theme: {next}"),
            Err(error) => format!("theme changed, but config save failed: {error}"),
        };
        self.set_status(message);
    }

    /// Toggle mouse capture. With capture off, the terminal handles the mouse so
    /// you can drag-select and copy the screen (e.g. to grab an error for a report).
    fn toggle_mouse_capture(&mut self) {
        self.mouse_enabled = !self.mouse_enabled;
        let mut out = io::stdout();
        if self.mouse_enabled {
            let _ = execute!(out, EnableMouseCapture);
            self.status_message = "mouse mode on — clicks control the UI".to_string();
        } else {
            let _ = execute!(out, DisableMouseCapture);
            self.status_message =
                "SELECT MODE — drag to select/copy · press y to re-enable clicks".to_string();
        }
    }

    fn spawn_reload(&mut self) {
        self.reload_generation = self.reload_generation.wrapping_add(1);
        let reload_generation = self.reload_generation;
        let host_generation = self.host_generation;
        let client = self.client.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            reload_into(&client, &tx, host_generation, reload_generation).await;
        });
    }

    fn spawn_stats_refresh(&self) {
        // Sample stats for every running container in a single task (one tick =
        // one spawn, not one-per-container) so large hosts don't flood the runtime.
        let ids: Vec<String> = self
            .containers
            .iter()
            .filter(|c| c.is_running())
            .map(|c| c.id.clone())
            .collect();
        if ids.is_empty() {
            return;
        }
        let client = self.client.clone();
        let tx = self.tx.clone();
        let host_generation = self.host_generation;
        tokio::spawn(async move {
            for id in ids {
                if let Ok(stats) = client.stats_once(&id).await {
                    let _ = tx.send(AppEvent::Stats(host_generation, id, stats));
                }
            }
        });
    }

    fn check_selected_update(&mut self) {
        if let Some(project) = self.selected_project() {
            let targets: Vec<(String, String)> = self
                .visible_containers()
                .into_iter()
                .filter(|container| {
                    container.compose_project.as_deref() == Some(project.as_str())
                        && container.updates_enabled
                })
                .map(|container| (container.image_id.clone(), container.image.clone()))
                .collect();
            self.status_message = format!("checking {} images in {project}…", targets.len());
            for (local, registry) in targets {
                let key = update_cache_key(self.host_name(), &registry, &local);
                self.updates
                    .insert(key, UpdateInfo::from_status(UpdateStatus::Checking));
                self.spawn_update_check(local, registry);
            }
            return;
        }
        if self
            .selected_container()
            .is_some_and(|container| !container.updates_enabled)
        {
            self.status_message = "updates disabled by dockersmith.enable=false".to_string();
            return;
        }
        if let Some((local, registry)) = self.selected_check_target() {
            let key = update_cache_key(self.host_name(), &registry, &local);
            self.updates
                .insert(key, UpdateInfo::from_status(UpdateStatus::Checking));
            self.spawn_update_check(local, registry);
        }
    }

    fn check_all_updates(&mut self) {
        let targets: Vec<(String, String)> = match self.tab {
            Tab::Images => self
                .images
                .iter()
                .filter_map(|i| i.primary_reference().map(|r| (i.id.clone(), r)))
                .collect(),
            Tab::Containers => self
                .containers
                .iter()
                .filter(|container| container.updates_enabled)
                .map(|c| (c.image_id.clone(), c.image.clone()))
                .collect(),
            Tab::Space => return,
        };
        let host = self.host_name().to_string();
        self.state.record_check(&host);
        self.state_dirty = true;
        self.status_message = format!("Checking {} images…", targets.len());
        for (local, registry) in targets {
            if self.state.is_deferred(&registry) {
                continue;
            }
            let key = update_cache_key(self.host_name(), &registry, &local);
            self.updates
                .insert(key, UpdateInfo::from_status(UpdateStatus::Checking));
            self.spawn_update_check(local, registry);
        }
    }

    fn spawn_update_check(&mut self, local: String, registry: String) {
        self.update_tasks.retain(|task| !task.is_finished());
        let client = self.client.clone();
        let tx = self.tx.clone();
        let key = update_cache_key(self.host_name(), &registry, &local);
        let host_generation = self.host_generation;
        let update_limit = self.update_limit.clone();
        let task = tokio::spawn(async move {
            let Ok(_permit) = update_limit.acquire_owned().await else {
                return;
            };
            let info = client.check_update_detailed(&local, &registry).await;
            let _ = tx.send(AppEvent::UpdateResult(
                Some(host_generation),
                key,
                registry,
                info,
            ));
        });
        self.update_tasks.push(task.abort_handle());
    }

    fn abort_update_checks(&mut self) {
        for task in self.update_tasks.drain(..) {
            task.abort();
        }
    }

    fn cancel_update_checks(&mut self) {
        self.update_tasks.retain(|task| !task.is_finished());
        if self.update_tasks.is_empty() {
            self.status_message = "no manual update checks are running".to_string();
        } else {
            self.abort_update_checks();
            let checking: Vec<String> = self
                .updates
                .iter()
                .filter(|(_, info)| info.status == UpdateStatus::Checking)
                .map(|(key, _)| key.clone())
                .collect();
            for key in checking {
                if let Some(cached) = self.state.update_cache.get(&key).cloned() {
                    self.updates.insert(key, cached);
                } else {
                    self.updates.remove(&key);
                }
            }
            self.status_message = "manual update checks cancelled".to_string();
        }
    }

    fn apply_selected_update(&mut self) {
        if self.tab != Tab::Containers {
            self.status_message = "switch to the Containers tab to apply an update".to_string();
            return;
        }
        let Some(c) = self.selected_container() else {
            return;
        };
        self.overlay = Overlay::Confirm(ConfirmAction::ApplyUpdate(c.id.clone(), c.image.clone()));
    }

    /// Queue every container with an available update for a sequential batch apply.
    fn apply_all_updates(&mut self) {
        if self.tab != Tab::Containers {
            self.status_message = "switch to the Containers tab to apply updates".to_string();
            return;
        }
        let queue: Vec<(String, String)> = self
            .visible_containers()
            .into_iter()
            .filter(|c| {
                matches!(
                    self.container_update(c).map(|u| &u.status),
                    Some(UpdateStatus::UpdateAvailable)
                )
            })
            .map(|c| (c.id.clone(), c.image.clone()))
            .collect();
        if queue.is_empty() {
            self.status_message = "no containers have an available update".to_string();
            return;
        }
        self.overlay = Overlay::Confirm(ConfirmAction::ApplyAll(queue));
    }

    /// Start the next queued container update, if any.
    fn start_next_apply(&mut self) {
        if self.apply_queue.is_empty() {
            return;
        }
        let (id, image) = self.apply_queue.remove(0);
        self.apply_generation = self.apply_generation.wrapping_add(1);
        let apply_generation = self.apply_generation;
        let remaining = self.apply_queue.len();
        let title = if remaining > 0 {
            format!("Updating {image} ({remaining} more queued)")
        } else {
            format!("Updating {image}")
        };
        self.apply = Some(ApplyState::new(title));
        self.overlay = Overlay::ApplyProgress;
        let client = self.client.clone();
        let tx = self.tx.clone();
        let health_timeout = std::time::Duration::from_secs(self.config.health_timeout_seconds);
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.operation_cancel = Some(cancel.clone());
        tokio::spawn(async move {
            let _ = client
                .apply_update(&id, &image, health_timeout, &cancel, move |p| {
                    let _ = tx.send(AppEvent::Apply(apply_generation, p));
                })
                .await;
        });
    }

    /// Pull the latest image for the selected images-tab row.
    fn pull_selected_image(&mut self) {
        let Some(img) = self.selected_image() else {
            return;
        };
        let Some(reference) = img.primary_reference() else {
            self.status_message = "image has no pullable reference".to_string();
            return;
        };
        let client = self.client.clone();
        let tx = self.tx.clone();
        self.apply_generation = self.apply_generation.wrapping_add(1);
        let apply_generation = self.apply_generation;
        self.apply = Some(ApplyState::new(format!("Pulling {reference}")));
        self.overlay = Overlay::ApplyProgress;
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.operation_cancel = Some(cancel.clone());
        tokio::spawn(async move {
            let _ = tx.send(AppEvent::Apply(
                apply_generation,
                ApplyProgress::Stage(ApplyStage::Pull, StageState::Start),
            ));
            let progress_tx = tx.clone();
            let result = client
                .pull_image(&reference, &cancel, move |line| {
                    let _ = progress_tx
                        .send(AppEvent::Apply(apply_generation, ApplyProgress::Log(line)));
                })
                .await;
            let stage_state = match result {
                Ok(()) => StageState::Done,
                Err(error) => StageState::Failed(error.to_string()),
            };
            let _ = tx.send(AppEvent::Apply(
                apply_generation,
                ApplyProgress::Stage(ApplyStage::Pull, stage_state.clone()),
            ));
            let _ = tx.send(AppEvent::Apply(
                apply_generation,
                ApplyProgress::Stage(ApplyStage::Done, stage_state),
            ));
        });
    }

    fn tag_selected_image(&mut self) {
        if self.tab != Tab::Images {
            self.status_message = "tag is available on the Images tab".to_string();
            return;
        }
        let Some(image) = self.selected_image() else {
            return;
        };
        self.input_buffer = image.primary_reference().unwrap_or_default();
        self.input_cursor = self.input_buffer.chars().count();
        self.input_prompt = "New image reference".to_string();
        self.input_purpose = Some(InputPurpose::TagImage(image.id.clone()));
        self.overlay = Overlay::Input;
    }

    fn push_selected_image(&mut self) {
        if self.tab != Tab::Images {
            self.status_message = "push is available on the Images tab".to_string();
            return;
        }
        let Some(reference) = self
            .selected_image()
            .and_then(|image| image.primary_reference())
        else {
            self.status_message = "image has no pushable reference".to_string();
            return;
        };
        let client = self.client.clone();
        let tx = self.tx.clone();
        self.apply_generation = self.apply_generation.wrapping_add(1);
        let apply_generation = self.apply_generation;
        self.apply = Some(ApplyState::new(format!("Pushing {reference}")));
        self.overlay = Overlay::ApplyProgress;
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.operation_cancel = Some(cancel.clone());
        tokio::spawn(async move {
            let _ = tx.send(AppEvent::Apply(
                apply_generation,
                ApplyProgress::Stage(ApplyStage::Pull, StageState::Start),
            ));
            let progress_tx = tx.clone();
            let result = client
                .push_image(&reference, &cancel, move |line| {
                    let _ = progress_tx
                        .send(AppEvent::Apply(apply_generation, ApplyProgress::Log(line)));
                })
                .await;
            let state = match result {
                Ok(()) => StageState::Done,
                Err(error) => StageState::Failed(error.to_string()),
            };
            let _ = tx.send(AppEvent::Apply(
                apply_generation,
                ApplyProgress::Stage(ApplyStage::Pull, state.clone()),
            ));
            let _ = tx.send(AppEvent::Apply(
                apply_generation,
                ApplyProgress::Stage(ApplyStage::Done, state),
            ));
        });
    }

    fn copy_selected_reference(&mut self) {
        if self.tab != Tab::Images {
            self.status_message = "copy reference is available on the Images tab".to_string();
            return;
        }
        let Some(reference) = self
            .selected_image()
            .and_then(|image| image.primary_reference())
        else {
            return;
        };
        let encoded = base64::engine::general_purpose::STANDARD.encode(reference.as_bytes());
        print!("\x1b]52;c;{encoded}\x07");
        let _ = io::stdout().flush();
        self.status_message = format!("copied {reference}");
    }

    /// Open the container details (inspect) overlay for the selection.
    fn open_container_info(&mut self) {
        match self.tab {
            Tab::Images => {
                let Some(image) = self.selected_image() else {
                    return;
                };
                self.request_generation = self.request_generation.wrapping_add(1);
                let request_generation = self.request_generation;
                let host_generation = self.host_generation;
                let client = self.client.clone();
                let tx = self.tx.clone();
                let title = format!("image: {}", image.short_name());
                let id = image.id;
                self.status_message = "inspecting image…".to_string();
                tokio::spawn(async move {
                    match client.image_details(&id).await {
                        Ok(pairs) => {
                            let _ = tx.send(AppEvent::ContainerDetails(
                                host_generation,
                                request_generation,
                                title,
                                pairs,
                            ));
                        }
                        Err(error) => {
                            let _ =
                                tx.send(AppEvent::Message(format!("image inspect error: {error}")));
                        }
                    }
                });
            }
            Tab::Containers => {
                let Some(c) = self.selected_container() else {
                    return;
                };
                let client = self.client.clone();
                let tx = self.tx.clone();
                let id = c.id.clone();
                let stats = self.stats.get(&c.id).cloned();
                let title = format!("container: {}", c.name);
                self.request_generation = self.request_generation.wrapping_add(1);
                let request_generation = self.request_generation;
                let host_generation = self.host_generation;
                self.status_message = "inspecting…".to_string();
                tokio::spawn(async move {
                    match client.container_details(&id).await {
                        Ok(mut pairs) => {
                            if let Some(stats) = stats {
                                pairs.push((
                                    "network".to_string(),
                                    format!(
                                        "RX {} / TX {}",
                                        crate::util::format_bytes(stats.network_rx),
                                        crate::util::format_bytes(stats.network_tx)
                                    ),
                                ));
                                pairs.push((
                                    "block I/O".to_string(),
                                    format!(
                                        "read {} / write {}",
                                        crate::util::format_bytes(stats.block_read),
                                        crate::util::format_bytes(stats.block_write)
                                    ),
                                ));
                            }
                            let _ = tx.send(AppEvent::ContainerDetails(
                                host_generation,
                                request_generation,
                                title,
                                pairs,
                            ));
                        }
                        Err(e) => {
                            let _ = tx.send(AppEvent::Message(format!("inspect error: {e}")));
                        }
                    }
                });
            }
            Tab::Space => {
                self.status_message = "select an image or container to inspect".to_string();
            }
        }
    }

    fn open_host_picker(&mut self) {
        self.host_picker_index = self.host_index;
        self.overlay_title = "Docker hosts".to_string();
        self.refresh_host_picker_view();
        self.overlay_scroll.set(0);
        self.overlay = Overlay::HostPicker;
    }

    fn refresh_host_picker_view(&mut self) {
        self.overlay_view = self
            .hosts
            .iter()
            .enumerate()
            .map(|(index, (name, endpoint))| {
                let selected = if index == self.host_picker_index {
                    ">"
                } else {
                    " "
                };
                let active = if index == self.host_index {
                    "active"
                } else {
                    ""
                };
                let checked = self
                    .state
                    .last_check_for(name)
                    .map(crate::util::format_relative)
                    .unwrap_or_else(|| "never checked".to_string());
                Line::from(format!(
                    "{selected} {name:<18} {active:<7} {checked:<14} {}",
                    endpoint.as_deref().unwrap_or("local socket")
                ))
            })
            .collect();
    }

    fn connect_host(&mut self, index: usize) {
        if index >= self.hosts.len() {
            return;
        }
        let (name, endpoint) = self.hosts[index].clone();
        self.host_switch_generation = self.host_switch_generation.wrapping_add(1);
        let host_switch_generation = self.host_switch_generation;
        self.status_message = format!("connecting to {name}…");
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = match endpoint {
                Some(ep) => DockerClient::connect(&ep).await,
                None => DockerClient::connect_local().await,
            };
            match result {
                Ok(client) => {
                    let _ = tx.send(AppEvent::HostConnected(
                        host_switch_generation,
                        index,
                        client,
                    ));
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::HostConnectFailed(
                        host_switch_generation,
                        format!("host connect failed: {e}"),
                    ));
                }
            }
        });
    }

    /// Send a test notification to the configured URL.
    fn send_test_notification(&mut self) {
        let Some(url) = self.config.notify.url.clone() else {
            self.status_message = "no notify URL configured".to_string();
            return;
        };
        let kind = self.config.notify.kind;
        let tx = self.tx.clone();
        self.status_message = "sending test notification…".to_string();
        tokio::spawn(async move {
            let msg = match crate::notify::notify(
                &url,
                kind,
                "DockerSmith test",
                "Notifications are configured correctly.",
            )
            .await
            {
                Ok(_) => "test notification sent".to_string(),
                Err(e) => format!("notify error: {e}"),
            };
            let _ = tx.send(AppEvent::Message(msg));
        });
    }

    /// Open an input box to pin the changelog source for the selected image.
    fn edit_changelog_source(&mut self) {
        let Some(image) = self.selected_image_ref() else {
            return;
        };
        let current = self
            .state
            .changelog_sources
            .get(&image)
            .cloned()
            .or_else(|| registry::resolve_source(&image, None))
            .unwrap_or_default();
        self.input_buffer = current;
        self.input_cursor = self.input_buffer.chars().count();
        self.input_prompt = format!("Changelog owner/repo for {image}");
        self.input_purpose = Some(InputPurpose::ChangelogSource(image));
        self.overlay = Overlay::Input;
    }

    /// Apply the current text-input overlay's value.
    fn commit_input(&mut self) {
        let value = self.input_buffer.trim().to_string();
        match self.input_purpose.take() {
            Some(InputPurpose::ChangelogSource(image)) => {
                if value.is_empty() {
                    self.state.changelog_sources.remove(&image);
                    self.status_message = format!("cleared changelog source for {image}");
                } else {
                    self.state
                        .changelog_sources
                        .insert(image.clone(), value.clone());
                    self.status_message = format!("changelog source for {image} = {value}");
                }
                let _ = self.state.save();
                self.overlay = Overlay::UpdateDetails;
                return;
            }
            Some(InputPurpose::RenameContainer(id)) => {
                if value.is_empty() || value.contains('/') {
                    self.status_message =
                        "container name must be non-empty and contain no `/`".to_string();
                } else {
                    let client = self.client.clone();
                    let tx = self.tx.clone();
                    let host_generation = self.host_generation;
                    tokio::spawn(async move {
                        let message = match client.rename_container(&id, &value).await {
                            Ok(()) => format!("renamed container to {value}"),
                            Err(error) => format!("rename error: {error}"),
                        };
                        let _ = tx.send(AppEvent::Message(message));
                        let _ = tx.send(AppEvent::RequestReload(host_generation));
                    });
                }
            }
            Some(InputPurpose::LogSearch) => {
                self.log_query = value;
                self.refresh_log_view();
                self.overlay_scroll.set(0);
                self.overlay = Overlay::Logs;
                return;
            }
            Some(InputPurpose::TagImage(id)) => {
                if value.is_empty() {
                    self.status_message = "target image reference cannot be empty".to_string();
                } else {
                    let client = self.client.clone();
                    let tx = self.tx.clone();
                    let host_generation = self.host_generation;
                    tokio::spawn(async move {
                        let message = match client.tag_image(&id, &value).await {
                            Ok(()) => format!("tagged image as {value}"),
                            Err(error) => format!("tag error: {error}"),
                        };
                        let _ = tx.send(AppEvent::Message(message));
                        let _ = tx.send(AppEvent::RequestReload(host_generation));
                    });
                }
            }
            Some(InputPurpose::ExecCommand(id)) => {
                if value.is_empty() {
                    self.status_message = "command cannot be empty".to_string();
                } else {
                    self.stop_log_follow();
                    self.terminal_requested = Some(TerminalRequest::Exec { id, command: value });
                }
            }
            None => {}
        }
        self.overlay = Overlay::None;
    }

    /// Run a full update check across all containers (used on startup and on demand).
    fn start_full_check(&mut self) {
        let targets: Vec<(String, String)> = self
            .containers
            .iter()
            .filter(|container| container.updates_enabled)
            .map(|c| (c.image_id.clone(), c.image.clone()))
            .collect();
        if targets.is_empty() {
            return;
        }
        let host = self.host_name().to_string();
        self.state.record_check(&host);
        let _ = self.state.save();
        self.status_message = format!("checking {} container(s)…", targets.len());
        for (local, registry) in targets {
            if self.state.is_deferred(&registry) {
                continue;
            }
            let key = update_cache_key(self.host_name(), &registry, &local);
            self.updates
                .insert(key, UpdateInfo::from_status(UpdateStatus::Checking));
            self.spawn_update_check(local, registry);
        }
    }

    fn open_logs(&mut self) {
        if self.tab != Tab::Containers {
            self.status_message = "logs are available on the Containers tab".to_string();
            return;
        }
        if let Some(c) = self.selected_container() {
            self.stop_log_follow();
            self.overlay_title = format!("logs: {}", c.name);
            self.request_generation = self.request_generation.wrapping_add(1);
            let request_generation = self.request_generation;
            let host_generation = self.host_generation;
            let client = self.client.clone();
            let tx = self.tx.clone();
            let id = c.id.clone();
            let timestamps = self.log_timestamps;
            let tail = self.config.log_tail;
            self.log_container = Some(id.clone());
            self.log_query.clear();
            self.log_lines.clear();
            self.status_message = "loading logs…".to_string();
            tokio::spawn(async move {
                let lines = client
                    .logs(&id, tail, timestamps)
                    .await
                    .unwrap_or_else(|e| vec![format!("error: {e}")]);
                let _ = tx.send(AppEvent::Logs(host_generation, request_generation, lines));
            });
        }
    }

    fn stop_log_follow(&mut self) {
        if let Some(cancel) = self.log_cancel.take() {
            let _ = cancel.send(());
        }
        self.log_follow = false;
    }

    fn toggle_log_follow(&mut self) {
        if self.log_follow {
            self.stop_log_follow();
            self.status_message = "log follow stopped".to_string();
            return;
        }
        let Some(id) = self.log_container.clone() else {
            return;
        };
        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
        self.log_cancel = Some(cancel_tx);
        self.log_follow = true;
        self.status_message = "following logs; f stops, / searches".to_string();
        let client = self.client.clone();
        let tx = self.tx.clone();
        let host_generation = self.host_generation;
        let request_generation = self.request_generation;
        let timestamps = self.log_timestamps;
        tokio::spawn(async move {
            let line_tx = tx.clone();
            let result = client
                .follow_logs(
                    &id,
                    0,
                    timestamps,
                    move |line| {
                        let _ = line_tx.send(AppEvent::LogLine(
                            host_generation,
                            request_generation,
                            line,
                        ));
                    },
                    cancel_rx,
                )
                .await;
            let error = result.err().map(|error| error.to_string());
            let _ = tx.send(AppEvent::LogFollowEnded(
                host_generation,
                request_generation,
                error,
            ));
        });
    }

    fn toggle_log_timestamps(&mut self) {
        let Some(id) = self.log_container.clone() else {
            return;
        };
        self.stop_log_follow();
        self.log_timestamps = !self.log_timestamps;
        self.request_generation = self.request_generation.wrapping_add(1);
        let request_generation = self.request_generation;
        let host_generation = self.host_generation;
        let timestamps = self.log_timestamps;
        let tail = self.config.log_tail;
        let client = self.client.clone();
        let tx = self.tx.clone();
        self.status_message = format!(
            "log timestamps {}",
            if timestamps { "enabled" } else { "disabled" }
        );
        tokio::spawn(async move {
            let lines = client
                .logs(&id, tail, timestamps)
                .await
                .unwrap_or_else(|error| vec![format!("error: {error}")]);
            let _ = tx.send(AppEvent::Logs(host_generation, request_generation, lines));
        });
    }

    fn open_changelog(&mut self) {
        let Some(image) = self.selected_image_ref() else {
            return;
        };
        let pinned = self.state.changelog_sources.get(&image).cloned();
        let Some(repo) = registry::resolve_source(&image, pinned.as_deref()) else {
            self.status_message = format!("no changelog source known for {image}");
            return;
        };
        let token = self.config.github_token.clone();
        self.request_generation = self.request_generation.wrapping_add(1);
        let request_generation = self.request_generation;
        let host_generation = self.host_generation;
        let tx = self.tx.clone();
        let title = format!("changelog: {repo}");
        self.status_message = format!("fetching {repo} releases…");
        tokio::spawn(async move {
            match registry::fetch_releases(&repo, token.as_deref(), 5).await {
                Ok(releases) => {
                    let _ = tx.send(AppEvent::Changelog(
                        host_generation,
                        request_generation,
                        title,
                        releases,
                    ));
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::Message(format!("changelog error: {e}")));
                }
            }
        });
    }

    fn toggle_start_stop(&mut self) {
        if self.tab != Tab::Containers {
            return;
        }
        if let Some(c) = self.selected_container() {
            let client = self.client.clone();
            let tx = self.tx.clone();
            let id = c.id.clone();
            let name = c.name.clone();
            let running = c.is_running();
            let host_generation = self.host_generation;
            self.status_message =
                format!("{} {name}…", if running { "stopping" } else { "starting" });
            tokio::spawn(async move {
                let result = if running {
                    client.stop_container(&id).await
                } else {
                    client.start_container(&id).await
                };
                let msg = match result {
                    Ok(_) => format!("{} {}", if running { "stopped" } else { "started" }, name),
                    Err(e) => format!("error: {e}"),
                };
                let _ = tx.send(AppEvent::Message(msg));
                let _ = tx.send(AppEvent::RequestReload(host_generation));
            });
        }
    }

    fn restart_selected(&mut self) {
        if self.tab != Tab::Containers {
            return;
        }
        if let Some(c) = self.selected_container() {
            let client = self.client.clone();
            let tx = self.tx.clone();
            let id = c.id.clone();
            let name = c.name.clone();
            let host_generation = self.host_generation;
            self.status_message = format!("restarting {name}…");
            tokio::spawn(async move {
                let msg = match client.restart_container(&id).await {
                    Ok(_) => format!("restarted {name}"),
                    Err(e) => format!("error: {e}"),
                };
                let _ = tx.send(AppEvent::Message(msg));
                let _ = tx.send(AppEvent::RequestReload(host_generation));
            });
        }
    }

    fn toggle_pause(&mut self) {
        let Some(container) = self.selected_container() else {
            self.status_message = "pause/resume is available on the Containers tab".to_string();
            return;
        };
        let paused = container.state == "paused";
        let client = self.client.clone();
        let tx = self.tx.clone();
        let host_generation = self.host_generation;
        let id = container.id;
        let name = container.name;
        self.status_message = format!("{} {name}…", if paused { "resuming" } else { "pausing" });
        tokio::spawn(async move {
            let result = if paused {
                client.unpause_container(&id).await
            } else {
                client.pause_container(&id).await
            };
            let message = match result {
                Ok(()) => format!("{} {name}", if paused { "resumed" } else { "paused" }),
                Err(error) => format!("error: {error}"),
            };
            let _ = tx.send(AppEvent::Message(message));
            let _ = tx.send(AppEvent::RequestReload(host_generation));
        });
    }

    fn open_exec_shell(&mut self) {
        if self.tab != Tab::Containers {
            self.status_message = "shell is available on the Containers tab".to_string();
            return;
        }
        let Some(container) = self.selected_container() else {
            return;
        };
        self.stop_log_follow();
        self.terminal_requested = Some(TerminalRequest::Shell(container.id.clone()));
    }

    fn prompt_exec_command(&mut self) {
        if self.tab != Tab::Containers {
            self.status_message = "exec is available on the Containers tab".to_string();
            return;
        }
        let Some(container) = self.selected_container() else {
            return;
        };
        self.input_buffer.clear();
        self.input_cursor = 0;
        self.input_prompt = format!("Command to run in {}", container.name);
        self.input_purpose = Some(InputPurpose::ExecCommand(container.id));
        self.overlay = Overlay::Input;
    }

    fn attach_selected(&mut self) {
        if self.tab != Tab::Containers {
            self.status_message = "attach is available on the Containers tab".to_string();
            return;
        }
        let Some(container) = self.selected_container() else {
            return;
        };
        self.stop_log_follow();
        self.terminal_requested = Some(TerminalRequest::Attach(container.id));
    }

    fn open_compose_commands(&mut self) {
        if self.tab != Tab::Containers {
            self.status_message = "Compose actions are available on the Containers tab".to_string();
            return;
        }
        if let Some(project) = self.selected_project() {
            self.overlay_title = format!("Compose: {project}");
            self.overlay_view = vec![
                Line::from("Run from the Compose project directory:"),
                Line::from(""),
                Line::from(format!("docker compose -p {project} pull")),
                Line::from(format!("docker compose -p {project} up -d")),
                Line::from(""),
                Line::from("These commands update every service in the selected project."),
            ];
            self.overlay_scroll.set(0);
            self.overlay = Overlay::ContainerInfo;
            return;
        }
        let Some(container) = self.selected_container() else {
            self.status_message = "select a Compose project or container".to_string();
            return;
        };
        let (Some(project), Some(service)) =
            (&container.compose_project, &container.compose_service)
        else {
            self.status_message = "selected container is not Compose-managed".to_string();
            return;
        };
        self.overlay_title = format!("Compose: {project}/{service}");
        self.overlay_view = vec![
            Line::from("Run from the Compose project directory:"),
            Line::from(""),
            Line::from(format!("docker compose -p {project} pull {service}")),
            Line::from(format!("docker compose -p {project} up -d {service}")),
            Line::from(""),
            Line::from("These commands preserve the Compose file as the source of truth."),
        ];
        self.overlay_scroll.set(0);
        self.overlay = Overlay::ContainerInfo;
    }

    fn confirm_kill_selected(&mut self) {
        let Some(container) = self.selected_container() else {
            self.status_message = "kill is available on the Containers tab".to_string();
            return;
        };
        self.overlay = Overlay::Confirm(ConfirmAction::KillContainer(container.id, container.name));
    }

    fn rename_selected(&mut self) {
        let Some(container) = self.selected_container() else {
            self.status_message = "rename is available on the Containers tab".to_string();
            return;
        };
        self.input_buffer = container.name.clone();
        self.input_cursor = self.input_buffer.chars().count();
        self.input_prompt = format!("New name for {}", container.name);
        self.input_purpose = Some(InputPurpose::RenameContainer(container.id));
        self.overlay = Overlay::Input;
    }

    fn confirm_remove_selected(&mut self) {
        match self.tab {
            Tab::Containers => {
                if let Some(c) = self.selected_container() {
                    self.overlay = Overlay::Confirm(ConfirmAction::RemoveContainer(
                        c.id.clone(),
                        c.name.clone(),
                    ));
                }
            }
            Tab::Images => {
                if let Some(img) = self.selected_image() {
                    self.overlay = Overlay::Confirm(ConfirmAction::RemoveImage(
                        img.id.clone(),
                        img.short_name(),
                    ));
                }
            }
            Tab::Space => {}
        }
    }

    fn defer_selected(&mut self) {
        if let Some(image) = self.selected_image_ref() {
            // Toggle: a second press lifts the deferral.
            if self.state.deferred.remove(&image).is_some() {
                let _ = self.state.save();
                self.status_message = format!("un-deferred {image}");
            } else {
                let until = chrono::Utc::now() + chrono::Duration::days(30);
                self.state.deferred.insert(image.clone(), until);
                let _ = self.state.save();
                self.status_message = format!("deferred {image} for 30 days");
            }
        }
    }

    fn run_confirmed(&mut self, action: ConfirmAction) {
        let client = self.client.clone();
        let tx = self.tx.clone();
        let host_generation = self.host_generation;
        match action {
            ConfirmAction::RemoveContainer(id, name) => {
                self.status_message = format!("removing {name}…");
                tokio::spawn(async move {
                    let msg = match client.remove_container(&id).await {
                        Ok(_) => format!("removed {name}"),
                        Err(e) => format!("error: {e}"),
                    };
                    let _ = tx.send(AppEvent::Message(msg));
                    let _ = tx.send(AppEvent::RequestReload(host_generation));
                });
            }
            ConfirmAction::RemoveImage(id, name) => {
                self.status_message = format!("removing image {name}…");
                tokio::spawn(async move {
                    let msg = match client.remove_image(&id).await {
                        Ok(_) => format!("removed image {name}"),
                        Err(e) => format!("error: {e}"),
                    };
                    let _ = tx.send(AppEvent::Message(msg));
                    let _ = tx.send(AppEvent::RequestReload(host_generation));
                });
            }
            ConfirmAction::KillContainer(id, name) => {
                self.status_message = format!("killing {name}…");
                tokio::spawn(async move {
                    let message = match client.kill_container(&id).await {
                        Ok(()) => format!("killed {name}"),
                        Err(error) => format!("error: {error}"),
                    };
                    let _ = tx.send(AppEvent::Message(message));
                    let _ = tx.send(AppEvent::RequestReload(host_generation));
                });
            }
            ConfirmAction::PruneImages(all) => {
                self.start_prune("Pruning images", vec![PruneKind::Images(all)]);
            }
            ConfirmAction::PruneContainers => {
                self.start_prune("Pruning containers", vec![PruneKind::Containers]);
            }
            ConfirmAction::PruneVolumes => {
                self.start_prune("Pruning volumes", vec![PruneKind::Volumes]);
            }
            ConfirmAction::PruneBuildCache => {
                self.start_prune("Pruning build cache", vec![PruneKind::BuildCache]);
            }
            ConfirmAction::PruneAll => {
                self.start_prune(
                    "Pruning everything unused",
                    vec![
                        PruneKind::Containers,
                        PruneKind::Images(true),
                        PruneKind::Volumes,
                        PruneKind::BuildCache,
                    ],
                );
            }
            ConfirmAction::ApplyUpdate(id, image) => {
                self.apply_generation = self.apply_generation.wrapping_add(1);
                let apply_generation = self.apply_generation;
                self.apply = Some(ApplyState::new(format!("Updating {image}")));
                self.overlay = Overlay::ApplyProgress;
                let health_timeout =
                    std::time::Duration::from_secs(self.config.health_timeout_seconds);
                let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
                self.operation_cancel = Some(cancel.clone());
                let tx2 = tx.clone();
                tokio::spawn(async move {
                    let _ = client
                        .apply_update(&id, &image, health_timeout, &cancel, move |p| {
                            let _ = tx2.send(AppEvent::Apply(apply_generation, p));
                        })
                        .await;
                });
            }
            ConfirmAction::ApplyAll(queue) => {
                self.apply_queue = queue;
                self.start_next_apply();
            }
        }
    }

    /// Kick off a prune run with a live progress overlay.
    fn start_prune(&mut self, title: &str, kinds: Vec<PruneKind>) {
        self.apply_generation = self.apply_generation.wrapping_add(1);
        let operation_generation = self.apply_generation;
        self.prune = Some(PruneState::new(title.to_string(), &kinds));
        self.overlay = Overlay::PruneProgress;
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.operation_cancel = Some(cancel.clone());
        let client = self.client.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            for (i, kind) in kinds.iter().enumerate() {
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    let _ = tx.send(AppEvent::Prune(operation_generation, PruneEvent::Cancelled));
                    return;
                }
                let _ = tx.send(AppEvent::Prune(operation_generation, PruneEvent::Start(i)));
                let result = match kind {
                    PruneKind::Containers => client.prune_containers().await,
                    PruneKind::Images(all) => client.prune_images(*all).await,
                    PruneKind::Volumes => client.prune_volumes().await,
                    PruneKind::BuildCache => client.prune_build_cache().await,
                };
                let event = match result {
                    Ok(freed) => PruneEvent::Done(i, freed),
                    Err(e) => PruneEvent::Failed(i, e.to_string()),
                };
                let _ = tx.send(AppEvent::Prune(operation_generation, event));
            }
            let _ = tx.send(AppEvent::Prune(operation_generation, PruneEvent::Finished));
        });
    }

    /// Drop active-host cache entries whose image id is no longer present.
    fn invalidate_stale_updates(&mut self) {
        let mut valid = std::collections::HashSet::new();
        for img in &self.images {
            if let Some(reference) = img.primary_reference() {
                valid.insert(update_cache_key(self.host_name(), &reference, &img.id));
            }
        }
        for container in &self.containers {
            valid.insert(update_cache_key(
                self.host_name(),
                &container.image,
                &container.image_id,
            ));
        }
        let prefix = format!("v2|{}|", self.host_name());
        self.updates
            .retain(|key, _| !key.starts_with(&prefix) || valid.contains(key));
        self.state
            .update_cache
            .retain(|key, _| !key.starts_with(&prefix) || valid.contains(key));
    }

    /// Render release notes into styled, markdown-formatted lines.
    fn changelog_lines(&self, releases: &[registry::Release]) -> Vec<Line<'static>> {
        let theme = &self.theme;
        let mut lines: Vec<Line<'static>> = Vec::new();
        if releases.is_empty() {
            lines.push(Line::from(Span::styled(
                "No releases found.".to_string(),
                Style::default().fg(theme.dim),
            )));
            return lines;
        }
        for r in releases {
            let title = r.name.clone().unwrap_or_else(|| r.tag_name.clone());
            let date = r
                .published_at
                .clone()
                .unwrap_or_default()
                .chars()
                .take(10)
                .collect::<String>();
            lines.push(Line::from(Span::styled(
                format!("── {title}  ({date})"),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            )));
            if let Some(url) = &r.html_url {
                lines.push(Line::from(Span::styled(
                    url.clone(),
                    Style::default().fg(theme.dim),
                )));
            }
            if let Some(body) = &r.body {
                lines.extend(crate::md::render(body, theme));
            }
            lines.push(Line::from(String::new()));
        }
        lines
    }

    /// Render container inspect pairs into styled lines for the details overlay.
    fn detail_lines(&self, pairs: &[(String, String)]) -> Vec<Line<'static>> {
        let theme = &self.theme;
        let mut lines: Vec<Line<'static>> = Vec::new();
        for (label, value) in pairs {
            let label_span =
                Span::styled(format!("{label:<10}"), Style::default().fg(theme.secondary));
            let mut value_lines = value.split('\n');
            if let Some(first) = value_lines.next() {
                lines.push(Line::from(vec![
                    label_span,
                    Span::styled(first.to_string(), Style::default().fg(theme.fg)),
                ]));
            }
            for extra in value_lines {
                lines.push(Line::from(vec![
                    Span::styled(" ".repeat(10), Style::default()),
                    Span::styled(extra.to_string(), Style::default().fg(theme.fg)),
                ]));
            }
        }
        lines
    }
}

/// Fetch fresh daemon data and push it to the UI as a reload.
async fn reload_into(
    client: &DockerClient,
    tx: &UnboundedSender<AppEvent>,
    host_generation: u64,
    reload_generation: u64,
) {
    let images = client.list_images(false).await.unwrap_or_default();
    let containers = client.list_containers(true).await.unwrap_or_default();
    let usage = client.disk_usage().await.unwrap_or_default();
    let _ = tx.send(AppEvent::Reloaded(
        host_generation,
        reload_generation,
        ReloadData {
            images,
            containers,
            usage,
        },
    ));
}

/// Enter raw mode + alternate screen with mouse capture.
///
/// Also installs a panic hook that restores the terminal before the default hook
/// prints, so a panic anywhere in the app never leaves the user's shell in raw
/// mode with mouse reporting on.
fn setup_terminal() -> Result<Terminal<CrosstermBackend<Stdout>>> {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = restore_raw_terminal();
        default_hook(info);
    }));

    enter_terminal()
}

fn enter_terminal() -> Result<Terminal<CrosstermBackend<Stdout>>> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    if let Err(error) = execute!(stdout, EnterAlternateScreen, EnableMouseCapture) {
        let _ = disable_raw_mode();
        return Err(error.into());
    }

    let backend = CrosstermBackend::new(stdout);
    match Terminal::new(backend) {
        Ok(terminal) => Ok(terminal),
        Err(error) => {
            let _ = restore_raw_terminal();
            Err(error.into())
        }
    }
}

fn spawn_input_reader(tx: UnboundedSender<AppEvent>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut reader = EventStream::new();
        let mut tick = tokio::time::interval(Duration::from_millis(1000));
        loop {
            tokio::select! {
                maybe_event = reader.next() => {
                    match maybe_event {
                        Some(Ok(event)) => {
                            if tx.send(AppEvent::Input(event)).is_err() { break; }
                        }
                        Some(Err(_)) | None => break,
                    }
                }
                _ = tick.tick() => {
                    if tx.send(AppEvent::Tick).is_err() { break; }
                }
            }
        }
    })
}

fn run_container_terminal(request: &TerminalRequest, endpoint: Option<&str>) -> Result<()> {
    let mut command = std::process::Command::new("docker");
    if let Some(endpoint) = endpoint {
        command.env("DOCKER_HOST", endpoint);
    }
    match request {
        TerminalRequest::Shell(id) => {
            command.args([
                "exec",
                "-it",
                id,
                "sh",
                "-c",
                "command -v bash >/dev/null 2>&1 && exec bash || exec sh",
            ]);
        }
        TerminalRequest::Exec { id, command: input } => {
            command.args(["exec", "-it", id, "sh", "-lc", input]);
        }
        TerminalRequest::Attach(id) => {
            command.args(["attach", id]);
        }
    }
    let status = command.status().context("starting docker command")?;
    if !status.success() {
        anyhow::bail!("docker command exited with {status}");
    }
    Ok(())
}

/// Low-level terminal restore, independent of any `Terminal` handle so it can run
/// from the panic hook. Best-effort: ignores errors from an already-broken tty.
fn restore_raw_terminal() -> io::Result<()> {
    let mut stdout = io::stdout();
    let screen_result = execute!(stdout, LeaveAlternateScreen, DisableMouseCapture);
    let raw_result = disable_raw_mode();
    screen_result.and(raw_result)
}

/// Restore the terminal to its normal state.
fn restore_terminal(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
    let raw_result = disable_raw_mode();
    let screen_result = execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    );
    let cursor_result = terminal.show_cursor();
    raw_result?;
    screen_result?;
    cursor_result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docker::DockerClient;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::Terminal;

    /// Build an `App` wired to an offline client for render tests.
    fn test_app() -> App {
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
        App {
            client: DockerClient::offline(),
            state: State::default(),
            theme: Theme::by_name("midnight"),
            tab: Tab::Images,
            overlay: Overlay::None,
            images: Vec::new(),
            containers: Vec::new(),
            usage: None,
            selected: 0,
            sel_images: 0,
            sel_containers: 0,
            sort_images: (SortKey::Name, false),
            sort_containers: (SortKey::Name, false),
            updates: HashMap::new(),
            stats: HashMap::new(),
            overlay_view: Vec::new(),
            overlay_scroll: Cell::new(0),
            overlay_title: String::new(),
            log_lines: Vec::new(),
            log_query: String::new(),
            log_container: None,
            log_follow: false,
            log_timestamps: false,
            log_cancel: None,
            status_message: "Loading…".to_string(),
            sticky_error: None,
            status_history: Vec::new(),
            should_quit: false,
            terminal_requested: None,
            collapsed_projects: HashSet::new(),
            palette_query: String::new(),
            palette_index: 0,
            filter: String::new(),
            filter_active: false,
            hosts: vec![("local".to_string(), None)],
            host_index: 0,
            host_generation: 0,
            host_switch_generation: 0,
            host_picker_index: 0,
            reload_generation: 0,
            request_generation: 0,
            apply_generation: 0,
            operation_cancel: None,
            apply_queue: Vec::new(),
            input_buffer: String::new(),
            input_cursor: 0,
            input_prompt: String::new(),
            input_purpose: None,
            pending_startup_check: false,
            apply: None,
            prune: None,
            regions: Vec::new(),
            mouse_enabled: true,
            list_offset: Cell::new(0),
            state_dirty: false,
            last_state_save: Instant::now(),
            config_modified: None,
            update_limit: Arc::new(Semaphore::new(4)),
            update_tasks: Vec::new(),
            config: Config::default(),
            tx,
        }
    }

    /// Flatten a rendered buffer into rows of cell symbols.
    fn buffer_rows(buf: &Buffer) -> Vec<String> {
        let area = buf.area;
        (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf.cell((x, y)).unwrap().symbol())
                    .collect::<String>()
            })
            .collect()
    }

    fn render(app: &App) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut regions = Vec::new();
        terminal.draw(|f| ui::draw(f, app, &mut regions)).unwrap();
        buffer_rows(terminal.backend().buffer())
    }

    fn render_regions(app: &App) -> Vec<ClickRegion> {
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let mut regions = Vec::new();
        terminal.draw(|f| ui::draw(f, app, &mut regions)).unwrap();
        regions
    }

    fn compose_container(name: &str, service: &str) -> ContainerInfo {
        ContainerInfo {
            id: format!("id-{name}"),
            name: name.to_string(),
            image: format!("example/{service}:latest"),
            image_id: format!("sha256:{name}"),
            state: "running".to_string(),
            status: "Up".to_string(),
            compose_project: Some("demo".to_string()),
            compose_service: Some(service.to_string()),
            updates_enabled: true,
            auto_apply: false,
        }
    }

    #[test]
    fn compose_projects_have_collapsible_header_rows() {
        let mut app = test_app();
        app.tab = Tab::Containers;
        app.containers = vec![
            compose_container("demo-web-1", "web"),
            compose_container("demo-db-1", "db"),
        ];

        assert_eq!(app.visible_container_rows().len(), 3);
        assert_eq!(app.selected_project().as_deref(), Some("demo"));

        app.open_details();

        assert_eq!(app.visible_container_rows().len(), 1);
        assert!(matches!(
            app.visible_container_rows()[0],
            ContainerRow::Project {
                collapsed: true,
                ..
            }
        ));
    }

    #[test]
    fn renders_main_view_with_tabs_and_border() {
        let rows = render(&test_app());
        let text = rows.join("\n");
        assert!(text.contains("DockerSmith"));
        assert!(text.contains("Images"));
        assert!(text.contains("Containers"));
        assert!(text.contains("Space"));
        // Top-left frame corner is intact.
        assert!(rows[0].starts_with('┌'));
    }

    #[test]
    fn renders_help_overlay() {
        let mut app = test_app();
        app.overlay = Overlay::Help;
        let text = render(&app).join("\n");
        assert!(text.contains("Help"));
        assert!(text.contains("quit"));
    }

    #[test]
    fn host_picker_rows_are_clickable() {
        let mut app = test_app();
        app.hosts
            .push(("remote".to_string(), Some("ssh://remote".to_string())));
        app.open_host_picker();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut regions = Vec::new();
        terminal.draw(|f| ui::draw(f, &app, &mut regions)).unwrap();

        assert!(regions
            .iter()
            .any(|region| region.target == ClickTarget::Host(1)));
    }

    #[test]
    fn mouse_actions_cover_interactive_overlays_and_space() {
        let mut app = test_app();

        app.overlay = Overlay::Input;
        let regions = render_regions(&app);
        assert!(regions
            .iter()
            .any(|region| { region.target == ClickTarget::Action(UiAction::CommitInput) }));
        assert!(regions
            .iter()
            .any(|region| { region.target == ClickTarget::Action(UiAction::CancelInput) }));

        app.overlay = Overlay::ApplyProgress;
        app.apply = Some(ApplyState::new("test".to_string()));
        assert!(render_regions(&app)
            .iter()
            .any(|region| { region.target == ClickTarget::Action(UiAction::CancelOperation) }));

        app.overlay = Overlay::Logs;
        app.overlay_title = "logs".to_string();
        let regions = render_regions(&app);
        assert!(regions
            .iter()
            .any(|region| { region.target == ClickTarget::Action(UiAction::ToggleLogFollow) }));
        assert!(regions
            .iter()
            .any(|region| { region.target == ClickTarget::Action(UiAction::SearchLogs) }));

        app.overlay = Overlay::None;
        app.tab = Tab::Images;
        app.filter = "web".to_string();
        assert!(render_regions(&app)
            .iter()
            .any(|region| { region.target == ClickTarget::Action(UiAction::ClearFilter) }));

        app.filter.clear();
        app.tab = Tab::Space;
        app.usage = Some(DiskUsage::default());
        assert!(render_regions(&app)
            .iter()
            .any(|region| { region.target == ClickTarget::Action(UiAction::PruneVolumes) }));
    }

    #[test]
    fn mouse_wheel_clamps_at_list_edges() {
        let mut app = test_app();
        app.tab = Tab::Containers;
        app.containers = vec![
            compose_container("demo-web-1", "web"),
            compose_container("demo-db-1", "db"),
        ];
        app.selected = app.row_count() - 1;
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.selected, app.row_count() - 1);

        app.selected = 0;
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.selected, 0);
    }

    #[test]
    fn renders_confirm_overlay_with_explicit_yes_hint() {
        let mut app = test_app();
        app.overlay = Overlay::Confirm(ConfirmAction::RemoveContainer(
            "id".to_string(),
            "web".to_string(),
        ));
        let text = render(&app).join("\n");
        assert!(text.contains("press y to confirm"));
    }

    #[test]
    fn long_overlay_renders_within_tiny_terminal() {
        for (width, height) in [(40, 12), (20, 8)] {
            let mut app = test_app();
            app.overlay = Overlay::Logs;
            app.overlay_title = "logs".to_string();
            app.overlay_view = vec![Line::from(
                "a very long container log line that must wrap without escaping the overlay",
            )];
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut regions = Vec::new();
            terminal.draw(|f| ui::draw(f, &app, &mut regions)).unwrap();
            assert!(regions.iter().all(|region| {
                region.rect.x.saturating_add(region.rect.width) <= width
                    && region.rect.y.saturating_add(region.rect.height) <= height
            }));
        }
    }

    /// Regression guard for P1.12: opening and closing an overlay must not leave a
    /// hole in the table's left border (a buffer-diff artifact seen live).
    #[test]
    fn overlay_cycle_preserves_table_border() {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut app = test_app();
        let mut regions = Vec::new();
        // Draw main view, then an overlay, then back — reusing the same buffer so
        // the diff path is exercised.
        for overlay in [Overlay::None, Overlay::Help, Overlay::None] {
            app.overlay = overlay;
            regions.clear();
            terminal.draw(|f| ui::draw(f, &app, &mut regions)).unwrap();
        }
        let rows = buffer_rows(terminal.backend().buffer());
        // Body block spans y=3..=21; its left border column must be unbroken.
        for row in &rows[3..=21] {
            let first = row.chars().next().unwrap();
            assert!(
                matches!(first, '┌' | '│' | '└'),
                "left border broken: {first:?}"
            );
        }
    }

    #[test]
    fn fuzzy_matches_subsequence_and_ranks_consecutive_higher() {
        assert!(fuzzy_score("chk", "Check all for updates").is_some());
        assert!(fuzzy_score("xyz", "Refresh data").is_none());
        // Empty query matches everything.
        assert_eq!(fuzzy_score("", "anything"), Some(0));
        // A consecutive run should outscore a scattered match.
        let consecutive = fuzzy_score("ref", "Refresh").unwrap();
        let scattered = fuzzy_score("rsh", "Refresh").unwrap();
        assert!(consecutive > scattered);
    }

    #[test]
    fn status_severity_distinguishes_errors_and_success() {
        assert_eq!(
            status_severity("host connect failed"),
            StatusSeverity::Error
        );
        assert_eq!(status_severity("removed web"), StatusSeverity::Success);
        assert_eq!(
            status_severity("no updates available"),
            StatusSeverity::Warning
        );
        assert_eq!(status_severity("refreshing"), StatusSeverity::Info);
    }

    #[test]
    fn input_editing_respects_cursor_position() {
        let mut app = test_app();
        app.input_buffer = "one two".to_string();
        app.input_cursor = 3;
        app.input_delete();
        assert_eq!(app.input_buffer, "onetwo");
        app.input_delete_word();
        assert_eq!(app.input_buffer, "two");
        assert_eq!(app.input_cursor, 0);
    }

    #[test]
    fn apply_state_folds_progress_to_terminal() {
        use crate::docker::{ApplyProgress, ApplyStage, StageState};
        let mut s = ApplyState::new("t".to_string());
        s.apply(ApplyProgress::Stage(ApplyStage::Pull, StageState::Start));
        assert_eq!(
            s.steps
                .iter()
                .find(|(st, _)| *st == ApplyStage::Pull)
                .unwrap()
                .1,
            StepStatus::Running
        );
        s.apply(ApplyProgress::Stage(ApplyStage::Pull, StageState::Done));
        assert_eq!(
            s.steps
                .iter()
                .find(|(st, _)| *st == ApplyStage::Pull)
                .unwrap()
                .1,
            StepStatus::Done
        );
        s.apply(ApplyProgress::Stage(ApplyStage::Done, StageState::Done));
        assert!(s.finished && s.success);
    }

    #[test]
    fn apply_state_records_failure() {
        use crate::docker::{ApplyProgress, ApplyStage, StageState};
        let mut s = ApplyState::new("t".to_string());
        s.apply(ApplyProgress::Stage(
            ApplyStage::Done,
            StageState::Failed("boom".to_string()),
        ));
        assert!(s.finished && !s.success);
        assert_eq!(s.error.as_deref(), Some("boom"));
    }
}
