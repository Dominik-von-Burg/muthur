//! MUTHUR's own updates. A release build asks GitHub, at start and every few hours, whether a newer release of its repo
//! exists, and then shows "Update" in the titlebar. Nothing is downloaded or installed without a click.
//!
//! The package is downloaded into `<install>/.update`, checked against the digest GitHub states and unpacked there.
//! MUTHUR then closes as it always does, and each file of the package replaces the installed one. The old file is renamed
//! aside, which Windows allows also for a program that runs, and stays until the new version has started: a failed
//! replacement, or a new version that ends before its window shows, is put back.
use crate::platform;
use crate::theme::{big_button, card_frame, semi, Pal, BODY, SMALL};
use eframe::egui::{self, Id, RichText};
use mu_core::code_host::{self, Release};
use sha2::{Digest, Sha256};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(6 * 3600);
/// A new version that still runs after this long without its window is left to run.
const START_PATIENCE: Duration = Duration::from_secs(60);
/// In the install folder: the download and the unpacked package.
const STAGE: &str = ".update";
/// In the install folder: the workspace texts an update replaced and that differed from the new ones.
const KEPT: &str = "previous-version";
const OLD: &str = ".mu-old";
/// To the new version: the file it writes once its window shows.
const UPDATED: &str = "MU_UPDATED";
/// To the old version, started again: why the update failed.
const FAILED: &str = "MU_UPDATE_FAILED";

/// A release build of an installed package: only such a MUTHUR is offered updates.
#[derive(Clone)]
struct Installed {
    repo: &'static str,
    tag: &'static str,
    /// Of the commit it was built from.
    built: &'static str,
    folder: PathBuf,
}

/// CI sets these for the builds it publishes, so a build from source has none.
fn installed() -> Option<Installed> {
    let folder = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let packaged = folder.join("VERSION.txt").is_file() && folder.join("workspace").is_dir();
    packaged.then_some(Installed { repo: option_env!("MU_REPO")?, tag: option_env!("MU_RELEASE")?, built: option_env!("MU_RELEASE_TIME")?, folder })
}

/// What `apply` installs once the window is gone and the service has stopped.
static PENDING: Mutex<Option<Installed>> = Mutex::new(None);

enum Step {
    Idle,
    /// The user reads what will happen.
    Asking(Release),
    Loading(Receiver<Result<(), String>>),
    Failed(String),
}

pub struct Updater {
    installed: Option<Installed>,
    /// The newer release, as the last check that reached GitHub found it.
    offer: Arc<Mutex<Option<Release>>>,
    step: Step,
    /// To write once the window shows, when this is a new version that was just installed.
    marker: Option<PathBuf>,
}

/// What an updated (or not updated) MUTHUR was told by the one that started it. Read once, before anything else starts.
pub struct FromBefore {
    marker: Option<PathBuf>,
    failed: Option<String>,
}

pub fn from_before() -> FromBefore {
    let before = FromBefore { marker: std::env::var_os(UPDATED).map(PathBuf::from), failed: std::env::var(FAILED).ok() };
    // nothing MUTHUR starts is to see them
    std::env::remove_var(UPDATED);
    std::env::remove_var(FAILED);
    before
}

impl Updater {
    pub fn new(ctx: &egui::Context, before: FromBefore) -> Updater {
        let installed = installed();
        let offer: Arc<Mutex<Option<Release>>> = Arc::default();
        if let Some(i) = installed.clone() {
            // not right after an update: the version before stays until the next start
            if before.marker.is_none() {
                cleanup(&i.folder);
            }
            let (offer, ctx) = (offer.clone(), ctx.clone());
            std::thread::spawn(move || loop {
                // offline, a GitHub error or a rate limit: nothing changes, and the next check tries again
                if let Ok(r) = code_host::latest_release(i.repo) {
                    let new = newer(&r, i.tag, i.built) && asset(&r).is_some();
                    *offer.lock().unwrap_or_else(|e| e.into_inner()) = new.then_some(r);
                    ctx.request_repaint();
                }
                std::thread::sleep(EVERY);
            });
        }
        let step = before.failed.map_or(Step::Idle, Step::Failed);
        Updater { installed, offer, step, marker: before.marker }
    }

