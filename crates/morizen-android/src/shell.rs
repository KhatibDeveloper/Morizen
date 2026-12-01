//! The Android app's own screen: it opens before anything is downloaded, stays open, fetches the
//! player's Minecraft files on request, and edits the touch layout. The game itself is a separate
//! launch that only happens once prepared resources exist.
//!
//! Only `run` is Android-specific: the rest also compiles on desktop CI, where the workspace
//! clippy and test jobs check it.
#![cfg_attr(not(target_os = "android"), allow(dead_code))]

use crate::gfx2d::{Gfx, Painter, Rect};
use crate::manifest::{self, Phase, Progress};
use crate::{install, mods, update};
use horizon_client::touch::{Action, Layout};
use horizon_theme::BLOCKS_DARK as BLOCKS;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use winit::application::ApplicationHandler;
use winit::event::{Ime, TouchPhase, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow};
use winit::window::{Window, WindowId};

/// The launcher's colours come from the design tokens the desktop launcher and the website use,
/// so the phone's screen and the computer's look like the same program.
const BACKGROUND: [f32; 4] = rgb(BLOCKS.page, 1.0);
/// The top bar.
const SIDE: [f32; 4] = rgb(BLOCKS.side, 1.0);
/// Panels, cards and rows.
const PANEL: [f32; 4] = rgb(BLOCKS.panel, 1.0);
const PANEL_RAISED: [f32; 4] = rgb(BLOCKS.raised, 1.0);
/// The light top edge of a panel, and its dark bottom edge.
const BEVEL: [f32; 4] = rgb(BLOCKS.bevel, 1.0);
const LIP: [f32; 4] = rgb(BLOCKS.lip, 1.0);
const OUTLINE: [f32; 4] = rgb(BLOCKS.outline, 1.0);
const LINE: [f32; 4] = rgb(BLOCKS.outline, 1.0);
const TEXT: [f32; 4] = rgb(BLOCKS.ink, 1.0);
const MUTED: [f32; 4] = rgb(BLOCKS.muted, 1.0);
const ACCENT: [f32; 4] = rgb(BLOCKS.accent, 1.0);
const BUTTON: [f32; 4] = rgb(BLOCKS.button, 1.0);
const BUTTON_BEVEL: [f32; 4] = rgb(BLOCKS.button_bevel, 1.0);
const WELL: [f32; 4] = rgb(BLOCKS.well, 1.0);
const DISABLED: [f32; 4] = rgb(BLOCKS.well, 1.0);
/// The main action's face (Play, Set up, Install), its bevel and lip, and its label.
const FACE: [f32; 4] = rgb(BLOCKS.face, 1.0);
const FACE_BEVEL: [f32; 4] = rgb(BLOCKS.face_bevel, 1.0);
const FACE_LIP: [f32; 4] = rgb(BLOCKS.face_lip, 1.0);
const ON_FACE: [f32; 4] = rgb(BLOCKS.on_face, 1.0);

/// A design token (`0xRRGGBB`) as a colour the painter takes.
const fn rgb(hex: u32, alpha: f32) -> [f32; 4] {
    [
        ((hex >> 16) & 0xff) as f32 / 255.0,
        ((hex >> 8) & 0xff) as f32 / 255.0,
        (hex & 0xff) as f32 / 255.0,
        alpha,
    ]
}

const VERSION: &str = "26.3";

/// Rows one page of the Mods and Import screens lists; the rest is paged, since the screens do
/// not scroll.
const ROWS_PER_PAGE: usize = 8;

#[derive(Clone, Debug)]
struct Paths {
    /// Saves, options.txt and the touch layout: the game's working directory.
    game: PathBuf,
    /// The prepared resource root: `assets/`, `data/`, the Rust edition's tables and the world
    /// generator, with `horizon-resources.json` once the set-up is complete.
    prepared: PathBuf,
    /// Where a computer-prepared folder can be dropped on Android (`adb push`), for a build or a
    /// device that cannot run the set-up itself.
    imported: Option<PathBuf>,
    /// Every folder worth looking through for a prepared `26.3` root the player already has:
    /// shared storage, Download, this app's old data folders and the previous package's.
    search: Vec<PathBuf>,
    /// The build's bundled tables (`tables.zip`), copied out of the app's assets at startup.
    tables: Option<PathBuf>,
    /// This app's external files folder, where a downloaded update APK is kept.
    external: Option<PathBuf>,
}

/// The file that makes a folder a prepared game root (`horizon-prepare`'s output).
const MANIFEST: &str = "horizon-resources.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Home,
    Controls,
    Mods,
    Import,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Download,
    Sounds,
    Play,
    Search,
    Controls,
    Mods,
    /// Turn installed mod `n` on or off.
    ToggleMod(usize),
    /// Open the file browser to import a mod.
    AddMod,
    /// Zip the mods folder into this app's external files folder.
    ExportMods,
    /// Open entry `n` of the import browser: a folder, a `.hmod` or a zip of them.
    Open(usize),
    Up,
    /// Back to the folder the browser opened at.
    BrowseStart,
    /// The phone's shared Download folder.
    Downloads,
    PrevPage,
    NextPage,
    Back,
    Name,
    SizeDown,
    SizeUp,
    AlphaDown,
    AlphaUp,
    SensDown,
    SensUp,
    Reset,
    AddKey,
    RemoveKey,
    /// Download the newer release, or open Android's installer once it is downloaded.
    Update,
}

/// What the background thread is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JobKind {
    /// Download Mojang's files and install the Rust edition's tables.
    Setup,
    /// The 360 MB of sound effects and music, after the game itself is installed.
    Sounds,
    /// The launcher's own update APK.
    Update,
}

enum Msg {
    /// A step the player can read while the work in progress has no byte count.
    Stage(String),
    Progress(Progress),
    /// The line to show when the thread finishes, or why it stopped.
    Done(Result<String, String>),
}

/// The work a background job does: stage lines for the player, byte progress for downloads.
type JobWork =
    Box<dyn FnOnce(&dyn Fn(&str), &(dyn Fn(Progress) + Sync)) -> Result<String, String> + Send>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Name,
    Key,
}

/// The import browser: the folder it is showing, what it can open, and which page of that list.
struct Browse {
    dir: PathBuf,
    entries: Vec<BrowseEntry>,
    page: usize,
}

#[derive(Clone, Debug)]
struct BrowseEntry {
    path: PathBuf,
    name: String,
    /// A folder to open; otherwise a `.hmod` or a zip of them to import.
    folder: bool,
}

impl Browse {
    /// Reads `dir`: its subfolders, then its `.hmod` and `.zip` files, by name. The browser has
    /// no way to ask Android for a folder (a `NativeActivity` has no file picker), so it walks
    /// the folders the app may read and says so when one is refused.
    fn read(dir: &Path) -> Result<Self, String> {
        let read = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let mut folders = Vec::new();
        let mut files = Vec::new();
        for entry in read.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            if path.is_dir() {
                folders.push(BrowseEntry {
                    path,
                    name,
                    folder: true,
                });
            } else {
                let extension = path
                    .extension()
                    .map(|e| e.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                if matches!(extension.as_str(), "hmod" | "zip") {
                    files.push(BrowseEntry {
                        path,
                        name,
                        folder: false,
                    });
                }
            }
        }
        let by_name = |a: &BrowseEntry, b: &BrowseEntry| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        };
        folders.sort_by(by_name);
        files.sort_by(by_name);
        folders.extend(files);
        Ok(Self {
            dir: dir.to_path_buf(),
            entries: folders,
            page: 0,
        })
    }

    /// Entries per page the rows leave room for.
    fn pages(&self, per_page: usize) -> usize {
        self.entries.len().div_ceil(per_page.max(1)).max(1)
    }
}

pub struct Shell {
    window: Option<Arc<Window>>,
    gfx: Option<Gfx>,
    paths: Paths,
    page: Page,
    status: String,
    layout: Layout,
    layout_path: PathBuf,
    name: String,
    name_path: PathBuf,
    editing: Option<Field>,
    job: Option<(JobKind, Receiver<Msg>)>,
    /// A thorough device search running on its own thread, so the screen stays responsive and
    /// shows that it is looking.
    search: Option<Receiver<Option<PathBuf>>>,
    progress: Option<Progress>,
    hits: Vec<(Rect, Act)>,
    drag: Option<(u64, String)>,
    selected: Option<String>,
    needs_redraw: bool,
    launch: bool,
    /// Whether the resumed handler already looked for a download left by an earlier launch.
    auto_started: bool,
    /// The newer release GitHub reported, when there is one.
    newer: Option<update::Release>,
    /// The release check running on its own thread.
    update_check: Option<Receiver<Result<Option<update::Release>, String>>>,
    /// Whether the startup check has already started.
    checked_update: bool,
    /// The mods drawn on the Mods page, and which page of them.
    mods: Vec<mods::Row>,
    mods_page: usize,
    /// The import browser, while it is open.
    browse: Option<Browse>,
}

