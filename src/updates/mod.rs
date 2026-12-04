//! Daily background checks and activation only at the next process startup.
mod install;
mod network;
use std::{
    path::Path,
    sync::mpsc,
    time::{Duration, Instant},
};

pub(crate) const INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const RELEASES: &str = "https://github.com/franchet-ovh/NewCode/releases";

fn hex(bytes: impl AsRef<[u8]>) -> String {
    bytes
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

enum Event {
    Progress(String),
    Finished(Result<String, String>),
}

#[derive(Default)]
pub(crate) struct Updates {
    enabled: bool,
    last_check: Option<Instant>,
    pending: Option<mpsc::Receiver<Event>>,
    message: String,
    failed: bool,
}
impl Updates {
    pub fn new() -> Self {
        Self {
            enabled: !cfg!(test),
            ..Self::default()
        }
    }
    pub fn tick(&mut self, ctx: &eframe::egui::Context) {
        loop {
            let Some(receiver) = &self.pending else {
                break;
            };
            match receiver.try_recv() {
                Ok(Event::Progress(message)) => self.message = message,
                Ok(Event::Finished(result)) => {
                    self.failed = result.is_err();
                    self.message = match result {
                        Ok(message) => message,
                        Err(error) => {
                            log::warn!("Editor update: {error}");
                            format!("Editor update failed: {error}")
                        }
                    };
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = None;
                    self.failed = true;
                    self.message = "Editor update worker stopped; retry the check".into();
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if self.enabled
            && self.pending.is_none()
            && self.last_check.is_none_or(|t| t.elapsed() >= INTERVAL)
        {
            self.last_check = Some(Instant::now());
            self.message = "Checking for editor updates…".into();
            self.failed = false;
            let (tx, rx) = mpsc::channel();
            self.pending = Some(rx);
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let result = check(|message| {
                    let _ = tx.send(Event::Progress(message));
                    ctx.request_repaint();
                });
                let _ = tx.send(Event::Finished(result));
                ctx.request_repaint();
            });
        }
        if self.enabled {
            let remaining = self
                .last_check
                .map(|t| INTERVAL.saturating_sub(t.elapsed()))
                .unwrap_or(INTERVAL);
            ctx.request_repaint_after(remaining.max(Duration::from_secs(1)));
        }
    }
    pub fn summary(&self) -> Option<&str> {
        (self.message.starts_with("Update ready")).then_some(self.message.as_str())
    }
    pub fn menu(&mut self, ui: &mut eframe::egui::Ui) {
        ui.label(if self.message.is_empty() {
            "Editor updates have not been checked"
        } else {
            &self.message
        });
        if self.failed {
            let download = ui.add(crate::ui_theme::menu_item("Download a published release"));
            let background = download.clicked_with_open_in_background();
            if download.clicked() || background {
                ui.ctx().open_url(eframe::egui::OpenUrl {
                    url: RELEASES.into(),
                    new_tab: background,
                });
                ui.close();
            }
        }
        ui.separator();
        if ui
            .add_enabled(
                self.pending.is_none(),
                crate::ui_theme::menu_item("Check for editor updates"),
            )
            .clicked()
        {
            self.enabled = true;
            self.last_check = None;
            ui.close();
        }
    }
}

fn check(progress: impl Fn(String)) -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let (directory, targets, bundle) = install::installation(&exe)?;
    let _lock = install::Lock::acquire(&directory)?;
    let previous = install::load(&directory)?;
    if previous
        .as_ref()
        .is_some_and(|p| p.phase != install::Phase::Ready)
    {
        return Err("Restart the editor to finish recovering the previous update".into());
    }
    let client = network::client()?;
    let mut current =
        semver::Version::parse(env!("CARGO_PKG_VERSION")).map_err(|e| e.to_string())?;
    if let Some(pending) = &previous {
        current = current.max(semver::Version::parse(&pending.version).map_err(|e| e.to_string())?);
    }
    let Some(candidate) = network::latest(&client, &current)? else {
        return Ok(previous
            .map(|p| format!("Update ready — {} available at next startup", p.version))
            .unwrap_or_else(|| "Editor is up to date".into()));
    };
    let temporary = tempfile::tempdir().map_err(|e| e.to_string())?;
    let archive = temporary.path().join(if bundle {
        "update.dmg"
    } else {
        "update.tar.gz"
    });
    progress(format!("Downloading editor {}…", candidate.version));
    network::download(&client, &candidate, &archive)?;
    progress(format!(
        "Preparing editor {} for next startup…",
        candidate.version
    ));
    install::prepare(
        &directory,
        targets,
        bundle,
        &archive,
        &candidate.version.to_string(),
    )?;
    if let Some(previous) = previous {
        for entry in previous.entries {
            if let Err(error) = std::fs::remove_dir_all(entry.payload.parent().unwrap()) {
                log::warn!("Could not remove superseded update stage: {error}");
            }
        }
    }
    Ok(format!(
        "Update ready — {} available at next startup",
        candidate.version
    ))
}

/// Keep help/version and compatibility-check commands outside this hook.
pub(crate) fn apply_at_startup() {
    if let Err(error) = apply() {
        eprintln!("Focus Editor update: {error}. Continuing with the existing installation.");
    }
}

fn apply() -> Result<(), String> {
    let executable = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(|e| e.to_string())?;
    let root = install::root()?;
    if !root.exists() {
        return Ok(());
    }
    for directory in std::fs::read_dir(root).map_err(|e| e.to_string())? {
        let directory = directory.map_err(|e| e.to_string())?.path();
        if !directory.is_dir() {
            continue;
        }
        // A locked installation belongs to another startup or download; do not wait.
        let Ok(_lock) = install::Lock::acquire(&directory) else {
            continue;
        };
        let pending = match install::load(&directory) {
            Ok(Some(pending)) => pending,
            Ok(None) => continue,
            Err(error) => {
                eprintln!("Focus Editor update recovery: {error}");
                continue;
            }
        };
        if !install::matches(&pending, &executable) {
            continue;
        }
        activate(&directory, pending, &executable)?;
    }
    Ok(())
}

fn activate(
    directory: &Path,
    mut pending: install::Pending,
    executable: &Path,
) -> Result<(), String> {
    if pending.phase == install::Phase::Applied {
        return install::cleanup(directory, &pending);
    }
    if pending.phase == install::Phase::Applying {
        install::rollback(&pending)?;
        install::cleanup(directory, &pending)?;
        return reexecute(executable);
    }
    // Do not overwrite an installation manually upgraded since the download.
    if semver::Version::parse(&pending.version).map_err(|e| e.to_string())?
        <= semver::Version::parse(env!("CARGO_PKG_VERSION")).map_err(|e| e.to_string())?
    {
        return install::cleanup(directory, &pending);
    }
    install::commit(directory, &mut pending)?;
    let result = reexecute(executable);
    // exec returns only on failure; restore both binaries before carrying on.
    install::rollback(&pending)?;
    install::cleanup(directory, &pending)?;
    result
}

fn reexecute(executable: &Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let error = std::process::Command::new(executable)
        .args(std::env::args_os().skip(1))
        .exec();
    Err(format!("Could not start updated binary: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn next_startup_executes_new_binary_with_original_context() {
        const CHILD: &str = "FOCUS_UPDATE_TEST_TRANSACTION";
        if let Some(directory) = std::env::var_os(CHILD) {
            let directory = std::path::PathBuf::from(directory);
            let pending = install::load(&directory).unwrap().unwrap();
            let executable = pending.entries[0].target.clone();
            let _lock = install::Lock::acquire(&directory).unwrap();
            activate(&directory, pending, &executable).unwrap();
            panic!("exec should replace the process");
        }
        let root = tempfile::tempdir().unwrap();
        let (directory, targets) = install::tests::fixture(root.path());
        install::prepare(
            &directory,
            targets,
            false,
            &install::tests::archive(root.path(), "9.0.0"),
            "9.0.0",
        )
        .unwrap();
        let output = root.path().join("output");
        let args = [
            "--exact",
            "updates::tests::next_startup_executes_new_binary_with_original_context",
            "--nocapture",
        ];
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(args)
            .current_dir(root.path())
            .env(CHILD, &directory)
            .env("FOCUS_UPDATE_TEST_INHERITED", "preserved")
            .env("FOCUS_UPDATE_TEST_OUTPUT", &output)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let contents = std::fs::read_to_string(output).unwrap();
        assert_eq!(
            contents,
            format!(
                "{}\npreserved\n{}\n",
                root.path().canonicalize().unwrap().display(),
                args.join("\n")
            )
        );
        let pending = install::load(&directory).unwrap().unwrap();
        assert!(pending.phase == install::Phase::Applied);
        // The next entrypoint cleans the completed transaction without reinstalling.
        activate(&directory, pending, Path::new("unused")).unwrap();
        assert!(install::load(&directory).unwrap().is_none());
    }
}