    /// The window shows: an update that started this version has worked.
    pub fn started(&mut self) {
        if let Some(m) = self.marker.take() {
            let _ = std::fs::write(m, "");
        }
    }

    fn offer(&self) -> Option<Release> {
        self.offer.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The titlebar's button: None when there is nothing to install.
    pub fn label(&self) -> Option<&'static str> {
        match self.step {
            Step::Loading(_) => Some("Downloading update\u{2026}"),
            _ => self.offer().map(|_| "Update"),
        }
    }

    pub fn clicked(&mut self) {
        if let (Step::Idle, Some(r)) = (&self.step, self.offer()) {
            self.step = Step::Asking(r);
        }
    }

    fn load(&mut self, ctx: &egui::Context, r: Release) {
        let Some(i) = self.installed.clone() else { return };
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(stage(&i, &r));
            ctx.request_repaint();
        });
        self.step = Step::Loading(rx);
    }

    /// The question and the failure, over the window. True: the package is ready, close the window.
    pub fn ui(&mut self, ctx: &egui::Context, p: &Pal) -> bool {
        if let Step::Loading(rx) = &self.step {
            if let Ok(done) = rx.try_recv() {
                match done {
                    Ok(()) => {
                        // only now, by the window that is about to close: a download that ends while it closes installs nothing
                        *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = self.installed.clone();
                        self.step = Step::Idle;
                        return true;
                    }
                    Err(why) => self.step = Step::Failed(why),
                }
            }
        }
        let (head, text, buttons): (&str, String, &[&str]) = match &self.step {
            Step::Asking(r) => (
                "Update MUTHUR?",
                format!("MUTHUR downloads the new version ({}), closes, replaces its program files and starts again. Workers are stopped as when you close the window; you are asked first if MUTHUR or a worker is busy. Settings and tasks stay. AGENTS.md and skills in the workspace are replaced; copies that differ are kept in the folder {KEPT}.", r.tag),
                &["Update and restart", "Not now"],
            ),
            Step::Failed(why) => ("The update did not work", format!("{why}\n\nMUTHUR is still the version it was."), &["OK"]),
            _ => return false,
        };
        let mut clicked = None;
        let modal = egui::Modal::new(Id::unique("update")).frame(card_frame(p).inner_margin(egui::Margin::same(22))).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.spacing_mut().item_spacing.y = 10.0;
            ui.label(semi(head).size(BODY).color(p.text));
            ui.label(RichText::new(text).size(SMALL).color(p.weak));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                for (n, label) in buttons.iter().enumerate() {
                    if big_button(ui, p, label, n == 0, true).clicked() {
                        clicked = Some(n);
                    }
                }
            });
        });
        if modal.should_close() {
            clicked = clicked.or(Some(1));
        }
        match (clicked, std::mem::replace(&mut self.step, Step::Idle)) {
            (Some(0), Step::Asking(r)) => self.load(ctx, r),
            (None, step) => self.step = step,
            _ => {}
        }
        false
    }
}

/// The user keeps MUTHUR open after all.
pub fn cancel() {
    PENDING.lock().unwrap_or_else(|e| e.into_inner()).take();
}

fn newer(r: &Release, tag: &str, built: &str) -> bool {
    let time = |t: &str| t.parse::<jiff::Timestamp>().ok();
    r.tag != tag && matches!((time(&r.created_at), time(built)), (Some(theirs), Some(ours)) if theirs > ours)
}

/// The package for this system and its digest.
fn asset(r: &Release) -> Option<(String, String)> {
    let name = platform::release_asset(&r.tag);
    r.assets.iter().find(|(n, d)| *n == name && d.starts_with("sha256:")).cloned()
}

