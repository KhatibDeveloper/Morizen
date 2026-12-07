//! The Mods screen's file work: what is installed in the game's `horizon-mods` folder, turning a
//! mod on or off, importing a `.hmod` (or a zip of them) with a check before it lands, and
//! exporting the folder as one zip. `shell.rs` draws it; everything here also builds and is
//! tested on a desktop, where the phone's screens cannot run.
use horizon_client::mod_list::{self, Installed, ModList};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// The game's mods folder (`horizon-mods` beside `options.txt`).
pub fn folder(game: &Path) -> PathBuf {
    game.join(mod_list::DIR)
}

/// One row of the Mods screen.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// The mod's file or folder name in `horizon-mods`.
    pub file: String,
    /// `Name 1.0` from its manifest, or the file name when that can't be read.
    pub title: String,
    pub description: String,
    /// Whether the game will load it.
    pub on: bool,
    /// Why it can't run, when it can't.
    pub problem: Option<String>,
}

/// The installed mods and the on/off list behind them, in one unreadable folder's order
/// (`horizon_mods::find`). Also creates the folder, so the Add Mod button has somewhere to put
/// the first one.
pub fn scan(game: &Path) -> Vec<Row> {
    let folder = folder(game);
    let _ = fs::create_dir_all(&folder);
    let mut list = ModList::load(game);
    let mut rows = Vec::new();
    list.installed.clear();
    for path in horizon_mods::find(&folder) {
        let file = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        match horizon_mods::Package::read(&path) {
            Ok(package) => {
                let m = &package.manifest;
                // Code mods are WebAssembly, which this build does not run; a content mod
                // (blocks, items, data) loads.
                let problem = package
                    .wasm
                    .is_some()
                    .then(|| "A code mod: this build runs content mods only".to_owned());
                list.installed.push(Installed {
                    id: m.id.clone(),
                    title: format!("{} {}", m.name, m.version),
                    description: m.description.clone(),
                    problem: problem.clone(),
                    dev: false,
                    native: None,
                });
                rows.push(Row {
                    file,
                    title: format!("{} {}", m.name, m.version),
                    description: m.description.clone(),
                    on: false,
                    problem,
                });
            }
            Err(e) => {
                list.installed.push(Installed {
                    id: file.clone(),
                    title: file.clone(),
                    description: String::new(),
                    problem: Some(format!("Can't be read: {e}")),
                    dev: false,
                    native: None,
                });
                rows.push(Row {
                    title: file.clone(),
                    description: String::new(),
                    on: false,
                    problem: Some(format!("Can't be read: {e}")),
                    file,
                });
            }
        }
    }
    for (i, row) in rows.iter_mut().enumerate() {
        row.on = list.is_on(i);
    }
    rows
}

/// Turns mod `file` on or off and saves the choice in `horizon-mods.txt`, as the game's own Mods
/// page does. Returns its new state.
pub fn toggle(game: &Path, file: &str) -> Result<bool, String> {
    let rows = scan(game);
    let index = rows
        .iter()
        .position(|row| row.file == file)
        .ok_or_else(|| format!("{file} is no longer in the mods folder."))?;
    let mut list = ModList::load(game);
    list.installed = installed_list(game);
    list.toggle(index);
    list.save(game);
    Ok(list.is_on(index))
}

/// The installed list alone (manifests read once more), in the folder's order.
fn installed_list(game: &Path) -> Vec<Installed> {
    let folder = folder(game);
    horizon_mods::find(&folder)
        .into_iter()
        .map(|path| {
            let file = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            match horizon_mods::Package::read(&path) {
                Ok(package) => {
                    let m = &package.manifest;
                    Installed {
                        id: m.id.clone(),
                        title: format!("{} {}", m.name, m.version),
                        description: m.description.clone(),
                        problem: None,
                        dev: false,
                        native: None,
                    }
                }
                Err(e) => Installed {
                    id: file.clone(),
                    title: file,
                    description: String::new(),
                    problem: Some(format!("Can't be read: {e}")),
                    dev: false,
                    native: None,
                },
            }
        })
        .collect()
}