impl Shell {
    fn new(paths: Paths) -> Self {
        let layout_path = paths.game.join("touch-controls.json");
        let name_path = paths.game.join("player-name.txt");
        let name = std::fs::read_to_string(&name_path)
            .ok()
            .map(|name| name.trim().to_owned())
            .filter(|name| (3..=16).contains(&name.len()))
            .unwrap_or_else(|| "Player".to_owned());
        let mut shell = Self {
            window: None,
            gfx: None,
            paths,
            page: Page::Home,
            status: String::new(),
            layout: Layout::load(&layout_path),
            layout_path,
            name,
            name_path,
            editing: None,
            job: None,
            search: None,
            progress: None,
            hits: Vec::new(),
            drag: None,
            selected: None,
            needs_redraw: true,
            launch: false,
            auto_started: false,
            newer: None,
            update_check: None,
            checked_update: false,
            mods: Vec::new(),
            mods_page: 0,
            browse: None,
        };
        shell.discover(false);
        shell
    }

    fn is_prepared(root: &Path) -> bool {
        root.join(MANIFEST).is_file()
    }

    /// Whether the sound effects and music are installed (the game plays silently without them).
    fn has_sounds(root: &Path) -> bool {
        root.join("assets/minecraft/sounds.json").is_file()
    }

    /// Whether this root holds Mojang's download but not the tables the Rust game needs, which
    /// happens when a previous launch stopped after downloading: finish that set-up without a
    /// tap, since the player already agreed to the download.
    fn has_raw_download(root: &Path) -> bool {
        root.join("versions")
            .join(VERSION)
            .join(format!("{VERSION}.jar"))
            .is_file()
            || root.join("assets/indexes").is_dir()
    }

    fn finish_existing_download(&mut self) {
        if self.paths.tables.is_none() || Self::is_prepared(&self.paths.prepared) {
            return;
        }
        let started = Self::has_raw_download(&self.paths.prepared)
            || self
                .paths
                .imported
                .as_deref()
                .is_some_and(Self::has_raw_download);
        if started {
            self.setup();
        }
    }

    /// Takes `folder` as the resource root and remembers it for the next launch.
    fn adopt(&mut self, folder: &Path) {
        self.paths.prepared = folder.to_path_buf();
        let record = self.paths.game.join("prepared-path.txt");
        let _ = std::fs::write(record, folder.to_string_lossy().as_bytes());
    }

    /// Looks for a prepared root the player already has. `thorough` also opens subfolders (a
    /// desktop checkout's `.local/horizon-client/26.3`, for instance); the quick pass keeps
    /// startup short. Free of `self` so a thorough search can run on its own thread.
    fn find(paths: &Paths, thorough: bool) -> Option<PathBuf> {
        let remembered = std::fs::read_to_string(paths.game.join("prepared-path.txt"))
            .ok()
            .map(|saved| PathBuf::from(saved.trim()))
            .filter(|folder| Self::is_prepared(folder));
        if let Some(folder) = remembered {
            return Some(folder);
        }
        let mut seen = HashSet::new();
        let mut left = if thorough { 20_000 } else { 800 };
        let depth = if thorough { 6 } else { 4 };
        for root in std::iter::once(&paths.prepared).chain(paths.search.iter()) {
            let mut found = None;
            Self::walk(root, depth, &mut left, &mut seen, &mut found);
            if found.is_some() {
                return found;
            }
            if left == 0 {
                break;
            }
        }
        None
    }