/// Download, check and unpack. Nothing installed is touched.
fn stage(i: &Installed, r: &Release) -> Result<(), String> {
    let (name, digest) = asset(r).ok_or("The release has no package for this computer.")?;
    let stage = i.folder.join(STAGE);
    let new = stage.join("new");
    let _ = std::fs::remove_dir_all(&new);
    let _ = std::fs::remove_file(stage.join(&name));
    std::fs::create_dir_all(&new).map_err(|e| format!("MUTHUR cannot write into its folder {}: {e}", i.folder.display()))?;
    code_host::download_release(i.repo, &r.tag, &name, &stage).map_err(|e| format!("The download failed. Check your connection and try again. ({e})"))?;
    let archive = stage.join(&name);
    verify(&archive, &digest)?;
    unpack(&archive, &new)
}

fn verify(file: &Path, digest: &str) -> Result<(), String> {
    let mut hash = Sha256::new();
    std::fs::File::open(file).and_then(|mut f| io::copy(&mut f, &mut hash)).map_err(|e| format!("The download cannot be read: {e}"))?;
    let got: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    match digest.strip_prefix("sha256:") {
        Some(want) if want.eq_ignore_ascii_case(&got) => Ok(()),
        _ => Err("The download does not match the checksum GitHub states for it, so it was not installed.".into()),
    }
}

/// A file of the package stays inside the install folder. In the workspace, where the user's settings and state lie, it
/// is only what MUTHUR ships there: a package with anything else is not installed.
fn allowed(entry: &str) -> bool {
    let entry = entry.strip_prefix("./").unwrap_or(entry).trim_end_matches('/');
    if entry.is_empty() || entry == "." {
        return true;
    }
    // Windows also takes `state.` and `state ` for `state`, and ignores case
    let plain = Path::new(entry).components().all(|c| matches!(c, Component::Normal(_))) && !entry.contains(['\\', ':']) && !entry.split('/').any(|part| part.ends_with(['.', ' ']));
    let mut parts = entry.split('/');
    let shipped = !parts.next().unwrap_or_default().eq_ignore_ascii_case("workspace") || matches!(parts.next(), None | Some("AGENTS.md" | "skills" | "bin"));
    plain && shipped
}

fn unpack(archive: &Path, into: &Path) -> Result<(), String> {
    let (tar, file) = (platform::tar(), archive.to_str().ok_or("The folder's name cannot be passed to tar.")?);
    let run = |args: &[&str]| mu_core::run_raw(&tar, args).map_err(|e| format!("The package could not be unpacked: {e}"));
    let names = run(&["-tf", file])?;
    // files and folders only: a link could lead out of the folder
    let links = run(&["-tvf", file])?.lines().any(|l| !l.starts_with(['-', 'd']));
    if links || !names.lines().all(allowed) {
        return Err("The package holds something MUTHUR does not install, so nothing was unpacked.".into());
    }
    run(&["-xf", file, "-C", into.to_str().ok_or("The folder's name cannot be passed to tar.")?])?;
    let exe = std::env::consts::EXE_SUFFIX;
    let complete = into.join(format!("mu-app{exe}")).is_file() && into.join(format!("workspace/bin/mu{exe}")).is_file();
    complete.then_some(()).ok_or_else(|| "The package is incomplete.".into())
}

fn files(dir: &Path, under: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    for e in std::fs::read_dir(dir.join(under))? {
        let e = e?;
        let path = under.join(e.file_name());
        if e.file_type()?.is_dir() {
            files(dir, &path, out)?;
        } else {
            out.push(path);
        }
    }
    Ok(())
}

fn old(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(OLD);
    name.into()
}

/// The files of `new` take the place of those in `folder`, which are renamed aside. All of them or none.
fn swap(new: &Path, folder: &Path, tag: &str) -> Result<Vec<PathBuf>, String> {
    let mut list = vec![];
    files(new, Path::new(""), &mut list).map_err(|e| format!("The unpacked package cannot be read: {e}"))?;
    // the app last: an update cut off before it still starts
    let app = PathBuf::from(format!("mu-app{}", std::env::consts::EXE_SUFFIX));
    list.sort_by_key(|p| *p == app);
    let mut done = vec![];
    for rel in list {
        let (from, to) = (new.join(&rel), folder.join(&rel));
        let mut replace = || -> io::Result<()> {
            std::fs::create_dir_all(to.parent().unwrap_or(folder))?;
            if to.is_file() {
                if rel.starts_with("workspace") && rel.extension().is_some_and(|e| e == "md") && std::fs::read(&to)? != std::fs::read(&from)? {
                    let keep = folder.join(KEPT).join(tag).join(&rel);
                    std::fs::create_dir_all(keep.parent().unwrap_or(folder))?;
                    std::fs::copy(&to, keep)?;
                }
                if old(&to).is_file() {
                    std::fs::remove_file(old(&to))?;
                }
                std::fs::rename(&to, old(&to))?;
            }
            done.push(rel.clone());
            std::fs::rename(&from, &to)
        };
        if let Err(e) = replace() {
            restore(new, folder, &done);
            return Err(format!("{} could not be replaced: {e}", to.display()));
        }
    }
    Ok(done)
}