/// Imports `src` into the game's mods folder: a `.hmod` after checking it is a Horizon mod, or a
/// `.zip` of `.hmod` files, each checked the same way. Nothing invalid is left behind. Returns
/// what to tell the player.
pub fn import(game: &Path, src: &Path) -> Result<String, String> {
    let folder = folder(game);
    fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let extension = src
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "hmod" => {
            let name = src
                .file_name()
                .ok_or_else(|| "That file has no name.".to_owned())?;
            import_one(src, &folder.join(name))
        }
        "zip" => import_zip(src, &folder),
        _ => Err(format!(
            "{} is not a mod: pick a .hmod file, or a .zip of them.",
            src.file_name().unwrap_or_default().to_string_lossy()
        )),
    }
}

/// Checks `src` and copies it to `to`.
fn import_one(src: &Path, to: &Path) -> Result<String, String> {
    let package =
        horizon_mods::Package::read(src).map_err(|e| format!("That isn't a Horizon mod: {e}"))?;
    let m = &package.manifest;
    fs::copy(src, to).map_err(|e| format!("Couldn't copy it into the mods folder: {e}"))?;
    Ok(format!(
        "Added {} {}. Turn it on in this list.",
        m.name, m.version
    ))
}

/// Extracts every `.hmod` a zip holds (at any depth), keeping only the ones that check out.
fn import_zip(src: &Path, folder: &Path) -> Result<String, String> {
    let file = fs::File::open(src).map_err(|e| format!("{}: {e}", src.display()))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("That isn't a zip: {e}"))?;
    let (mut added, mut failed) = (Vec::new(), Vec::new());
    for i in 0..zip.len() {
        let mut entry = match zip.by_index(i) {
            Ok(entry) => entry,
            Err(e) => {
                failed.push(format!("entry {i}: {e}"));
                continue;
            }
        };
        let name = entry.name().to_owned();
        // A zip path may not escape the folder it is unpacked into.
        let base = Path::new(&name)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if entry.is_dir() || !name.to_ascii_lowercase().ends_with(".hmod") || base.is_empty() {
            continue;
        }
        let mut bytes = Vec::new();
        if let Err(e) = entry.read_to_end(&mut bytes) {
            failed.push(format!("{base}: {e}"));
            continue;
        }
        let staged = folder.join(format!(".import-{base}"));
        if let Err(e) = fs::write(&staged, &bytes) {
            failed.push(format!("{base}: {e}"));
            continue;
        }
        match import_one(&staged, &folder.join(&base)) {
            Ok(_) => {
                let _ = fs::remove_file(&staged);
                added.push(base);
            }
            Err(e) => {
                let _ = fs::remove_file(&staged);
                failed.push(format!("{base}: {e}"));
            }
        }
    }
    match (added.len(), failed.len()) {
        (0, 0) => Err("That zip holds no .hmod files.".to_owned()),
        (0, _) => Err(format!("Nothing could be added: {}", failed.join("; "))),
        (n, 0) => Ok(format!(
            "Added {n} mod{}: {}. Turn them on in this list.",
            if n == 1 { "" } else { "s" },
            added.join(", ")
        )),
        (n, _) => Ok(format!(
            "Added {n} mod{}. Skipped {}: {}",
            if n == 1 { "" } else { "s" },
            failed.len(),
            failed.join("; ")
        )),
    }
}