    fn walk(
        dir: &Path,
        depth: u32,
        left: &mut usize,
        seen: &mut HashSet<PathBuf>,
        found: &mut Option<PathBuf>,
    ) {
        if found.is_some() || *left == 0 {
            return;
        }
        if !seen.insert(dir.to_path_buf()) {
            return;
        }
        *left -= 1;
        if Self::is_prepared(dir) {
            *found = Some(dir.to_path_buf());
            return;
        }
        if depth == 0 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if found.is_some() || *left == 0 {
                return;
            }
            let path = entry.path();
            if path.is_dir() {
                Self::walk(&path, depth - 1, left, seen, found);
            }
        }
    }

    /// Finds a prepared root on this device, if there is one, and updates the status for it.
    /// The quick pass runs at startup; Search runs the thorough one.
    fn discover(&mut self, thorough: bool) -> bool {
        let found = Self::find(&self.paths, thorough);
        match found {
            Some(folder) => {
                self.adopt(&folder);
                self.status = format!(
                    "Found Minecraft {VERSION} (Rust edition) at {}. Tap PLAY.",
                    folder.display()
                );
                true
            }
            None => {
                self.status = if thorough {
                    format!(
                        "No downloaded copy of Minecraft {VERSION} (Rust edition) was found in \
                         Download, Documents, this app's folders or a memory card. Tap DOWNLOAD & \
                         SET UP to install it from Mojang. If you copied a prepared folder into \
                         Download, allow all files access for Morizen in Android Settings so the \
                         search can read it."
                    )
                } else {
                    self.missing_status()
                };
                false
            }
        }
    }

    fn missing_status(&self) -> String {
        if self.paths.tables.is_none() {
            // A build without the bundled tables, or a device that refused the asset: the only
            // way in is a folder prepared on a computer.
            let mut text =
                format!("Minecraft {VERSION} (Rust edition) was not found on this device.");
            if let Some(imported) = &self.paths.imported {
                text.push_str(&format!(
                    " Copy a prepared {VERSION} folder (the one with horizon-resources.json) to {}",
                    imported.display()
                ));
            } else {
                text.push_str(" Copy a prepared 26.3 folder (the one with horizon-resources.json) to this app's files");
            }
            text.push_str(", or anywhere under Download, then tap SEARCH DEVICE.");
            return text;
        }
        if Self::has_raw_download(&self.paths.prepared) {
            format!(
                "Mojang's Minecraft {VERSION} files are on this device. Tap DOWNLOAD & SET UP to \
                 finish installing the Rust edition."
            )
        } else {
            format!(
                "Tap DOWNLOAD & SET UP: Morizen downloads Minecraft {VERSION} from Mojang (about \
                 135 MB), checks every file against Mojang's SHA-1, and builds the Rust edition's \
                 files on this device. Nothing of Mojang's ships in the app."
            )
        }
    }

    fn poll_job(&mut self) {
        let Some((kind, receiver)) = self.job.take() else {
            return;
        };
        let mut finished = false;
        loop {
            match receiver.try_recv() {
                Ok(Msg::Stage(text)) => {
                    self.progress = None;
                    self.status = text;
                    self.needs_redraw = true;
                }
                Ok(Msg::Progress(progress)) => {
                    self.progress = Some(progress);
                    self.needs_redraw = true;
                }
                Ok(Msg::Done(Ok(text))) => {
                    self.progress = None;
                    self.status = text;
                    finished = true;
                }
                Ok(Msg::Done(Err(error))) => {
                    self.progress = None;
                    self.status = format!(
                        "{} stopped: {error}",
                        match kind {
                            JobKind::Setup => "The set-up",
                            JobKind::Sounds => "The sound download",
                            JobKind::Update => "The update download",
                        }
                    );
                    if kind == JobKind::Update {
                        // A stopped download leaves a partial file: never offer that to the
                        // installer.
                        if let Some(release) = &self.newer
                            && let Some(apk) = self.update_path(&release.version)
                        {
                            let _ = std::fs::remove_file(apk);
                        }
                    }
                    finished = true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    if !finished {
                        self.progress = None;
                        self.status = "The set-up stopped unexpectedly.".to_owned();
                        finished = true;
                    }
                    break;
                }
            }
        }
        if finished {
            // A finished set-up may have made this folder playable: remember it.
            if Self::is_prepared(&self.paths.prepared) {
                let folder = self.paths.prepared.clone();
                self.adopt(&folder);
            }
            self.needs_redraw = true;
        } else {
            self.job = Some((kind, receiver));
        }
    }

    /// Takes the thorough search's result when its thread has one.
    fn poll_search(&mut self) {
        let Some(receiver) = self.search.take() else {
            return;
        };
        match receiver.try_recv() {
            Ok(Some(folder)) => {
                self.adopt(&folder);
                self.status = format!(
                    "Found Minecraft {VERSION} (Rust edition) at {}. Tap PLAY.",
                    folder.display()
                );
                self.needs_redraw = true;
            }
            Ok(None) => {
                self.status = format!(
                    "No prepared Minecraft {VERSION} folder was found in Download, Documents, \
                     this app's folders or a memory card. Tap DOWNLOAD & SET UP to install it \
                     from Mojang. If you copied one into Download, allow all files access for \
                     Morizen in Android Settings so the search can read it."
                );
                self.needs_redraw = true;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => self.search = Some(receiver),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.status = "The device search stopped unexpectedly.".to_owned();
                self.needs_redraw = true;
            }
        }
    }

    /// Starts a background job: the status line starts with `status`, then the thread reports.
    fn start_job(&mut self, kind: JobKind, status: String, work: JobWork) {
        let (sender, receiver) = channel();
        let sender = Arc::new(Mutex::new(sender));
        self.job = Some((kind, receiver));
        self.progress = None;
        self.status = status;
        self.needs_redraw = true;
        std::thread::spawn(move || {
            let stage = {
                let sender = sender.clone();
                move |line: &str| {
                    let _ = sender.lock().unwrap().send(Msg::Stage(line.to_owned()));
                }
            };
            let progress = {
                let sender = sender.clone();
                move |progress: Progress| {
                    let _ = sender.lock().unwrap().send(Msg::Progress(progress));
                }
            };
            let result = work(&stage, &progress);
            let _ = sender.lock().unwrap().send(Msg::Done(result));
        });
    }

    /// The one tap: Mojang's files, the Rust edition's tables, and the world generator built from
    /// the client JAR. Every step keeps files that already match, so tapping again resumes.
    fn setup(&mut self) {
        if self.job.is_some() {
            return;
        }
        let Some(tables_zip) = self.paths.tables.clone() else {
            self.status =
                "This build has no bundled tables: tap SEARCH DEVICE for a prepared 26.3 \
                           folder."
                    .to_owned();
            self.needs_redraw = true;
            return;
        };
        let paths = self.paths.clone();
        self.start_job(
            JobKind::Setup,
            format!("Setting up Minecraft {VERSION}…"),
            Box::new(
                move |stage: &dyn Fn(&str), progress: &(dyn Fn(Progress) + Sync)| {
                    setup_files(&paths, &tables_zip, stage, progress)
                },
            ),
        );
    }

    /// The sound effects and music, once the game itself plays.
    fn download_sounds(&mut self) {
        if self.job.is_some() {
            return;
        }
        let root = self.paths.prepared.clone();
        self.start_job(
            JobKind::Sounds,
            "Downloading sound effects and music…".to_owned(),
            Box::new(
                move |stage: &dyn Fn(&str), progress: &(dyn Fn(Progress) + Sync)| {
                    sounds_files(&root, stage, progress)
                },
            ),
        );
    }

    /// Asks GitHub for the newest release in the background, the way the desktop launcher does at
    /// startup. A phone with no network is the normal case: a failure only clears the row.
    fn check_update(&mut self) {
        if self.update_check.is_some() || self.newer.is_some() {
            return;
        }
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            let _ = sender.send(update::check());
        });
        self.update_check = Some(receiver);
    }

    /// Takes the release check's answer when its thread has one.
    fn poll_update(&mut self) {
        let Some(receiver) = self.update_check.take() else {
            return;
        };
        match receiver.try_recv() {
            Ok(Ok(release)) => {
                if release.is_some() {
                    self.newer = release;
                    self.needs_redraw = true;
                }
            }
            Ok(Err(error)) => log::info!("Morizen: no update check: {error}"),
            Err(std::sync::mpsc::TryRecvError::Empty) => self.update_check = Some(receiver),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {}
        }
    }

    /// Where a downloaded APK is kept: this app's external files folder, which the installer can
    /// read without a content provider. The name carries the release's version, so a later release
    /// never reuses an older file.
    fn update_path(&self, version: &str) -> Option<PathBuf> {
        self.paths
            .external
            .as_ref()
            .map(|dir| dir.join("updates").join(format!("morizen-{version}.apk")))
    }

    /// The update row's tap: download the release, then open Android's installer for the APK.
    fn update(&mut self) {
        if self.job.is_some() {
            return;
        }
        let Some(release) = self.newer.clone() else {
            // Nothing known yet: this is the manual "check for updates" path.
            self.status = "Checking GitHub for a newer Morizen…".to_owned();
            self.needs_redraw = true;
            self.check_update();
            return;
        };
        if let Some(apk) = self
            .update_path(&release.version)
            .filter(|apk| apk.is_file())
        {
            match install::start(&apk) {
                Ok(()) => {
                    self.status =
                        "Confirm the install in Android's dialog to finish updating.".to_owned();
                }
                Err(error) => self.status = format!("Could not open the installer: {error}"),
            }
            self.needs_redraw = true;
            return;
        }
        let Some(to) = self.update_path(&release.version) else {
            self.status = "This device gave the app no folder for the update.".to_owned();
            self.needs_redraw = true;
            return;
        };
        let version = release.version.clone();
        let to_thread = to.clone();
        self.start_job(
            JobKind::Update,
            format!("Downloading Morizen {version}…"),
            Box::new(
                move |stage: &dyn Fn(&str), progress: &(dyn Fn(Progress) + Sync)| {
                    stage(&format!("Downloading Morizen {version}…"));
                    update::download(&release, &to_thread, &|done, total| {
                        progress(Progress {
                            phase: Phase::Update,
                            done: done as usize,
                            total: total as usize,
                        })
                    })?;
                    Ok(format!(
                        "Morizen {version} is downloaded. Tap INSTALL UPDATE to finish."
                    ))
                },
            ),
        );
    }

    fn activate(&mut self, act: Act) {
        match act {
            Act::Download => self.setup(),
            Act::Sounds => self.download_sounds(),
            Act::Update => self.update(),
            Act::Controls => {
                self.page = Page::Controls;
                self.status.clear();
            }
            Act::Mods => {
                self.mods = mods::scan(&self.paths.game);
                self.mods_page = 0;
                self.status = Self::mods_note(&self.mods);
                self.page = Page::Mods;
            }
            Act::ToggleMod(i) => {
                if let Some(row) = self.mods.get(i) {
                    let (file, title) = (row.file.clone(), row.title.clone());
                    match mods::toggle(&self.paths.game, &file) {
                        Ok(on) => {
                            self.status =
                                format!("{title} is now {}.", if on { "on" } else { "off" })
                        }
                        Err(e) => self.status = e,
                    }
                    self.mods = mods::scan(&self.paths.game);
                }
            }
            Act::AddMod => {
                let start = self.start_folder();
                match Browse::read(&start) {
                    Ok(browse) => {
                        self.browse = Some(browse);
                        self.page = Page::Import;
                        self.status.clear();
                    }
                    Err(e) => self.status = format!("Can't open {}: {e}", start.display()),
                }
            }
            Act::ExportMods => {
                let out = self.start_folder().join("morizen-mods.zip");
                match mods::export(&self.paths.game, &out) {
                    Ok((path, count)) => {
                        self.status = format!("Exported {count} mod file(s) to {}", path.display())
                    }
                    Err(e) => self.status = e,
                }
            }
            Act::Open(i) => {
                let Some(entry) = self
                    .browse
                    .as_ref()
                    .and_then(|browse| browse.entries.get(i))
                    .cloned()
                else {
                    return;
                };
                if entry.folder {
                    match Browse::read(&entry.path) {
                        Ok(browse) => self.browse = Some(browse),
                        Err(e) => self.status = format!("Can't open {}: {e}", entry.name),
                    }
                } else {
                    match mods::import(&self.paths.game, &entry.path) {
                        Ok(message) => {
                            self.mods = mods::scan(&self.paths.game);
                            self.browse = None;
                            self.page = Page::Mods;
                            self.status = message;
                        }
                        Err(e) => self.status = format!("{}: {e}", entry.name),
                    }
                }
            }
            Act::Up => {
                let parent = self
                    .browse
                    .as_ref()
                    .and_then(|browse| browse.dir.parent().map(Path::to_path_buf));
                if let Some(parent) = parent {
                    match Browse::read(&parent) {
                        Ok(browse) => self.browse = Some(browse),
                        Err(e) => self.status = e,
                    }
                }
            }
            Act::BrowseStart => {
                let start = self.start_folder();
                match Browse::read(&start) {
                    Ok(browse) => self.browse = Some(browse),
                    Err(e) => self.status = format!("Can't open {}: {e}", start.display()),
                }
            }
            Act::Downloads => {
                let downloads = Path::new("/storage/emulated/0/Download");
                match Browse::read(downloads) {
                    Ok(browse) => self.browse = Some(browse),
                    Err(_) => {
                        self.status = format!(
                            "Can't read {}: allow \"All files access\" for Morizen in Android Settings, or copy the mod into this app's own folder.",
                            downloads.display()
                        )
                    }
                }
            }
            Act::PrevPage => {
                if self.page == Page::Mods {
                    self.mods_page = self.mods_page.saturating_sub(1);
                } else if let Some(browse) = &mut self.browse {
                    browse.page = browse.page.saturating_sub(1);
                }
            }
            Act::NextPage => {
                if self.page == Page::Mods {
                    let last = self.mods.len().div_ceil(ROWS_PER_PAGE).saturating_sub(1);
                    self.mods_page = (self.mods_page + 1).min(last);
                } else if let Some(browse) = &mut self.browse {
                    let last = browse.pages(ROWS_PER_PAGE) - 1;
                    browse.page = (browse.page + 1).min(last);
                }
            }
            Act::Back => {
                if self.page == Page::Controls {
                    self.save_layout();
                }
                self.page = match self.page {
                    Page::Import => Page::Mods,
                    _ => Page::Home,
                };
                if self.page == Page::Mods {
                    self.browse = None;
                    self.mods = mods::scan(&self.paths.game);
                    self.status = Self::mods_note(&self.mods);
                }
            }
            Act::Play => {
                if Self::is_prepared(&self.paths.prepared) {
                    self.launch = true;
                    self.status = "Starting Morizen 26.3 (Rust edition)...".to_owned();
                    self.needs_redraw = true;
                } else if self.discover(true) {
                    self.launch = true;
                    self.needs_redraw = true;
                } else {
                    self.needs_redraw = true;
                }
            }
            Act::Search => {
                if self.search.is_none() && self.job.is_none() {
                    self.status =
                        format!("Searching this device for a prepared Minecraft {VERSION}...");
                    self.needs_redraw = true;
                    let paths = self.paths.clone();
                    let (sender, receiver) = channel();
                    std::thread::spawn(move || {
                        let found = Shell::find(&paths, true);
                        let _ = sender.send(found);
                    });
                    self.search = Some(receiver);
                }
            }
            Act::Name => self.begin_edit(Field::Name),
            Act::SizeDown => self.resize_layout(-1.0),
            Act::SizeUp => self.resize_layout(1.0),
            Act::AlphaDown => self.alpha_layout(-0.1),
            Act::AlphaUp => self.alpha_layout(0.1),
            Act::SensDown => self.sensitivity_layout(-0.02),
            Act::SensUp => self.sensitivity_layout(0.02),
            Act::Reset => {
                self.layout = Layout::default();
                self.selected = None;
                self.save_layout();
            }
            Act::AddKey => self.begin_edit(Field::Key),
            Act::RemoveKey => {
                let id = self
                    .selected
                    .clone()
                    .filter(|id| id.starts_with("custom-"))
                    .or_else(|| {
                        self.layout
                            .buttons
                            .iter()
                            .rev()
                            .find(|button| button.id.starts_with("custom-"))
                            .map(|button| button.id.clone())
                    });
                if let Some(id) = id {
                    self.layout.remove_custom(&id);
                    self.selected = None;
                    self.save_layout();
                }
            }
        }
        self.needs_redraw = true;
    }

    fn begin_edit(&mut self, field: Field) {
        self.editing = Some(field);
        if let Some(window) = &self.window {
            window.set_ime_allowed(true);
        }
    }

    fn commit_edit(&mut self, text: &str) {
        let Some(field) = self.editing.take() else {
            return;
        };
        if let Some(window) = &self.window {
            window.set_ime_allowed(false);
        }
        match field {
            Field::Name => {
                let name: String = text
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .take(16)
                    .collect();
                if (3..=16).contains(&name.len()) {
                    self.name = name;
                    let _ = std::fs::write(&self.name_path, &self.name);
                    self.status = format!("Player name set to {}.", self.name);
                } else {
                    self.status = "A name is 3 to 16 letters, digits or underscores.".to_owned();
                }
            }
            Field::Key => {
                let key = text.trim().to_ascii_lowercase();
                let action = if key.starts_with("key.mouse.") {
                    Action::Mouse(key)
                } else if key.starts_with("key.") {
                    Action::Key(key)
                } else {
                    Action::Key(format!("key.keyboard.{key}"))
                };
                if !action.valid() {
                    self.status = format!("{text:?} is not a Minecraft key name.");
                } else {
                    let label = text.trim().to_ascii_uppercase();
                    let added = self
                        .layout
                        .add_custom(&label, action)
                        .map(|button| button.id.clone());
                    match added {
                        Ok(id) => {
                            self.selected = Some(id);
                            self.save_layout();
                            self.status =
                                format!("Added a {label} button; drag it where you want.");
                        }
                        Err(error) => self.status = error,
                    }
                }
            }
        }
        self.needs_redraw = true;
    }

    fn save_layout(&mut self) {
        if let Err(error) = self.layout.save(&self.layout_path) {
            self.status = format!("Could not save the touch layout: {error}");
        }
    }

    fn alpha_layout(&mut self, delta: f32) {
        self.layout.opacity = (self.layout.opacity + delta).clamp(0.15, 1.0);
        self.save_layout();
    }

    fn sensitivity_layout(&mut self, delta: f32) {
        self.layout.look_sensitivity = (self.layout.look_sensitivity + delta).clamp(0.03, 1.0);
        self.save_layout();
    }

    /// `SIZE -`/`SIZE +`: the picked button's own size, else every button's at once.
    fn resize_layout(&mut self, step: f32) {
        let index = self.selected.as_deref().and_then(|id| {
            self.layout
                .buttons
                .iter()
                .position(|button| button.id == id)
        });
        if let Some(index) = index {
            let size = (self.layout.buttons[index].size + step * 0.01).clamp(0.04, 0.25);
            let id = self.layout.buttons[index].id.clone();
            self.layout.resize_button(&id, size);
        } else {
            self.layout.scale = (self.layout.scale + step * 0.1).clamp(0.5, 2.0);
        }
        self.save_layout();
    }

    #[allow(clippy::too_many_arguments)]
    fn button(
        &mut self,
        painter: &mut Painter,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        label: &str,
        act: Act,
        enabled: bool,
    ) {
        let area = Rect::new(x, y, w, h);
        painter.frame(
            area,
            if enabled { BUTTON } else { DISABLED },
            if enabled { LINE } else { PANEL },
        );
        let size = Painter::fitted(label, 3.0 * painter.ui, w - 8.0 * painter.ui);
        let color = if enabled { TEXT } else { MUTED };
        painter.text_centered(x + w / 2.0, y + (h - size) / 2.0, label, size, color);
        if enabled {
            self.hits.push((area, act));
        }
    }

    /// A solid, bevel-topped button like the desktop launcher's: a light top edge, the face, the
    /// label and a shadow line under it.
    #[allow(clippy::too_many_arguments)]
    fn face_button(
        &mut self,
        painter: &mut Painter,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        label: &str,
        act: Act,
        enabled: bool,
    ) {
        if enabled {
            self.hits.push((Rect::new(x, y, w, h), act));
        }
        let (top, bottom) = if enabled {
            (FACE_BEVEL, FACE_LIP)
        } else {
            (BUTTON_BEVEL, LIP)
        };
        painter.rect(x, y, w, h, if enabled { FACE } else { WELL });
        painter.rect(x, y, w, 1.5 * painter.ui, top);
        painter.rect(x, y + h - 1.5 * painter.ui, w, 1.5 * painter.ui, bottom);
        let size = Painter::fitted(label, 3.4 * painter.ui, w - 8.0 * painter.ui);
        let color = if enabled { ON_FACE } else { MUTED };
        painter.text_centered(x + w / 2.0, y + (h - size) / 2.0, label, size, color);
    }

    /// A row of a stacked card: the label on the left, a note or version on the right.
    fn paint_row(
        &mut self,
        painter: &mut Painter,
        area: Rect,
        label: &str,
        note: &str,
        act: Option<Act>,
        accent: bool,
    ) {
        if let Some(act) = act {
            self.hits.push((area, act));
        }
        painter.frame(area, PANEL_RAISED, OUTLINE);
        painter.rect(area.x, area.y, 1.5 * painter.ui, area.h, LIP);
        let size = Painter::fitted(label, 2.6 * painter.ui, area.w * 0.62);
        painter.text(
            area.x + 5.0 * painter.ui,
            area.y + (area.h - size) / 2.0,
            label,
            size,
            if accent { ACCENT } else { TEXT },
        );
        if !note.is_empty() {
            let note_size = Painter::fitted(note, 2.4 * painter.ui, area.w * 0.34);
            let width = Painter::text_width(note, note_size);
            painter.text(
                area.x + area.w - 5.0 * painter.ui - width,
                area.y + (area.h - note_size) / 2.0,
                note,
                note_size,
                MUTED,
            );
        }
    }

    fn paint_home(&mut self, painter: &mut Painter) {
        let (w, h, ui) = (painter.width, painter.height, painter.ui);
        // The top bar, as on the desktop launcher: the wordmark on the left, the build on the
        // right, a rule under both.
        let bar = 13.0 * ui;
        painter.rect(0.0, 0.0, w, bar, SIDE);
        painter.rect(0.0, bar - 1.5 * ui, w, 1.5 * ui, OUTLINE);
        let title_size = Painter::fitted("MORIZEN", 4.2 * ui, w * 0.55);
        painter.text(
            5.0 * ui,
            (bar - title_size) / 2.0,
            "MORIZEN",
            title_size,
            TEXT,
        );
        let version = format!("v{}", update::VERSION);
        let version_size = 2.4 * ui;
        let version_width = Painter::text_width(&version, version_size);
        painter.text(
            w - 5.0 * ui - version_width,
            (bar - version_size) / 2.0,
            &version,
            version_size,
            MUTED,
        );

        // The status card: what the app is doing, and a progress bar when it knows the size.
        let card_top = bar + 4.0 * ui;
        let card = Rect::new(w * 0.05, card_top, w * 0.90, (h * 0.26).max(26.0 * ui));
        painter.rect(card.x, card.y + card.h, card.w, 1.5 * ui, LIP);
        painter.frame(card, PANEL, OUTLINE);
        painter.rect(card.x, card.y, card.w, 1.5 * ui, BEVEL);
        let size = 2.5 * ui;
        let mut y = card.y + 5.0 * ui;
        for line in Painter::wrap(&self.status, size, card.w - 10.0 * ui)
            .into_iter()
            .take(6)
        {
            painter.text(card.x + 5.0 * ui, y, &line, size, TEXT);
            y += size * 1.5;
        }
        if let Some(progress) = &self.progress {
            y += 2.0 * ui;
            let bar_area = Rect::new(card.x + 5.0 * ui, y, card.w - 10.0 * ui, 3.0 * ui);
            painter.frame(bar_area, BACKGROUND, OUTLINE);
            if progress.phase == Phase::Client {
                // One large file: show a block moving along the bar so a long download on a
                // phone clearly still works.
                let t = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|elapsed| (elapsed.as_millis() % 1500) as f32 / 1500.0)
                    .unwrap_or(0.0);
                let width = (bar_area.w - 2.0) * 0.25;
                painter.rect(
                    bar_area.x + 1.0 + (bar_area.w - 2.0 - width) * t,
                    bar_area.y + 1.0,
                    width,
                    bar_area.h - 2.0,
                    ACCENT,
                );
            } else {
                let fraction = if progress.total == 0 {
                    0.0
                } else {
                    (progress.done as f32 / progress.total as f32).clamp(0.0, 1.0)
                };
                painter.rect(
                    bar_area.x + 1.0,
                    bar_area.y + 1.0,
                    (bar_area.w - 2.0) * fraction,
                    bar_area.h - 2.0,
                    ACCENT,
                );
            }
            y += 5.0 * ui;
            let label = match progress.phase {
                Phase::Assets => format!("ASSETS {}/{}", progress.done, progress.total),
                Phase::Client => "CLIENT JAR (large file, this can take a few minutes)".to_owned(),
                Phase::Manifest => "VERSION MANIFEST".to_owned(),
                Phase::Version => "VERSION FILE".to_owned(),
                Phase::AssetIndex => "ASSET INDEX".to_owned(),
                Phase::Update => {
                    let mb = progress.total.max(1) as f32 / (1024.0 * 1024.0);
                    format!(
                        "UPDATE {:.1} OF {:.1} MB",
                        progress.done as f32 / (1024.0 * 1024.0),
                        mb
                    )
                }
            };
            painter.text(card.x + 5.0 * ui, y, &label, 2.2 * ui, MUTED);
        }

        let bw = w * 0.78;
        let bh = 10.0 * ui;
        let bx = (w - bw) / 2.0;
        let gap = 2.5 * ui;
        let mut y = (card.y + card.h + 6.0 * ui).max(h * 0.53);
        let working = self.job.is_some() || self.search.is_some();
        let tap = |act: Act| if working { None } else { Some(act) };
        let prepared = Self::is_prepared(&self.paths.prepared);

        // The main action, on the gold face: Play once the game is there, the set-up before.
        if prepared {
            self.face_button(painter, bx, y, bw, bh, "PLAY", Act::Play, !working);
        } else {
            self.face_button(
                painter,
                bx,
                y,
                bw,
                bh,
                "DOWNLOAD & SET UP",
                Act::Download,
                self.paths.tables.is_some() && !working,
            );
        }
        y += bh + gap;

        // The secondary actions, as rows of one card.
        let row = 8.5 * ui;
        let rows = 3 + usize::from(prepared && !Self::has_sounds(&self.paths.prepared));
        let card = Rect::new(bx, y, bw, row * rows as f32);
        painter.frame(card, PANEL, OUTLINE);
        let mut ry = y;
        if prepared && !Self::has_sounds(&self.paths.prepared) {
            self.paint_row(
                painter,
                Rect::new(bx, ry, bw, row),
                "DOWNLOAD SOUNDS",
                "360 MB",
                tap(Act::Sounds),
                false,
            );
            ry += row;
        }
        self.paint_row(
            painter,
            Rect::new(bx, ry, bw, row),
            "TOUCH CONTROLS",
            "",
            tap(Act::Controls),
            false,
        );
        ry += row;
        self.paint_row(
            painter,
            Rect::new(bx, ry, bw, row),
            "MODS",
            "ADD OR TOGGLE",
            tap(Act::Mods),
            false,
        );
        ry += row;
        if prepared {
            let name = self.name.to_ascii_uppercase();
            self.paint_row(
                painter,
                Rect::new(bx, ry, bw, row),
                "PLAYER NAME",
                &name,
                tap(Act::Name),
                false,
            );
        } else {
            self.paint_row(
                painter,
                Rect::new(bx, ry, bw, row),
                "SEARCH DEVICE",
                "26.3",
                tap(Act::Search),
                false,
            );
        }
        y += card.h + gap;

        // The update row: only when GitHub has something newer, and always tappable to finish an
        // already-downloaded release.
        if let Some(release) = &self.newer {
            let ready = self
                .update_path(&release.version)
                .is_some_and(|apk| apk.is_file());
            let (label, note) = if ready {
                ("INSTALL UPDATE", release.version.clone())
            } else if self.job.is_some() {
                ("DOWNLOADING UPDATE", release.version.clone())
            } else {
                ("UPDATE AVAILABLE", release.version.clone())
            };
            self.paint_row(
                painter,
                Rect::new(bx, y, bw, 9.0 * ui),
                label,
                &note,
                tap(Act::Update),
                true,
            );
        }
    }

    fn paint_controls(&mut self, painter: &mut Painter) {
        let (w, h, ui) = (painter.width, painter.height, painter.ui);
        let rows: [[(&str, Act); 5]; 2] = [
            [
                ("BACK", Act::Back),
                ("SIZE -", Act::SizeDown),
                ("SIZE +", Act::SizeUp),
                ("ALPHA -", Act::AlphaDown),
                ("ALPHA +", Act::AlphaUp),
            ],
            [
                ("LOOK -", Act::SensDown),
                ("LOOK +", Act::SensUp),
                ("ADD KEY", Act::AddKey),
                ("REMOVE", Act::RemoveKey),
                ("RESET", Act::Reset),
            ],
        ];
        let bh = 8.0 * ui;
        let gap = 1.2 * ui;
        let bar = Rect::new(0.0, 0.0, w, 2.0 * bh + 3.0 * gap);
        painter.rect(bar.x, bar.y, bar.w, bar.h, PANEL);
        for (row, entries) in rows.into_iter().enumerate() {
            let n = entries.len() as f32;
            let bw = (w - 2.0 * ui - gap * (n - 1.0)) / n;
            let mut x = ui;
            let y = gap + row as f32 * (bh + gap);
            for (label, act) in entries {
                self.button(painter, x, y, bw, bh, label, act, true);
                x += bw + gap;
            }
        }

        let selected = self
            .selected
            .as_deref()
            .and_then(|id| self.layout.buttons.iter().find(|button| button.id == id));
        let hint = match selected {
            Some(button) => format!(
                "{} SELECTED  SIZE {:.2}  DRAG TO MOVE",
                button.label, button.size
            ),
            None => format!(
                "DRAG A BUTTON TO MOVE IT.  WHOLE LAYOUT {:.2}  ALPHA {:.2}  LOOK {:.2}",
                self.layout.scale, self.layout.opacity, self.layout.look_sensitivity
            ),
        };
        painter.text(ui, bar.h + gap, &hint, 2.2 * ui, MUTED);

        let screen = [w, h];
        let bounds = self.layout.buttons.iter().map(|button| {
            (
                button.id.clone(),
                button.label.clone(),
                button.bounds(screen, self.layout.scale),
            )
        });
        for (id, label, [bx, by, bw, bh]) in bounds.collect::<Vec<_>>() {
            let selected = self.selected.as_deref() == Some(id.as_str());
            painter.frame(
                Rect::new(bx, by, bw, bh),
                if selected {
                    [0.33, 0.27, 0.15, 0.85]
                } else {
                    [0.08, 0.09, 0.12, 0.75]
                },
                if selected { ACCENT } else { LINE },
            );
            let size = Painter::fitted(&label, 2.4 * ui, bw - 4.0);
            painter.text_centered(bx + bw / 2.0, by + (bh - size) / 2.0, &label, size, TEXT);
        }
    }

    fn draw(&mut self) {
        let (width, height) = match self.gfx.as_ref() {
            Some(gfx) => (gfx.width(), gfx.height()),
            None => return,
        };
        let mut painter = Painter::new(width as f32, height as f32);
        painter.clear(BACKGROUND);
        self.hits.clear();
        match self.page {
            Page::Home => self.paint_home(&mut painter),
            Page::Controls => self.paint_controls(&mut painter),
            Page::Mods => self.paint_mods(&mut painter),
            Page::Import => self.paint_import(&mut painter),
        }
        if let Some(gfx) = self.gfx.as_mut() {
            gfx.draw(&painter);
        }
    }

    fn touch(&mut self, id: u64, phase: TouchPhase, at: [f32; 2]) {
        match phase {
            TouchPhase::Started => {
                let hit = self
                    .hits
                    .iter()
                    .rev()
                    .find(|(rect, _)| rect.contains(at))
                    .map(|(_, act)| *act);
                if let Some(act) = hit {
                    self.activate(act);
                    return;
                }
                let layout_hit = if self.page == Page::Controls {
                    self.layout.hit(at, self.screen()).map(|b| b.id.clone())
                } else {
                    None
                };
                if let Some(button) = layout_hit {
                    self.selected = Some(button.clone());
                    self.drag = Some((id, button));
                    self.needs_redraw = true;
                }
            }
            TouchPhase::Moved => {
                if let Some((finger, button)) = self.drag.clone()
                    && finger == id
                {
                    let screen = self.screen();
                    let x = at[0] / screen[0];
                    let y = at[1] / screen[1];
                    if self.layout.move_button(&button, x, y) {
                        self.needs_redraw = true;
                    }
                }
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                if self.drag.take().is_some() {
                    self.save_layout();
                }
            }
        }
    }

    fn screen(&self) -> [f32; 2] {
        self.gfx
            .as_ref()
            .map(|gfx| [gfx.width() as f32, gfx.height() as f32])
            .unwrap_or([1.0, 1.0])
    }

    /// Where the import browser and the export start: this app's external files folder, which a
    /// USB cable can put mods into, else the game's own folder.
    fn start_folder(&self) -> PathBuf {
        self.paths
            .external
            .clone()
            .unwrap_or_else(|| self.paths.game.clone())
    }

    /// The top bar the Home screen has: the title on the left, the version on the right.
    fn header(&self, painter: &mut Painter, title: &str) {
        let (w, ui) = (painter.width, painter.ui);
        let bar = 13.0 * ui;
        painter.rect(0.0, 0.0, w, bar, SIDE);
        painter.rect(0.0, bar - 1.5 * ui, w, 1.5 * ui, OUTLINE);
        let size = Painter::fitted(title, 4.2 * ui, w * 0.55);
        painter.text(5.0 * ui, (bar - size) / 2.0, title, size, TEXT);
        let version = format!("v{}", update::VERSION);
        let version_size = 2.4 * ui;
        let version_width = Painter::text_width(&version, version_size);
        painter.text(
            w - 5.0 * ui - version_width,
            (bar - version_size) / 2.0,
            &version,
            version_size,
            MUTED,
        );
    }

    /// A line of buttons across the screen, evenly spaced.
    fn button_row(&mut self, painter: &mut Painter, y: f32, h: f32, entries: &[(&str, Act)]) {
        let (w, ui) = (painter.width, painter.ui);
        let gap = 1.2 * ui;
        let n = entries.len() as f32;
        let bw = (w - 2.0 * ui - gap * (n - 1.0)) / n;
        let mut x = ui;
        for (label, act) in entries {
            self.button(painter, x, y, bw, h, label, *act, true);
            x += bw + gap;
        }
    }

    /// What the Mods page says under its title: the mod files that can't run, if any.
    fn mods_note(rows: &[mods::Row]) -> String {
        let broken: Vec<&mods::Row> = rows.iter().filter(|m| m.problem.is_some()).collect();
        match broken.len() {
            0 => "Tap a mod to turn it on or off. Mods load the next time the game starts."
                .to_owned(),
            1 => format!(
                "{} can't run: {}",
                broken[0].title,
                broken[0].problem.as_deref().unwrap_or_default()
            ),
            n => format!(
                "{n} mod files can't run; the first is {}: {}",
                broken[0].title,
                broken[0].problem.as_deref().unwrap_or_default()
            ),
        }
    }

    fn paint_mods(&mut self, painter: &mut Painter) {
        let (w, h, ui) = (painter.width, painter.height, painter.ui);
        self.header(painter, "MODS");
        // The note, wrapped to two lines.
        let mut y = 15.5 * ui;
        for line in Painter::wrap(&self.status, 2.3 * ui, w - 10.0 * ui)
            .into_iter()
            .take(2)
        {
            painter.text(5.0 * ui, y, &line, 2.3 * ui, MUTED);
            y += 3.3 * ui;
        }
        // Two rows of buttons at the bottom leave the middle for the list.
        let (bh, gap) = (8.0 * ui, 1.2 * ui);
        let bottom = h - 2.0 * bh - gap - 2.0 * ui;
        let (row, rgap) = (7.2 * ui, 1.0 * ui);
        let top = (y + 1.2 * ui).max(19.0 * ui);
        let visible = (((bottom - top) + rgap) / (row + rgap)).floor().max(1.0) as usize;
        let per = visible.min(ROWS_PER_PAGE);
        let pages = self.mods.len().div_ceil(per).max(1);
        self.mods_page = self.mods_page.min(pages - 1);
        let start = self.mods_page * per;
        if self.mods.is_empty() {
            painter.text(
                5.0 * ui,
                top + 2.0 * ui,
                "No mods yet: tap ADD MOD to import a .hmod.",
                2.4 * ui,
                MUTED,
            );
        }
        let items: Vec<(usize, String, bool, bool)> = (0..per)
            .filter_map(|k| {
                let i = start + k;
                self.mods
                    .get(i)
                    .map(|m| (i, m.title.clone(), m.on, m.problem.is_some()))
            })
            .collect();
        for (k, (index, title, on, broken)) in items.into_iter().enumerate() {
            let area = Rect::new(5.0 * ui, top + k as f32 * (row + rgap), w - 10.0 * ui, row);
            let note = if broken {
                "CAN'T RUN"
            } else if on {
                "ON"
            } else {
                "OFF"
            };
            self.paint_row(painter, area, &title, note, Some(Act::ToggleMod(index)), on);
        }
        if pages > 1 {
            let label = format!("PAGE {} OF {pages}", self.mods_page + 1);
            painter.text_centered(w / 2.0, bottom - 3.2 * ui, &label, 2.2 * ui, MUTED);
        }
        self.button_row(
            painter,
            bottom,
            bh,
            &[
                ("BACK", Act::Back),
                ("ADD MOD", Act::AddMod),
                ("EXPORT", Act::ExportMods),
            ],
        );
        self.button_row(
            painter,
            bottom + bh + gap,
            bh,
            &[("PREV", Act::PrevPage), ("NEXT", Act::NextPage)],
        );
    }

    fn paint_import(&mut self, painter: &mut Painter) {
        let (w, h, ui) = (painter.width, painter.height, painter.ui);
        self.header(painter, "ADD MOD");
        let mut y = 15.5 * ui;
        // Where the browser is, then what the last tap said.
        if let Some(browse) = &self.browse {
            let folder = browse.dir.to_string_lossy().into_owned();
            for line in Painter::wrap(&folder, 2.2 * ui, w - 10.0 * ui)
                .into_iter()
                .take(2)
            {
                painter.text(5.0 * ui, y, &line, 2.2 * ui, TEXT);
                y += 3.1 * ui;
            }
        }
        for line in Painter::wrap(&self.status, 2.2 * ui, w - 10.0 * ui)
            .into_iter()
            .take(2)
        {
            painter.text(5.0 * ui, y, &line, 2.2 * ui, MUTED);
            y += 3.1 * ui;
        }
        let (bh, gap) = (8.0 * ui, 1.2 * ui);
        let bottom = h - 2.0 * bh - gap - 2.0 * ui;
        let (row, rgap) = (7.2 * ui, 1.0 * ui);
        let top = (y + 1.2 * ui).max(23.0 * ui);
        let visible = (((bottom - top) + rgap) / (row + rgap)).floor().max(1.0) as usize;
        let per = visible.min(ROWS_PER_PAGE);
        let (mut entries, mut page, mut pages, mut empty) = (Vec::new(), 0, 1, false);
        if let Some(browse) = &mut self.browse {
            pages = browse.pages(per);
            browse.page = browse.page.min(pages - 1);
            page = browse.page;
            let start = page * per;
            empty = browse.entries.is_empty();
            entries = browse
                .entries
                .iter()
                .enumerate()
                .skip(start)
                .take(per)
                .map(|(i, e)| (i, e.name.clone(), e.folder))
                .collect();
        }
        if empty {
            painter.text(
                5.0 * ui,
                top + 2.0 * ui,
                "Nothing to import here. Go up, or copy a .hmod into this folder.",
                2.3 * ui,
                MUTED,
            );
        }
        for (k, (i, name, folder)) in entries.into_iter().enumerate() {
            let area = Rect::new(5.0 * ui, top + k as f32 * (row + rgap), w - 10.0 * ui, row);
            let note = if folder {
                "FOLDER"
            } else if name.to_ascii_lowercase().ends_with(".zip") {
                "ZIP OF MODS"
            } else {
                "MOD"
            };
            self.paint_row(painter, area, &name, note, Some(Act::Open(i)), false);
        }
        if pages > 1 {
            let label = format!("PAGE {} OF {pages}", page + 1);
            painter.text_centered(w / 2.0, bottom - 3.2 * ui, &label, 2.2 * ui, MUTED);
        }
        self.button_row(
            painter,
            bottom,
            bh,
            &[
                ("BACK", Act::Back),
                ("UP", Act::Up),
                ("START", Act::BrowseStart),
                ("DOWNLOADS", Act::Downloads),
            ],
        );
        self.button_row(
            painter,
            bottom + bh + gap,
            bh,
            &[("PREV", Act::PrevPage), ("NEXT", Act::NextPage)],
        );
    }
}