/// Undo `swap`.
fn restore(new: &Path, folder: &Path, done: &[PathBuf]) {
    for rel in done.iter().rev() {
        let (from, to) = (new.join(rel), folder.join(rel));
        // back into the package: a new program that still runs can be renamed, not removed
        if !from.exists() {
            let _ = std::fs::rename(&to, from);
        }
        if old(&to).is_file() {
            let _ = std::fs::rename(old(&to), &to);
        }
    }
}

/// Remove what an earlier update left. What cannot be removed now is tried at the next start.
fn cleanup(folder: &Path) {
    let stage = folder.join(STAGE);
    let replaced = std::fs::read_to_string(stage.join("replaced")).unwrap_or_default();
    let left = replaced.lines().map(|rel| old(&folder.join(rel))).filter(|p| p.is_file() && std::fs::remove_file(p).is_err()).count();
    if left == 0 {
        let _ = std::fs::remove_dir_all(stage);
    }
}

/// False: the new version ended before its window showed.
fn came_up(child: &mut Child, marker: &Path, patience: Duration) -> bool {
    let start = Instant::now();
    loop {
        if marker.exists() {
            return true;
        }
        if !matches!(child.try_wait(), Ok(None)) {
            return marker.exists();
        }
        if start.elapsed() >= patience {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Replace `folder`'s files with the staged ones and start the new version; on failure the old files are back.
fn install(folder: &Path, tag: &str, mut app: Command) -> Result<(), String> {
    let stage = folder.join(STAGE);
    let (new, marker) = (stage.join("new"), stage.join("started"));
    let _ = std::fs::remove_file(&marker);
    let done = swap(&new, folder, tag)?;
    let list: String = done.iter().filter_map(|p| Some(format!("{}\n", p.to_str()?))).collect();
    let _ = std::fs::write(stage.join("replaced"), list);
    let failed = match app.env(UPDATED, &marker).spawn() {
        Ok(mut child) => match came_up(&mut child, &marker, START_PATIENCE) {
            true => return Ok(()),
            false => "The new version ended before its window showed.".to_string(),
        },
        Err(e) => format!("The new version could not be started: {e}"),
    };
    restore(&new, folder, &done);
    Err(failed)
}

/// Once, after the window is gone and the service has stopped.
pub fn apply() {
    let Some(i) = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    let app = i.folder.join(format!("mu-app{}", std::env::consts::EXE_SUFFIX));
    if let Err(why) = install(&i.folder, i.tag, Command::new(&app)) {
        if let Err(e) = Command::new(&app).env(FAILED, &why).spawn() {
            platform::say(&format!("The update did not work: {why} MUTHUR could not be started again: {e}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, created: &str) -> Release {
        let name = platform::release_asset(tag);
        Release { tag: tag.into(), created_at: created.into(), assets: vec![(name, "sha256:00".into())] }
    }

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mu-update-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn write(path: PathBuf, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn read(path: PathBuf) -> String {
        std::fs::read_to_string(path).unwrap_or_default()
    }

    /// An installation with the user's files, and an unpacked newer package beside it.
    fn install_and_package(name: &str) -> (PathBuf, PathBuf) {
        let d = folder(name);
        let new = d.join(STAGE).join("new");
        let app = format!("mu-app{}", std::env::consts::EXE_SUFFIX);
        for (path, before) in [(app.as_str(), "app 1"), ("workspace/AGENTS.md", "mine"), ("VERSION.txt", "1"), ("workspace/projects.yaml", "projects"), ("workspace/state/mu.json", "state")] {
            write(d.join(path), before);
        }
        for (path, after) in [(app.as_str(), "app 2"), ("workspace/AGENTS.md", "theirs"), ("VERSION.txt", "2"), ("workspace/skills/new/SKILL.md", "skill")] {
            write(new.join(path), after);
        }
        (d, new)
    }

    fn contents(d: &Path) -> [String; 5] {
        let app = format!("mu-app{}", std::env::consts::EXE_SUFFIX);
        [app.as_str(), "workspace/AGENTS.md", "VERSION.txt", "workspace/projects.yaml", "workspace/state/mu.json"].map(|p| read(d.join(p)))
    }

    #[test]
    fn only_a_later_release_is_offered() {
        let built = "2026-05-02T10:00:00-05:00";
        assert!(newer(&release("muthur-b", "2026-05-02T15:00:01Z"), "muthur-a", built));
        assert!(!newer(&release("muthur-a", "2026-05-03T00:00:00Z"), "muthur-a", built), "the installed one");
        assert!(!newer(&release("muthur-0", "2026-05-02T14:59:59Z"), "muthur-a", built), "an older one");
        assert!(!newer(&release("muthur-b", "soon"), "muthur-a", built));
    }

    #[test]
    fn only_the_stated_digest_passes() {
        let d = folder("digest");
        write(d.join("a"), "abc");
        assert!(verify(&d.join("a"), "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad").is_ok());
        assert!(verify(&d.join("a"), "sha256:00").is_err());
        assert!(verify(&d.join("a"), "").is_err());
    }

    #[test]
    fn a_package_stays_in_its_folder_and_off_the_users_files() {
        assert!(["./", "./mu-app", "workspace/", "workspace/skills/x/SKILL.md", "workspace/bin/mu.exe"].iter().all(|e| allowed(e)));
        for bad in ["../x", "a/../../x", "/etc/x", "C:/x", "a\\..\\x", "workspace/projects.yaml", "./workspace/state/mu.json", "Workspace/State", "workspace/state./x", "workspace/mine.md"] {
            assert!(!allowed(bad), "{bad}");
        }
    }

    #[test]
    fn a_swap_keeps_the_users_files_and_the_old_version_until_cleanup() {
        let (d, new) = install_and_package("swap");
        let done = swap(&new, &d, "muthur-a").unwrap();
        assert_eq!(done.last().unwrap().to_str().unwrap(), format!("mu-app{}", std::env::consts::EXE_SUFFIX));
        assert_eq!(contents(&d), ["app 2", "theirs", "2", "projects", "state"]);
        assert_eq!(read(d.join(KEPT).join("muthur-a/workspace/AGENTS.md")), "mine");
        assert_eq!(read(old(&d.join("VERSION.txt"))), "1");
        write(d.join(STAGE).join("replaced"), "VERSION.txt\n");
        cleanup(&d);
        assert!(!old(&d.join("VERSION.txt")).exists() && !d.join(STAGE).exists());
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_failed_replacement_leaves_the_old_version() {
        let (d, new) = install_and_package("fail");
        // the name the app is renamed to is taken by a folder that is not empty: the last file cannot be replaced
        write(old(&d.join(format!("mu-app{}", std::env::consts::EXE_SUFFIX))).join("x"), "");
        assert!(swap(&new, &d, "muthur-a").is_err());
        assert_eq!(contents(&d), ["app 1", "mine", "1", "projects", "state"]);
        assert!(!d.join("workspace/skills/new/SKILL.md").exists());
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_new_version_that_does_not_start_is_put_back() {
        let (d, _) = install_and_package("start");
        // the test program itself, told to run no test: it ends without writing the marker
        let mut quits = Command::new(std::env::current_exe().unwrap());
        quits.args(["--exact", "no such test"]).stdout(std::process::Stdio::null());
        assert!(install(&d, "muthur-a", quits).is_err());
        assert_eq!(contents(&d), ["app 1", "mine", "1", "projects", "state"]);
        std::fs::remove_dir_all(&d).ok();
    }
}