/// Writes every mod in the folder into one zip at `out` (one tap: hand a friend your whole
/// setup, or keep a backup). The mods' own saved data is left out.
pub fn export(game: &Path, out: &Path) -> Result<(PathBuf, usize), String> {
    let folder = folder(game);
    let mut files = Vec::new();
    collect(&folder, &folder, &mut files).map_err(|e| format!("{}: {e}", folder.display()))?;
    if files.is_empty() {
        return Err("There are no mods to export yet.".to_owned());
    }
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let file = fs::File::create(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    let count = files.len();
    for relative in &files {
        let bytes =
            fs::read(folder.join(relative)).map_err(|e| format!("{}: {e}", relative.display()))?;
        zip.start_file(relative.to_string_lossy(), options)
            .map_err(|e| e.to_string())?;
        zip.write_all(&bytes).map_err(|e| e.to_string())?;
    }
    zip.finish().map_err(|e| e.to_string())?;
    Ok((out.to_path_buf(), count))
}

/// Every file under `dir`, as paths relative to `root`, skipping the mods' data folder.
fn collect(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        if name == horizon_mods::manifest::STORAGE_DIR {
            continue;
        }
        if path.is_dir() {
            collect(root, &path, out)?;
        } else {
            out.push(path.strip_prefix(root).unwrap_or(&path).to_path_buf());
        }
    }
    out.sort();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = "id = \"test_mod\"\nname = \"Test Mod\"\nversion = \"1.0\"\napi = \"0.2\"\ncapabilities = [\"registries\"]\n";

    fn game(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("morizen-mods-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn hmod(path: &Path) {
        let bytes = horizon_mods::Package::write_files(MANIFEST, None, &[]).unwrap();
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn scans_imports_toggles_and_exports() {
        let game = game("scan");
        let source = game.join("Download");
        fs::create_dir_all(&source).unwrap();
        hmod(&source.join("Test Mod.hmod"));
        assert_eq!(
            import(&game, &source.join("Test Mod.hmod")).unwrap(),
            "Added Test Mod 1.0. Turn it on in this list."
        );
        let rows = scan(&game);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "Test Mod 1.0");
        assert!(!rows[0].on, "a new mod starts off");
        assert!(toggle(&game, "Test Mod.hmod").unwrap());
        assert!(scan(&game)[0].on);
        // The choice survives a reload.
        assert!(ModList::load(&game).enabled.contains("test_mod"));
        assert!(!toggle(&game, "Test Mod.hmod").unwrap());

        let out = game.join("export").join("mods.zip");
        let (path, count) = export(&game, &out).unwrap();
        assert_eq!(path, out);
        assert_eq!(count, 1);
        assert!(out.is_file());
        let _ = fs::remove_dir_all(&game);
    }

    #[test]
    fn a_file_that_is_not_a_mod_is_refused() {
        let game = game("bad");
        let bad = game.join("notes.hmod");
        fs::write(&bad, b"not a zip").unwrap();
        let e = import(&game, &bad).unwrap_err();
        assert!(e.starts_with("That isn't a Horizon mod:"), "{e}");
        assert!(horizon_mods::find(&folder(&game)).is_empty());
        let other = game.join("mod.jar");
        fs::write(&other, b"x").unwrap();
        assert!(import(&game, &other).unwrap_err().contains(".hmod"));
        let _ = fs::remove_dir_all(&game);
    }

    #[test]
    fn a_zip_of_mods_is_unpacked_and_each_one_checked() {
        let game = game("zip");
        let mut bytes = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut bytes));
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("mods/Test Mod.hmod", options).unwrap();
            let modbytes = horizon_mods::Package::write_files(MANIFEST, None, &[]).unwrap();
            zip.write_all(&modbytes).unwrap();
            zip.start_file("mods/broken.hmod", options).unwrap();
            zip.write_all(b"nope").unwrap();
            zip.start_file("readme.txt", options).unwrap();
            zip.write_all(b"hello").unwrap();
            zip.finish().unwrap();
        }
        let path = game.join("mods.zip");
        fs::write(&path, &bytes).unwrap();
        let message = import(&game, &path).unwrap();
        assert!(message.contains("Added 1 mod"), "{message}");
        assert!(message.contains("Skipped 1"), "{message}");
        assert_eq!(scan(&game).len(), 1);
        // The half-written import never becomes a mod.
        assert!(!folder(&game).join(".import-broken.hmod").exists());
        let _ = fs::remove_dir_all(&game);
    }
}