/// The one tap, on a background thread: Mojang's files (each checked against the SHA-1 Mojang
/// publishes), then the Rust edition's tables, then the world generator built from the client
/// JAR. Every step keeps files that already match, so a second tap resumes rather than repeats.
fn setup_files(
    paths: &Paths,
    tables_zip: &Path,
    stage: &dyn Fn(&str),
    progress: &(dyn Fn(Progress) + Sync),
) -> Result<String, String> {
    let root = &paths.prepared;
    stage(&format!("Downloading Minecraft {VERSION} from Mojang…"));
    let downloaded = manifest::download(VERSION, root, progress)?;
    stage("Unpacking Mojang's client…");
    let (files, assets) = manifest::extract_raw(&downloaded, root)?;
    stage("Installing the Rust edition's tables and world generator…");
    let tables = crate::tables::install(tables_zip, root, &downloaded.client_jar, &|line| {
        log::info!("Morizen: {line}");
    })?;
    Ok(format!(
        "Minecraft {VERSION} is ready ({files} client files, {assets} assets, {tables} Rust edition \
         tables). Tap PLAY.{}",
        if Shell::has_sounds(root) {
            ""
        } else {
            " Sound effects are not installed: tap DOWNLOAD SOUNDS."
        }
    ))
}

/// The sound effects and music (about 360 MB), installed into the prepared root's `assets/`.
fn sounds_files(
    root: &Path,
    stage: &dyn Fn(&str),
    progress: &(dyn Fn(Progress) + Sync),
) -> Result<String, String> {
    stage("Downloading sound effects and music…");
    let files = manifest::download_sounds(VERSION, root, progress)?;
    stage("Installing the sounds…");
    let index = manifest::asset_index_path(root, VERSION)?;
    let installed = manifest::materialise_assets(root, &index, root)?;
    Ok(format!(
        "Sound effects and music are installed ({files} files, {installed} assets ready). Tap PLAY."
    ))
}

impl ApplicationHandler for Shell {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let window = match event_loop.create_window(
            Window::default_attributes()
                .with_title("Morizen")
                .with_transparent(false),
        ) {
            Ok(window) => Arc::new(window),
            Err(error) => {
                log::error!("could not open Morizen's window: {error}");
                event_loop.exit();
                return;
            }
        };
        match Gfx::new(window.clone()) {
            Ok(gfx) => self.gfx = Some(gfx),
            Err(error) => {
                log::error!("could not start Morizen's drawing: {error}");
                event_loop.exit();
                return;
            }
        }
        if let Some(size) = self.gfx.as_ref() {
            log::info!("Morizen shell {}x{}", size.width(), size.height());
        }
        self.window = Some(window);
        self.needs_redraw = true;
        if !self.auto_started {
            self.auto_started = true;
            self.finish_existing_download();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::Resized(size) => {
                if let Some(gfx) = self.gfx.as_mut() {
                    gfx.resize(size.width, size.height);
                }
                self.needs_redraw = true;
            }
            WindowEvent::RedrawRequested => self.draw(),
            WindowEvent::Touch(touch) => {
                let at = [touch.location.x as f32, touch.location.y as f32];
                self.touch(touch.id, touch.phase, at);
            }
            WindowEvent::Ime(Ime::Commit(text)) => self.commit_edit(&text),
            WindowEvent::Ime(Ime::Enabled) => {}
            WindowEvent::Ime(Ime::Disabled) => self.editing = None,
            WindowEvent::CloseRequested => {
                self.save_layout();
                event_loop.exit();
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.poll_job();
        self.poll_search();
        self.poll_update();
        if !self.checked_update {
            self.checked_update = true;
            self.check_update();
        }
        if self.job.is_some() {
            // The moving block on a single large download needs frames to move.
            self.needs_redraw = true;
        }
        event_loop.set_control_flow(if self.job.is_some() || self.search.is_some() {
            ControlFlow::Poll
        } else if self.update_check.is_some() {
            // A short, cheap wait: the release check's thread has no way to wake this loop.
            ControlFlow::WaitUntil(
                std::time::Instant::now() + std::time::Duration::from_millis(250),
            )
        } else {
            ControlFlow::Wait
        });
        if self.needs_redraw {
            if let Some(window) = &self.window {
                window.request_redraw();
            }
            self.needs_redraw = false;
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.save_layout();
    }
}

/// The process's only winit handler: Morizen's own screen until the player taps Play, then the
/// game. Both live on the one event loop winit allows per process; the shell's window and surface
/// are dropped before the game creates its own on the same native window.
#[allow(clippy::large_enum_variant)]
pub enum Stage {
    Shell(Shell),
    Game(horizon_client::game::AndroidGame),
}

impl ApplicationHandler for Stage {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        match self {
            Stage::Shell(shell) => shell.resumed(event_loop),
            Stage::Game(game) => game.resumed(event_loop),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        match self {
            Stage::Shell(shell) => shell.window_event(event_loop, id, event),
            Stage::Game(game) => game.window_event(event_loop, id, event),
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if let Stage::Game(game) = self {
            game.about_to_wait(event_loop);
            return;
        }
        let launch = match self {
            Stage::Shell(shell) => {
                shell.about_to_wait(event_loop);
                shell.launch
            }
            Stage::Game(_) => false,
        };
        if !launch {
            return;
        }
        let request = match self {
            Stage::Shell(shell) => Some((shell.paths.prepared.clone(), shell.name.clone())),
            Stage::Game(_) => None,
        };
        let Some((resources, name)) = request else {
            return;
        };
        // The game's own launch checks run here; the shell stays in charge if they refuse.
        match horizon_client::game::AndroidGame::start(resources, name) {
            Ok(game) => *self = Stage::Game(game),
            Err(error) => {
                if let Stage::Shell(shell) = self {
                    shell.launch = false;
                    shell.status = format!("Could not start the game: {error}");
                    shell.needs_redraw = true;
                }
                return;
            }
        }
        if let Stage::Game(game) = self {
            game.resumed(event_loop);
            game.about_to_wait(event_loop);
        }
    }

    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        match self {
            Stage::Shell(shell) => shell.exiting(event_loop),
            Stage::Game(game) => game.exiting(event_loop),
        }
    }
}

/// Reads the build's `tables.zip` out of the APK's assets into the app's data folder, once.
#[cfg(target_os = "android")]
fn bundled_tables(
    app: &winit::platform::android::activity::AndroidApp,
    data: &Path,
) -> Option<PathBuf> {
    use std::ffi::CString;
    // The build's workflow prepared tables with `horizon-prepare` and packed them beside the
    // libraries; they are read out of the APK once into the app's own data folder, where `zip`
    // and the game can seek in them.
    let name = CString::new("tables.zip").ok()?;
    let manager = app.asset_manager();
    let mut asset = manager.open(&name)?;
    let path = data.join("tables.zip");
    let length = asset.length() as u64;
    if std::fs::metadata(&path).is_ok_and(|meta| meta.len() == length) {
        return Some(path);
    }
    match std::fs::File::create(&path) {
        Ok(mut file) => match std::io::copy(&mut asset, &mut file) {
            Ok(_) => Some(path),
            Err(error) => {
                log::warn!("Morizen: could not read the bundled tables: {error}");
                None
            }
        },
        Err(error) => {
            log::warn!("Morizen: could not write {}: {error}", path.display());
            None
        }
    }
}

/// Opens Morizen's screen and runs the app until its window closes. The game, once started, takes
/// over the same event loop.
#[cfg(target_os = "android")]
pub fn run(app: winit::platform::android::activity::AndroidApp) -> Result<(), String> {
    use winit::platform::android::EventLoopBuilderExtAndroid;
    let data = app
        .internal_data_path()
        .ok_or("Android did not provide an app data folder.")?;
    let downloaded = data.join("prepared").join(VERSION);
    // A folder prepared on a computer wins when it is complete; without one the app prepares its
    // own root here.
    let external = app.external_data_path();
    let imported = external
        .as_ref()
        .map(|dir| dir.join("prepared").join(VERSION));
    let prepared = match &imported {
        Some(folder) if folder.join(MANIFEST).is_file() => folder.clone(),
        _ => downloaded,
    };
    // Shared storage and app data folders a downloaded or copied 26.3 can plausibly live in. The
    // previous package name is here too: an older build's files may still be on the device.
    let mut search = Vec::new();
    if let Some(dir) = &external {
        search.push(dir.join("prepared"));
        search.push(dir.clone());
    }
    for base in ["/sdcard", "/storage/emulated/0"] {
        let base = PathBuf::from(base);
        for name in [
            "Download",
            "Documents",
            "Morizen",
            "morizen",
            "horizon-client",
            "games",
        ] {
            search.push(base.join(name));
        }
        for package in ["com.morizen.app", "dev.morizen.mobile"] {
            search.push(
                base.join("Android/data")
                    .join(package)
                    .join("files/prepared"),
            );
            search.push(base.join("Android/data").join(package).join("files"));
        }
    }
    for package in ["com.morizen.app", "dev.morizen.mobile"] {
        search.push(
            PathBuf::from("/data/user/0")
                .join(package)
                .join("files/prepared"),
        );
    }
    // Removable cards mount under /storage/<id>; look for the usual folders beside that mount.
    if let Ok(cards) = std::fs::read_dir("/storage") {
        for card in cards.flatten() {
            let base = card.path();
            for name in ["Download", "Documents", "Morizen", "horizon-client"] {
                search.push(base.join(name));
            }
        }
    }
    let paths = Paths {
        game: data.join("game"),
        prepared,
        imported,
        search,
        tables: bundled_tables(&app, &data),
        external: external.clone(),
    };
    for folder in [
        Some(&paths.game),
        Some(&paths.prepared),
        paths.imported.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    }
    std::env::set_current_dir(&paths.game).map_err(|e| format!("{}: {e}", paths.game.display()))?;
    install::remember(&app);
    let mut stage = Stage::Shell(Shell::new(paths));
    let event_loop = winit::event_loop::EventLoop::builder()
        .with_android_app(app)
        .build()
        .map_err(|e| e.to_string())?;
    event_loop.set_control_flow(ControlFlow::Wait);
    event_loop
        .run_app(&mut stage)
        .map_err(|e| format!("Morizen stopped: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A prepared folder copied in a desktop checkout's layout, under Download, is adopted on
    /// startup even though it is a few levels deep; the game then launches from that root.
    #[test]
    fn finds_a_prepared_folder_in_a_nested_search_root() {
        let dir = std::env::temp_dir().join(format!(
            "morizen-shell-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let root = dir
            .join("Download")
            .join("Morizen")
            .join(".local")
            .join("horizon-client")
            .join(VERSION);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(MANIFEST), b"{}").unwrap();
        let paths = Paths {
            game: dir.join("game"),
            prepared: dir.join("nothing-here"),
            imported: None,
            search: vec![dir.join("Download")],
            tables: None,
            external: None,
        };
        let shell = Shell::new(paths);
        assert_eq!(shell.paths.prepared, root);
        assert!(shell.status.contains("Tap PLAY"), "{}", shell.status);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A thorough search that finds nothing says so, instead of repeating the same set-up text
    /// (which made the button look dead).
    #[test]
    fn a_finished_search_reports_that_nothing_was_found() {
        let dir = std::env::temp_dir().join(format!("morizen-shell-none-{}", std::process::id()));
        let paths = Paths {
            game: dir.join("game"),
            prepared: dir.join("prepared").join(VERSION),
            imported: None,
            search: vec![dir.join("Download")],
            tables: Some(dir.join("tables.zip")),
            external: None,
        };
        let mut shell = Shell::new(paths);
        let (sender, receiver) = channel();
        sender.send(None).unwrap();
        shell.search = Some(receiver);
        shell.poll_search();
        assert!(shell.search.is_none());
        assert!(shell.status.contains("No prepared"), "{}", shell.status);
        assert!(
            shell.status.contains("DOWNLOAD & SET UP"),
            "{}",
            shell.status
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Raw Mojang files are reported as downloaded but unprepared, not as absent.
    #[test]
    fn reports_a_raw_download_as_unprepared() {
        let dir = std::env::temp_dir().join(format!("morizen-shell-raw-{}", std::process::id()));
        let prepared = dir.join("prepared").join(VERSION);
        std::fs::create_dir_all(prepared.join("assets").join("indexes")).unwrap();
        let paths = Paths {
            game: dir.join("game"),
            prepared: prepared.clone(),
            imported: Some(dir.join("external").join(VERSION)),
            search: Vec::new(),
            tables: Some(dir.join("tables.zip")),
            external: None,
        };
        let shell = Shell::new(paths);
        assert_eq!(shell.paths.prepared, prepared);
        assert!(
            shell.status.contains("are on this device"),
            "{}",
            shell.status
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
