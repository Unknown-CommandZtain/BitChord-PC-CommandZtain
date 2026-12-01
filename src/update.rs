//! Legacy portable/Inno update path. MSI-installed betas deliberately skip this updater.
//!
//! The installed app (Inno Setup, per-user) checks the latest release at startup and
//! every few hours, downloads a newer installer in the background, and runs it
//! silently when the app closes, or right away when the user picks "Restart to
//! update". The portable build (a `portable.txt` beside the exe) downloads the new
//! portable zip instead and swaps the exe in place as it closes. On Linux, a copy
//! put in place by `install.sh` (an `install.txt` beside the binary) downloads the new
//! tarball and renames the new binary over itself as it closes. On macOS, the copy
//! installed from the disk image downloads the new one and puts the app from it in
//! place of its own as it closes. Every platform has a portable build too (a
//! `portable.txt` marker; inside the app bundle on macOS), which updates from the
//! portable download. Dev builds never update themselves.
//!
//! Release notes (the release's Markdown body) are kept per version: the one a check
//! finds, and any other on request ([`Updater::notes`]), for the update dialog, the
//! card shown after updating and Settings.
//!
//! Dev hooks: `YTM_UPDATE_FORCE=1` treats any build as installed; `YTM_UPDATE_AS=<ver>`
//! pretends to be that version; `YTM_UPDATE_DRYRUN=1` logs the install command
//! instead of running it; `YTM_UPDATE_FEED=<url>` reads the latest release from there.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const LATEST: &str =
    "https://api.github.com/repos/Unknown-CommandZtain/BitChord-PC-CommandZtain/releases/latest";
const ALL_RELEASES: &str =
    "https://api.github.com/repos/Unknown-CommandZtain/BitChord-PC-CommandZtain/releases";
const BY_TAG: &str =
    "https://api.github.com/repos/Unknown-CommandZtain/BitChord-PC-CommandZtain/releases/tags/v";
pub const RELEASES: &str =
    "https://github.com/Unknown-CommandZtain/BitChord-PC-CommandZtain/releases";

/// Release notes by version: `None` while fetching or when there are none.
type Notes = Arc<Mutex<std::collections::HashMap<String, Option<String>>>>;

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Idle,
    Checking,
    UpToDate,
    Downloading {
        version: String,
        percent: u8,
    },
    /// `installer` is the setup exe, or for the portable build the new ytm-rs.exe.
    Ready {
        version: String,
        installer: PathBuf,
    },
    Failed(String),
}

#[derive(Clone)]
pub struct Updater {
    state: Arc<Mutex<State>>,
    dir: PathBuf,
    wake: Arc<dyn Fn() + Send + Sync>,
    notes: Notes,
    /// Total downloads of every release asset: None until asked, Some(None) while fetching.
    downloads: Arc<Mutex<Option<Option<u64>>>>,
}

pub fn current_version() -> String {
    std::env::var("YTM_UPDATE_AS").unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_owned())
}

/// Whether this copy was installed by the installer (which leaves its uninstaller
/// beside the exe, or on Linux `install.sh` its `install.txt`), or on macOS runs from
/// an app bundle that isn't the portable one, so it's safe to update in place.

/// A WiX MSI install leaves this marker next to the application binary.
fn msi_installed() -> bool {
    cfg!(windows)
        && std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("commandztain-msi.txt")))
            .is_some_and(|p| p.is_file())
}

pub fn installed() -> bool {
    // WiX MSI packages are updated by Windows Installer, not the upstream Inno
    // Setup updater. Never run an EXE-replacement updater for an MSI install.
    if msi_installed() {
        return false;
    }
    if std::env::var_os("YTM_UPDATE_FORCE").is_some() {
        return true;
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    if cfg!(target_os = "macos") {
        return bundle_of(&exe).is_some() && portable_dir().is_none();
    }
    let marker = if cfg!(windows) {
        "unins000.exe"
    } else {
        "install.txt"
    };
    exe.parent().is_some_and(|d| d.join(marker).exists())
}

/// The `.app` bundle a binary is in (`X.app/Contents/MacOS/ytm-rs`).
fn bundle_of(exe: &Path) -> Option<&Path> {
    exe.ancestors()
        .nth(3)
        .filter(|a| a.extension().is_some_and(|x| x == "app"))
}

/// The release asset this copy updates from.
fn asset_name(version: &str) -> String {
    let portable = portable_dir().is_some();
    let arch = std::env::consts::ARCH;
    if cfg!(target_os = "linux") {
        let kind = if portable { "portable-" } else { "" };
        return format!("ytm-rs-{kind}{version}-linux-{arch}.tar.gz");
    }
    // ARM64 Windows builds have their own assets; x64 keeps the original names.
    let (suffix, setup) = if cfg!(target_os = "macos") {
        (format!("-macos-{arch}"), "dmg")
    } else {
        (
            if cfg!(target_arch = "aarch64") {
                "-arm64"
            } else {
                ""
            }
            .to_owned(),
            "exe",
        )
    };
    if portable {
        format!("ytm-rs-portable-{version}{suffix}.zip")
    } else {
        format!("ytm-rs-setup-{version}{suffix}.{setup}")
    }
}

/// The portable build's folder: the download ships a `portable.txt` beside the exe
/// (on macOS inside the app bundle, where code signing allows it), which keeps
/// settings in `data` next to it (next to the bundle) and has updates replace it in place.
pub fn portable_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    if let Some(app) = bundle_of(&exe) {
        // Opened without being moved out of quarantine, macOS runs the app from a
        // random read-only copy; there's no folder beside it to keep data in.
        if app.to_string_lossy().contains("/AppTranslocation/") {
            return None;
        }
        if !app.join("Contents/Resources/portable.txt").exists() {
            return None;
        }
        return app.parent().map(Path::to_path_buf);
    }
    let dir = exe.parent()?.to_path_buf();
    dir.join("portable.txt").exists().then_some(dir)
}

/// Remove the exe a portable update replaced (it was still running then).
pub fn clean_portable() {
    if portable_dir().is_some()
        && let Ok(exe) = std::env::current_exe()
    {
        let _ = std::fs::remove_file(exe.with_extension("exe.old"));
    }
}

/// `a` is newer than `b` (dotted numeric versions, a leading "v" ignored).
pub fn newer(a: &str, b: &str) -> bool {
    let parse = |v: &str| {
        v.trim_start_matches('v')
            .split('.')
            .map(|p| p.parse::<u64>().unwrap_or(0))
            .collect::<Vec<_>>()
    };
    let (a, b) = (parse(a), parse(b));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (
            a.get(i).copied().unwrap_or(0),
            b.get(i).copied().unwrap_or(0),
        );
        if x != y {
            return x > y;
        }
    }
    false
}

impl Updater {
    pub fn new(data_dir: &Path, wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            state: Arc::new(Mutex::new(State::Idle)),
            dir: data_dir.join("updates"),
            wake: Arc::new(wake),
            notes: Default::default(),
            downloads: Default::default(),
        }
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    fn set(&self, s: State) {
        *self.state.lock().unwrap() = s;
        (self.wake)();
    }

    /// Release notes (Markdown) for `version`, fetched in the background the first time
    /// they're asked for; `None` until they arrive, or if the release has none.
    pub fn notes(&self, version: &str) -> Option<String> {
        if msi_installed() {
            return None; // MSI release-note/update integration will be added later.
        }
        let version = version.trim_start_matches('v').to_owned();
        {
            let mut notes = self.notes.lock().unwrap();
            if let Some(n) = notes.get(&version) {
                return n.clone();
            }
            notes.insert(version.clone(), None);
        }
        let this = self.clone();
        std::thread::spawn(move || {
            let fetch = async {
                let http = client()?;
                let release: serde_json::Value = http
                    .get(format!("{BY_TAG}{version}"))
                    .send()
                    .await?
                    .error_for_status()?
                    .json()
                    .await?;
                anyhow::Ok(release["body"].as_str().map(str::to_owned))
            };
            let body = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt.block_on(fetch).unwrap_or_else(|e| {
                    log::warn!("update: notes for {version}: {e:#}");
                    None
                }),
                Err(_) => None,
            };
            if body.is_some() {
                this.notes.lock().unwrap().insert(version.clone(), body);
                (this.wake)();
            }
        });
        None
    }

    /// How many times ytm-rs has been downloaded: every release asset's GitHub download
    /// count added up (installers, plus the copies the updater fetched). Fetched in the
    /// background the first time it's asked for; `None` until it arrives.
    pub fn downloads(&self) -> Option<u64> {
        {
            let mut d = self.downloads.lock().unwrap();
            if let Some(n) = *d {
                return n;
            }
            *d = Some(None);
        }
        let this = self.clone();
        std::thread::spawn(move || {
            let fetch = async {
                let http = client()?;
                let mut total = 0;
                for page in 1.. {
                    let releases: Vec<serde_json::Value> = http
                        .get(format!("{ALL_RELEASES}?per_page=100&page={page}"))
                        .send()
                        .await?
                        .error_for_status()?
                        .json()
                        .await?;
                    total += releases
                        .iter()
                        .flat_map(|r| r["assets"].as_array().into_iter().flatten())
                        .filter_map(|a| a["download_count"].as_u64())
                        .sum::<u64>();
                    if releases.len() < 100 {
                        break;
                    }
                }
                anyhow::Ok(total)
            };
            let total = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(anyhow::Error::from)
                .and_then(|rt| rt.block_on(fetch));
            match total {
                Ok(n) => {
                    *this.downloads.lock().unwrap() = Some(Some(n));
                    (this.wake)();
                }
                Err(e) => log::warn!("update: download count: {e:#}"),
            }
        });
        None
    }

    /// Check for a newer release and download it, in the background.
    pub fn check(&self) {
        // COMMANDZTAIN_V251_BUILD3A_UPDATER_GUARD
        if cfg!(windows) {
            return;
        }
        if msi_installed() {
            self.set(State::UpToDate);
            return; // Windows Installer handles MSI upgrades; do not download Inno EXEs.
        }
        if matches!(
            self.state(),
            State::Checking | State::Downloading { .. } | State::Ready { .. }
        ) {
            return;
        }
        self.set(State::Checking);
        let this = self.clone();
        std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => return this.set(State::Failed(e.to_string())),
            };
            match rt.block_on(this.run()) {
                Ok(s) => this.set(s),
                Err(e) => {
                    log::warn!("update check failed: {e:#}");
                    this.set(State::Failed(format!("{e:#}")));
                }
            }
        });
    }

    async fn run(&self) -> anyhow::Result<State> {
        let http = client()?;
        let feed = std::env::var("YTM_UPDATE_FEED").unwrap_or_else(|_| LATEST.to_owned());
        let release: serde_json::Value = http
            .get(feed)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let tag = release["tag_name"].as_str().unwrap_or_default();
        if let Some(body) = release["body"].as_str() {
            self.notes.lock().unwrap().insert(
                tag.trim_start_matches('v').to_owned(),
                Some(body.to_owned()),
            );
        }
        let current = current_version();
        if !newer(tag, &current) {
            log::info!("update: {current} is current (latest {tag})");
            return Ok(State::UpToDate);
        }
        let version = tag.trim_start_matches('v').to_owned();
        let portable = portable_dir().is_some();
        let want = asset_name(&version);
        // A release published before its installer was built: nothing to install
        // yet, so this isn't an error. The next check picks it up.
        let Some(asset) = release["assets"]
            .as_array()
            .and_then(|a| a.iter().find(|x| x["name"] == want.as_str()))
        else {
            log::info!("update: release {tag} has no {want} yet");
            return Ok(State::UpToDate);
        };
        let url = asset["browser_download_url"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("asset has no URL"))?;
        let size = asset["size"].as_u64().unwrap_or(0);
        std::fs::create_dir_all(&self.dir)?;
        let path = self.dir.join(&want);
        if std::fs::metadata(&path).map(|m| m.len()).ok() != Some(size) || size == 0 {
            log::info!("update: downloading {version} ({size} bytes)");
            self.set(State::Downloading {
                version: version.clone(),
                percent: 0,
            });
            let mut resp = http.get(url).send().await?.error_for_status()?;
            // Stream to a file beside, then rename, so a half-written file is never taken as ready.
            let part = path.with_extension("part");
            let mut file = std::io::BufWriter::new(std::fs::File::create(&part)?);
            let (mut got, mut shown) = (0u64, 0u8);
            while let Some(chunk) = resp.chunk().await? {
                std::io::Write::write_all(&mut file, &chunk)?;
                got += chunk.len() as u64;
                let percent = (got * 100)
                    .checked_div(size)
                    .map_or(0, |p| p.min(100) as u8);
                if percent != shown {
                    shown = percent;
                    self.set(State::Downloading {
                        version: version.clone(),
                        percent,
                    });
                }
            }
            std::io::Write::flush(&mut file)?;
            drop(file);
            if size > 0 && got != size {
                let _ = std::fs::remove_file(&part);
                anyhow::bail!("download incomplete ({got} of {size} bytes)");
            }
            std::fs::rename(&part, &path)?;
        }
        // Old downloads are no longer needed.
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p != path {
                    let _ = if p.is_dir() {
                        std::fs::remove_dir_all(&p)
                    } else {
                        std::fs::remove_file(&p)
                    };
                }
            }
        }
        let unpacked = self.dir.join(format!("ytm-rs-{version}"));
        let ready = if cfg!(target_os = "macos") && !portable {
            open_dmg(&path, &unpacked)?
        } else if portable || cfg!(unix) {
            unzip_exe(&path, &unpacked)?
        } else {
            path
        };
        log::info!("update: {version} ready at {}", ready.display());
        Ok(State::Ready {
            version,
            installer: ready,
        })
    }

    /// Run the downloaded installer silently once this process has exited, then
    /// (if `relaunch`) start the updated app.
    pub fn install(&self, relaunch: bool) {
        // COMMANDZTAIN_V251_BUILD3A_INSTALL_GUARD
        if cfg!(windows) {
            return;
        }
        let State::Ready { installer, .. } = self.state() else {
            return;
        };
        let exe = std::env::current_exe().unwrap_or_default();
        #[cfg(target_os = "macos")]
        if let (Some(new), Some(app)) = (bundle_of(&installer), bundle_of(&exe)) {
            return replace_bundle(new, app, relaunch);
        }
        #[cfg(unix)]
        replace_binary(&installer, &exe, relaunch);
        #[cfg(windows)]
        self.run_installer(&installer, &exe, relaunch);
    }

    #[cfg(windows)]
    fn run_installer(&self, installer: &Path, exe: &Path, relaunch: bool) {
        if portable_dir().is_some() {
            return swap_exe(installer, exe, relaunch);
        }
        // Update the copy that's running: an all-users install lives under Program Files
        // (and the installer will ask for admin rights); otherwise it's per-user.
        let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from);
        let scope = if program_files.is_some_and(|p| exe.starts_with(p)) {
            "/ALLUSERS"
        } else {
            "/CURRENTUSER"
        };
        // Give this process a moment to save and exit before the installer replaces it.
        let mut script = format!(
            "ping -n 3 127.0.0.1 >NUL & \"{}\" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART {scope}",
            installer.display()
        );
        if relaunch {
            script += &format!(
                " & start \"\" \"{}\" {}",
                exe.display(),
                crate::deeplink::RELAUNCH_FLAG
            );
        }
        if std::env::var_os("YTM_UPDATE_DRYRUN").is_some() {
            log::info!("update (dry run): cmd /C {script}");
            return;
        }
        log::info!("update: installing {}", installer.display());
        run_detached(&script);
    }
}

/// The portable update: Windows lets a running exe be renamed, so move this one aside
/// and put the new one in its place (the next launch deletes the old one).
#[cfg(windows)]
fn swap_exe(new: &Path, exe: &Path, relaunch: bool) {
    let old = exe.with_extension("exe.old");
    if std::env::var_os("YTM_UPDATE_DRYRUN").is_some() {
        log::info!(
            "update (dry run): {} aside to {}, {} in its place",
            exe.display(),
            old.display(),
            new.display()
        );
        return;
    }
    let _ = std::fs::remove_file(&old);
    if let Err(e) = std::fs::rename(exe, &old) {
        return log::warn!("update: couldn't move {} aside: {e}", exe.display());
    }
    if let Err(e) = std::fs::copy(new, exe) {
        log::warn!("update: couldn't copy the new version: {e}");
        let _ = std::fs::rename(&old, exe);
        return;
    }
    log::info!("update: replaced {}", exe.display());
    if relaunch {
        // Once this process has saved and exited.
        run_detached(&format!(
            "ping -n 3 127.0.0.1 >NUL & start \"\" \"{}\" {}",
            exe.display(),
            crate::deeplink::RELAUNCH_FLAG
        ));
    }
}

/// Linux: rename the new binary over this one. The running process keeps its copy
/// open until it exits; the next launch runs the new one.
#[cfg(unix)]
fn replace_binary(new: &Path, exe: &Path, relaunch: bool) {
    use std::os::unix::fs::PermissionsExt;
    let tmp = exe.with_file_name(".ytm-rs.new");
    if std::env::var_os("YTM_UPDATE_DRYRUN").is_some() {
        log::info!("update (dry run): {} over {}", new.display(), exe.display());
        return;
    }
    let done = std::fs::copy(new, &tmp)
        .and_then(|_| std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)))
        .and_then(|_| std::fs::rename(&tmp, exe));
    if let Err(e) = done {
        let _ = std::fs::remove_file(&tmp);
        return log::warn!("update: couldn't replace {}: {e}", exe.display());
    }
    log::info!("update: replaced {}", exe.display());
    if relaunch {
        // Once this process has saved and exited.
        let quoted = exe.display().to_string().replace('\'', r"'\''");
        run_detached(&format!("sleep 2; exec '{quoted}'"));
    }
}

/// macOS: put the new app bundle where this one is, so its Info.plist and icon update
/// too. A running app's bundle can be moved; this process keeps running from the old
/// one until it exits.
#[cfg(target_os = "macos")]
fn replace_bundle(new: &Path, app: &Path, relaunch: bool) {
    let parent = app.parent().unwrap_or(Path::new("/"));
    let (tmp, old) = (
        parent.join(".ytm-rs.app.new"),
        parent.join(".ytm-rs.app.old"),
    );
    if std::env::var_os("YTM_UPDATE_DRYRUN").is_some() {
        log::info!(
            "update (dry run): {} in place of {}",
            new.display(),
            app.display()
        );
        return;
    }
    let _ = std::fs::remove_dir_all(&tmp);
    let _ = std::fs::remove_dir_all(&old);
    // ditto copies a bundle whole: symlinks, permissions, signature.
    let copied = std::process::Command::new("ditto")
        .arg(new)
        .arg(&tmp)
        .status()
        .is_ok_and(|s| s.success());
    if !copied {
        let _ = std::fs::remove_dir_all(&tmp);
        return log::warn!(
            "update: couldn't copy {} beside {}",
            new.display(),
            app.display()
        );
    }
    if let Err(e) = std::fs::rename(app, &old) {
        let _ = std::fs::remove_dir_all(&tmp);
        return log::warn!("update: couldn't move {} aside: {e}", app.display());
    }
    if let Err(e) = std::fs::rename(&tmp, app) {
        let _ = std::fs::rename(&old, app);
        let _ = std::fs::remove_dir_all(&tmp);
        return log::warn!("update: couldn't put the new version in place: {e}");
    }
    let _ = std::fs::remove_dir_all(&old);
    log::info!("update: replaced {}", app.display());
    if relaunch {
        // Once this process has saved and exited.
        let quoted = app.display().to_string().replace('\'', r"'\''");
        run_detached(&format!("sleep 2; open '{quoted}'"));
    }
}

/// macOS: the app from a downloaded installer disk image, copied out into `dir`.
fn open_dmg(dmg: &Path, dir: &Path) -> anyhow::Result<PathBuf> {
    let _ = std::fs::remove_dir_all(dir);
    let mnt = dir.join("mnt");
    std::fs::create_dir_all(&mnt)?;
    let attached = std::process::Command::new("hdiutil")
        .args([
            "attach",
            "-nobrowse",
            "-readonly",
            "-noautoopen",
            "-quiet",
            "-mountpoint",
        ])
        .arg(&mnt)
        .arg(dmg)
        .status()?;
    anyhow::ensure!(attached.success(), "couldn't open {}", dmg.display());
    let copied = std::process::Command::new("ditto")
        .arg(mnt.join("ytm-rs.app"))
        .arg(dir.join("ytm-rs.app"))
        .status();
    let _ = std::process::Command::new("hdiutil")
        .args(["detach", "-quiet"])
        .arg(&mnt)
        .status();
    let exe = dir.join("ytm-rs.app/Contents/MacOS/ytm-rs");
    anyhow::ensure!(
        copied.is_ok_and(|s| s.success()) && exe.exists(),
        "couldn't copy the app out of {}",
        dmg.display()
    );
    Ok(exe)
}

/// The new binary from a downloaded update (the portable zip, or on Linux the
/// tarball), unpacked into `dir` with tar (on Windows, its own; macOS's reads zips).
fn unzip_exe(zip: &Path, dir: &Path) -> anyhow::Result<PathBuf> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir)?;
    #[cfg(windows)]
    let mut cmd = {
        let system = std::env::var_os("SystemRoot")
            .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        std::process::Command::new(system.join(r"System32\tar.exe"))
    };
    #[cfg(not(windows))]
    let mut cmd = std::process::Command::new("tar");
    cmd.arg("-xf").arg(zip).arg("-C").arg(dir);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let status = cmd.status()?;
    #[cfg(windows)]
    let exe = dir.join("ytm-rs.exe");
    // Everything is in one top-level folder: the binary, or on macOS the app bundle.
    #[cfg(not(windows))]
    let exe = std::fs::read_dir(dir)?
        .flatten()
        .flat_map(|e| {
            [
                e.path().join("ytm-rs"),
                e.path().join("ytm-rs.app/Contents/MacOS/ytm-rs"),
            ]
        })
        .find(|p| p.is_file())
        .unwrap_or_else(|| dir.join("ytm-rs"));
    anyhow::ensure!(
        status.success() && exe.exists(),
        "couldn't unpack {}",
        zip.display()
    );
    Ok(exe)
}

/// Run a cmd script detached and windowless, so it outlives this process.
fn run_detached(script: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        if let Err(e) = std::process::Command::new("cmd")
            .arg("/C")
            .raw_arg(script)
            .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
            .spawn()
        {
            log::warn!("update: couldn't run the update: {e}");
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group, so it isn't taken down with this one.
        if let Err(e) = std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .process_group(0)
            .spawn()
        {
            log::warn!("update: couldn't run the update: {e}");
        }
    }
}

fn client() -> anyhow::Result<reqwest::Client> {
    Ok(crate::proxy::apply(reqwest::Client::builder())
        .user_agent(concat!("ytm-rs/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(10))
        .read_timeout(std::time::Duration::from_secs(30))
        .build()?)
}

#[cfg(test)]
mod tests {
    use super::newer;

    #[test]
    fn version_order() {
        assert!(newer("v0.2.8", "0.2.7"));
        assert!(newer("v0.10.0", "0.9.9"));
        assert!(newer("1.0", "0.99.99"));
        assert!(!newer("v0.2.7", "0.2.7"));
        assert!(!newer("v0.2.6", "0.2.7"));
        assert!(!newer("", "0.2.7"));
    }
}

// COMMANDZTAIN_V251_BUILD3B_NOTICE
// Windows detection-only path. Do not call legacy check(), run() or install().
#[derive(Clone)]
struct ReleaseNotice {
    version: String,
    notes: String,
    simulated: bool,
    asset: Option<DownloadAsset>,
    signature: Option<String>,
}

struct NoticeTracker {
    next_check: f64,
    busy: bool,
    pending: Option<ReleaseNotice>,
    dismissed: Option<String>,
    download: DownloadState,
}

static NOTICE_TRACKER: std::sync::OnceLock<Mutex<NoticeTracker>> = std::sync::OnceLock::new();

fn notice_tracker() -> &'static Mutex<NoticeTracker> {
    NOTICE_TRACKER.get_or_init(|| {
        Mutex::new(NoticeTracker {
            next_check: 8.0,
            busy: false,
            pending: None,
            dismissed: None,
            download: DownloadState::Idle,
        })
    })
}

fn stable_version(s: &str) -> Option<[u32; 3]> {
    let s = s.strip_prefix('v').unwrap_or(s);
    let mut parts = s.split('.');
    let mut version = [0; 3];
    for item in &mut version {
        let p = parts.next()?;
        if p.is_empty()
            || !p.bytes().all(|b| b.is_ascii_digit())
            || (p.len() > 1 && p.starts_with('0'))
        {
            return None;
        }
        *item = p.parse().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(version)
}

fn parse_release_notice(
    release: &serde_json::Value,
    current: &str,
    simulated: bool,
) -> Option<ReleaseNotice> {
    if release["draft"].as_bool() != Some(false) || release["prerelease"].as_bool() != Some(false) {
        return None;
    }
    let tag = release["tag_name"].as_str()?;
    let latest = stable_version(tag)?;
    if latest <= stable_version(current)? {
        return None;
    }
    let version = format!("{}.{}.{}", latest[0], latest[1], latest[2]);
    let asset_name = format!("BitChord-PC-CommandZtain-v{version}-x64.msi");
    let asset_url = format!("{RELEASES}/download/{tag}/{asset_name}");
    let matching = release["assets"].as_array()?.iter().find(|asset| {
        asset["name"].as_str() == Some(asset_name.as_str())
            && asset["state"].as_str() == Some("uploaded")
            && asset["size"].as_u64().is_some_and(|n| n > 0)
            && asset["browser_download_url"].as_str() == Some(asset_url.as_str())
    })?;
    let asset = parse_download_asset(matching, &asset_url, &asset_name);
    let notes = release["body"]
        .as_str()
        .unwrap_or("")
        .chars()
        .take(6000)
        .collect();
    Some(ReleaseNotice {
        version,
        notes,
        simulated,
        asset,
        signature: None,
    })
}

fn notice_fixture() -> serde_json::Value {
    serde_json::json!({
        "tag_name": "v2.5.2", "draft": false, "prerelease": false,
        "body": "Simulated release for Build 3B.\n- Playback improvements\n- Liquid Glass refinements\n- Stability fixes\n\nDownload test uses harmless sample bytes, not an installer.",
        "assets": [{"name": "BitChord-PC-CommandZtain-v2.5.2-x64.msi", "state": "uploaded", "size": TEST_CHUNK.len() * TEST_CHUNKS,
            "digest": format!("sha256:{}", test_digest()),
            "browser_download_url": format!("{RELEASES}/download/v2.5.2/BitChord-PC-CommandZtain-v2.5.2-x64.msi")}]
    })
}

async fn fetch_notice() -> anyhow::Result<Option<ReleaseNotice>> {
    let response = client()?
        .get(LATEST)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let release: serde_json::Value = response.error_for_status()?.json().await?;
    let mut notice = parse_release_notice(&release, env!("CARGO_PKG_VERSION"), false);
    if update_public_key().is_some() {
        if let Some(n) = notice.as_mut() {
            if let Some(asset) = n.asset.as_ref() {
                match fetch_package_signature(&release, asset).await {
                    Ok(signature) => n.signature = Some(signature),
                    Err(e) => log::warn!("CommandZtain update signature unavailable: {e:#}"),
                }
            }
        }
    }
    Ok(notice)
}

/// Call once per UI frame from tick_updates. Never touches installer files or app data.
pub fn tick_release_notice(
    ctx: &egui::Context,
    now: f64,
    liquid_glass: bool,
    accent: egui::Color32,
) -> bool {
    // Simulation is debug-only; actual release checks are MSI x64 release builds only.
    let simulated = cfg!(debug_assertions)
        && std::env::var("COMMANDZTAIN_UPDATE_TEST").ok().as_deref() == Some("1");
    if !cfg!(all(windows, target_arch = "x86_64"))
        || (!simulated && (cfg!(debug_assertions) || !msi_installed()))
    {
        return false;
    }
    let (start, next) = {
        let mut tracker = notice_tracker().lock().unwrap();
        let start = !tracker.busy
            && !matches!(tracker.download, DownloadState::Running { .. })
            && now >= tracker.next_check;
        if start {
            tracker.busy = true;
            tracker.next_check = now + 6.0 * 3600.0;
        }
        (start, tracker.next_check)
    };
    if start {
        let wake = ctx.clone();
        std::thread::spawn(move || {
            let result = if simulated {
                Ok(parse_release_notice(
                    &notice_fixture(),
                    env!("CARGO_PKG_VERSION"),
                    true,
                ))
            } else {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(anyhow::Error::from)
                    .and_then(|rt| rt.block_on(fetch_notice()))
            };
            let mut tracker = notice_tracker().lock().unwrap();
            tracker.busy = false;
            match result {
                Ok(notice) => {
                    if let Some(n) = &notice {
                        log::info!(
                            "CommandZtain update notice: v{} (simulation={})",
                            n.version,
                            n.simulated
                        );
                    } else {
                        log::info!("CommandZtain update notice: no compatible newer stable MSI");
                    }
                    let changed = tracker
                        .pending
                        .as_ref()
                        .map(|n| (&n.version, &n.asset, &n.signature))
                        != notice
                            .as_ref()
                            .map(|n| (&n.version, &n.asset, &n.signature));
                    if changed && !matches!(tracker.download, DownloadState::Running { .. }) {
                        tracker.download = DownloadState::Idle;
                    }
                    tracker.pending = notice;
                }
                Err(e) => log::warn!("CommandZtain release check failed: {e:#}"),
            }
            drop(tracker);
            wake.request_repaint();
        });
    }
    ctx.request_repaint_after(std::time::Duration::from_secs_f64(
        (next - now).clamp(0.5, 21600.0),
    ));
    let notice = {
        let tracker = notice_tracker().lock().unwrap();
        tracker
            .pending
            .as_ref()
            .filter(|n| tracker.dismissed.as_deref() != Some(n.version.as_str()))
            .cloned()
    };
    let Some(notice) = notice else { return false };
    let mut open = true;
    let mut later = false;
    let mut download_clicked = false;
    let mut restart_clicked = false;
    let status = notice_tracker().lock().unwrap().download.clone();
    // COMMANDZTAIN_V251_BUILD5B: visual styling only. Keep update state,
    // verification and installation gates independent of the selected theme.
    // BUILD7B: a larger centered prompt in either theme; remain usable on short windows.
    let bounds = ctx.content_rect();
    let width = (bounds.width() - 64.0).clamp(160.0, 520.0);
    let notes_height = (bounds.height() - 330.0).clamp(70.0, 240.0);
    let mut window = egui::Window::new("Software update available")
        .id(egui::Id::new("commandztain-build3b-release-notice"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .default_width(width)
        .collapsible(false)
        .resizable(false);
    if liquid_glass {
        let base = if crate::theme::light() {
            egui::Color32::from_rgb(247, 247, 250)
        } else {
            egui::Color32::from_rgb(25, 24, 32)
        };
        let tint = crate::theme::lerp_color(base, accent, 0.14);
        window = window.title_bar(false).frame(
            egui::Frame::new()
                .fill(crate::theme::with_alpha(tint, 0.98))
                .corner_radius(18)
                .inner_margin(16)
                .stroke(egui::Stroke::new(1.0, crate::theme::glass(0.30))),
        );
    }
    window.open(&mut open).show(ctx, |ui| {
            ui.set_width(width);
            if liquid_glass {
                ui.horizontal(|ui| {
                    ui.strong("Software update available");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add_enabled(!matches!(&status, DownloadState::Running { .. }), egui::Button::new("×"))
                            .on_hover_text("Dismiss update notification").clicked() { later = true; }
                    });
                });
                ui.add_space(4.0);
                ui.heading(format!("Version {}", notice.version));
                ui.small(format!("BitChord PC CommandZtain · Installed v{}", env!("CARGO_PKG_VERSION")));
            } else {
                ui.strong(format!("BitChord PC CommandZtain v{}", notice.version));
                ui.label(format!("Installed: v{}", env!("CARGO_PKG_VERSION")));
            }
            if notice.simulated { ui.small("Development simulation - no actual release."); }
            ui.separator();
            ui.strong("What's new");
            egui::ScrollArea::vertical().max_height(notes_height).show(ui, |ui| {
                if notice.notes.is_empty() { ui.label("Release notes are not available."); }
                else { ui.label(notice.notes.as_str()); }
            });
            ui.separator();
            match &status {
                DownloadState::Idle => {
                    if let Some(asset) = &notice.asset {
                        ui.small(format!("Download size: {:.1} MiB", asset.size as f64 / 1048576.0));
                    } else {
                        ui.small("Download unavailable: missing or invalid SHA-256 metadata.");
                    }
                }
                DownloadState::Running { received, total } => {
                    let fraction = (*received as f32 / *total as f32).clamp(0.0, 1.0);
                    ui.add(egui::ProgressBar::new(fraction).show_percentage());
                    ui.small("Downloading and verifying SHA-256...");
                }
                DownloadState::Verified(path) => {
                    ui.strong(if notice.simulated { "Test download verified" } else { "Download verified" });
                    if let Some(path) = path { ui.small(path.display().to_string()); }
                }
                DownloadState::Failed(message) => { ui.label(format!("Download failed: {message}")); }
            }
            if notice.simulated {
                ui.small("Restart test only - no MSI will be installed.");
            } else if !has_update_trust(&notice) {
                ui.small("Automatic installation unavailable: trusted publisher signature missing or not configured.");
            }
            ui.horizontal_wrapped(|ui| {
                if !matches!(&status, DownloadState::Running { .. }) && ui.button("Later").clicked() { later = true; }
                if notice.asset.is_some() && matches!(&status, DownloadState::Idle | DownloadState::Failed(_)) {
                    if ui.button(if matches!(&status, DownloadState::Failed(_)) { "Retry download" } else { "Download update" }).clicked() { download_clicked = true; }
                }
                if matches!(&status, DownloadState::Verified(_)) {
                    let allowed = notice.simulated || has_update_trust(&notice);
                    let label = if notice.simulated { "Test restart" } else { "Restart & Update" };
                    if ui.add_enabled(allowed, egui::Button::new(label)).clicked() { restart_clicked = true; }
                }
                if !notice.simulated { ui.hyperlink_to("View release on GitHub", RELEASES); }
            });
        });
    if restart_clicked {
        match launch_notice_restart(&notice, &status) {
            Ok(()) => return true,
            Err(e) => {
                log::warn!("CommandZtain Build3D: {e:#}");
                report_download(
                    ctx,
                    DownloadState::Failed(format!("Restart could not start: {e}")),
                );
                return false;
            }
        }
    }
    if download_clicked {
        start_notice_download(ctx, notice.clone());
    }
    if (!open || later) && !matches!(&status, DownloadState::Running { .. }) && !download_clicked {
        notice_tracker().lock().unwrap().dismissed = Some(notice.version);
    }
    false
}

// COMMANDZTAIN_V251_BUILD3C_DOWNLOAD
// No execution or legacy Ready state: this stage only verifies downloaded bytes.
use sha2::{Digest, Sha256};
const MAX_UPDATE_BYTES: u64 = 512 * 1024 * 1024;
const TEST_CHUNK: &[u8] = &[0x43; 128 * 1024];
const TEST_CHUNKS: usize = 16;

#[derive(Clone, PartialEq, Eq)]
struct DownloadAsset {
    url: String,
    name: String,
    size: u64,
    sha256: String,
}

#[derive(Clone)]
enum DownloadState {
    Idle,
    Running { received: u64, total: u64 },
    Verified(Option<PathBuf>),
    Failed(String),
}

fn parse_download_asset(asset: &serde_json::Value, url: &str, name: &str) -> Option<DownloadAsset> {
    let size = asset["size"].as_u64()?;
    if size == 0 || size > MAX_UPDATE_BYTES {
        return None;
    }
    let digest = asset["digest"].as_str()?.strip_prefix("sha256:")?;
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(DownloadAsset {
        url: url.to_owned(),
        name: name.to_owned(),
        size,
        sha256: digest.to_ascii_lowercase(),
    })
}

fn test_digest() -> String {
    let mut hash = Sha256::new();
    for _ in 0..TEST_CHUNKS {
        hash.update(TEST_CHUNK);
    }
    format!("{:x}", hash.finalize())
}

fn verify_download(asset: &DownloadAsset, count: u64, actual: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        count == asset.size,
        "Size mismatch ({count} of {} bytes)",
        asset.size
    );
    anyhow::ensure!(actual == asset.sha256, "SHA-256 mismatch; package rejected");
    Ok(())
}

fn report_download(ctx: &egui::Context, state: DownloadState) {
    notice_tracker().lock().unwrap().download = state;
    ctx.request_repaint();
}

fn start_notice_download(ctx: &egui::Context, notice: ReleaseNotice) {
    let Some(asset) = notice.asset else { return };
    {
        let mut t = notice_tracker().lock().unwrap();
        if t.busy || !matches!(t.download, DownloadState::Idle | DownloadState::Failed(_)) {
            return;
        }
        t.download = DownloadState::Running {
            received: 0,
            total: asset.size,
        };
    }
    let wake = ctx.clone();
    std::thread::spawn(move || {
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(anyhow::Error::from)
            .and_then(|rt| rt.block_on(download_notice_asset(&wake, &asset, notice.simulated)));
        match result {
            Ok(path) => {
                log::info!(
                    "CommandZtain Build3C: SHA-256 verified (simulation={})",
                    notice.simulated
                );
                report_download(&wake, DownloadState::Verified(path));
            }
            Err(e) => {
                log::warn!("CommandZtain Build3C: {e:#}");
                report_download(&wake, DownloadState::Failed(e.to_string()));
            }
        }
    });
}

async fn download_notice_asset(
    ctx: &egui::Context,
    asset: &DownloadAsset,
    simulated: bool,
) -> anyhow::Result<Option<PathBuf>> {
    use std::io::{Read, Write};
    let base = if simulated {
        std::env::temp_dir().join("commandztain-build3c-test")
    } else {
        crate::data_dir().join("updates").join("build3c")
    };
    std::fs::create_dir_all(&base)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let dir = base.join(format!("{}-{stamp}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let part = dir.join("download.part");
    let final_path = dir.join(&asset.name);
    let result = async {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part)?;
        let mut received = 0u64;
        let mut write_chunk = |bytes: &[u8]| -> anyhow::Result<()> {
            received = received
                .checked_add(bytes.len() as u64)
                .ok_or_else(|| anyhow::anyhow!("Size overflow"))?;
            anyhow::ensure!(received <= asset.size, "Download exceeded expected size");
            file.write_all(bytes)?;
            report_download(
                ctx,
                DownloadState::Running {
                    received,
                    total: asset.size,
                },
            );
            Ok(())
        };
        if simulated {
            let corrupt = std::env::var("COMMANDZTAIN_UPDATE_CORRUPT").ok().as_deref() == Some("1");
            for i in 0..TEST_CHUNKS {
                if corrupt && i == 0 {
                    write_chunk(&vec![0x44; TEST_CHUNK.len()])?;
                } else {
                    write_chunk(TEST_CHUNK)?;
                }
                tokio::time::sleep(std::time::Duration::from_millis(110)).await;
            }
        } else {
            let http = crate::proxy::apply(reqwest::Client::builder())
                .user_agent(concat!("CommandZtain/", env!("CARGO_PKG_VERSION")))
                .https_only(true)
                .connect_timeout(std::time::Duration::from_secs(10))
                .read_timeout(std::time::Duration::from_secs(30))
                .timeout(std::time::Duration::from_secs(1800))
                .redirect(reqwest::redirect::Policy::custom(|attempt| {
                    let trusted = attempt.url().scheme() == "https"
                        && matches!(
                            attempt.url().host_str(),
                            Some(
                                "github.com"
                                    | "release-assets.githubusercontent.com"
                                    | "objects.githubusercontent.com"
                            )
                        );
                    if trusted && attempt.previous().len() < 5 {
                        attempt.follow()
                    } else {
                        attempt.error("Untrusted update redirect")
                    }
                }))
                .build()?;
            let mut response = http.get(&asset.url).send().await?.error_for_status()?;
            while let Some(chunk) = response.chunk().await? {
                write_chunk(&chunk)?;
            }
        }
        drop(write_chunk);
        file.flush()?;
        file.sync_all()?;
        drop(file);
        // Verify bytes read back from disk rather than trusting the HTTP stream alone.
        let mut input = std::fs::File::open(&part)?;
        let mut hash = Sha256::new();
        let mut count = 0u64;
        let mut buf = vec![0u8; 128 * 1024];
        loop {
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            count += n as u64;
            anyhow::ensure!(count <= asset.size, "Saved file exceeds expected size");
            hash.update(&buf[..n]);
        }
        drop(input);
        verify_download(asset, count, &format!("{:x}", hash.finalize()))?;
        if simulated {
            return Ok(None);
        }
        std::fs::rename(&part, &final_path)?;
        Ok(Some(final_path))
    }
    .await;
    if simulated || result.is_err() {
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            log::warn!("Build3C cleanup failed: {e}");
        }
    }
    result
}

#[cfg(test)]
mod build3c_download_tests {
    use super::*;
    #[test]
    fn digest_and_size() {
        let fixture = notice_fixture();
        let asset = parse_release_notice(&fixture, "2.5.1", true)
            .unwrap()
            .asset
            .unwrap();
        assert!(verify_download(&asset, asset.size, &test_digest()).is_ok());
        assert!(verify_download(&asset, asset.size - 1, &test_digest()).is_err());
        assert!(verify_download(&asset, asset.size, &"0".repeat(64)).is_err());
        let mut missing = fixture.clone();
        missing["assets"][0]["digest"] = serde_json::Value::Null;
        assert!(
            parse_release_notice(&missing, "2.5.1", true)
                .unwrap()
                .asset
                .is_none()
        );
        let mut malformed = fixture.clone();
        malformed["assets"][0]["digest"] = serde_json::json!("sha256:bad");
        assert!(
            parse_release_notice(&malformed, "2.5.1", true)
                .unwrap()
                .asset
                .is_none()
        );
        let mut large = fixture.clone();
        large["assets"][0]["size"] = serde_json::json!(MAX_UPDATE_BYTES + 1);
        assert!(
            parse_release_notice(&large, "2.5.1", true)
                .unwrap()
                .asset
                .is_none()
        );
    }
}

#[cfg(test)]
mod build3b_notice_tests {
    use super::*;
    #[test]
    fn stable_release_filter() {
        let fixture = notice_fixture();
        assert_eq!(
            parse_release_notice(&fixture, "2.5.1", true)
                .unwrap()
                .version,
            "2.5.2"
        );
        assert!(parse_release_notice(&fixture, "2.5.2", true).is_none());
        assert!(parse_release_notice(&fixture, "2.6.0", true).is_none());
        let mut pre = fixture.clone();
        pre["prerelease"] = serde_json::json!(true);
        assert!(parse_release_notice(&pre, "2.5.1", true).is_none());
        let mut draft = fixture.clone();
        draft["draft"] = serde_json::json!(true);
        assert!(parse_release_notice(&draft, "2.5.1", true).is_none());
        let mut malformed = fixture.clone();
        malformed["tag_name"] = serde_json::json!("v3.0.0-beta.1");
        assert!(parse_release_notice(&malformed, "2.5.1", true).is_none());
        let mut missing = fixture.clone();
        missing["assets"] = serde_json::json!([]);
        assert!(parse_release_notice(&missing, "2.5.1", true).is_none());
        let mut wrong = fixture.clone();
        wrong["assets"][0]["browser_download_url"] =
            serde_json::json!("https://example.com/update.msi");
        assert!(parse_release_notice(&wrong, "2.5.1", true).is_none());
    }
}
// COMMANDZTAIN_V251_BUILD3D_RESTART
// Build-time trust anchor: SHA-256 of the DER-encoded signing certificate.
// An unset or invalid pin deliberately disables real MSI execution.
fn valid_signer_pin(pin: &str) -> bool {
    pin.len() == 64 && pin.bytes().all(|b| b.is_ascii_hexdigit())
}
fn update_signer_pin() -> Option<&'static str> {
    option_env!("COMMANDZTAIN_UPDATE_SIGNER_SHA256").filter(|p| valid_signer_pin(p))
}

#[cfg(windows)]
fn launch_notice_restart(notice: &ReleaseNotice, status: &DownloadState) -> anyhow::Result<()> {
    use base64::Engine as _;
    use std::os::windows::process::CommandExt;
    let DownloadState::Verified(path) = status else {
        anyhow::bail!("Download is not verified");
    };
    let exe = std::env::current_exe()?;
    let cwd = std::env::current_dir()?;
    let system =
        std::env::var_os("SystemRoot").ok_or_else(|| anyhow::anyhow!("SystemRoot unavailable"))?;
    let powershell = PathBuf::from(system).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let (package, digest, pin, public_key, signature) = if notice.simulated {
        anyhow::ensure!(
            cfg!(debug_assertions) && path.is_none(),
            "Invalid restart simulation"
        );
        (
            PathBuf::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        )
    } else {
        anyhow::ensure!(
            !cfg!(debug_assertions) && msi_installed() && portable_dir().is_none(),
            "MSI release installation required"
        );
        anyhow::ensure!(
            has_update_trust(notice),
            "Trusted publisher signature is not configured or missing"
        );
        let pin = update_signer_pin().unwrap_or("");
        let public_key = update_public_key().unwrap_or("");
        let signature = notice.signature.as_deref().unwrap_or("");
        let asset = notice
            .asset
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Missing package metadata"))?;
        let package = path
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Missing verified package"))?;
        anyhow::ensure!(
            package.file_name().and_then(|s| s.to_str()) == Some(asset.name.as_str()),
            "Unexpected package name"
        );
        anyhow::ensure!(package.is_file(), "Verified package no longer exists");
        anyhow::ensure!(
            stable_version(&notice.version)
                .zip(stable_version(env!("CARGO_PKG_VERSION")))
                .is_some_and(|(a, b)| a > b),
            "Update is not newer"
        );
        (
            package.clone(),
            asset.sha256.clone(),
            pin.to_owned(),
            public_key.to_owned(),
            signature.to_owned(),
        )
    };
    // A fixed script is encoded as UTF-16LE; all variable data is passed separately
    // via environment variables, not interpolated into PowerShell source or cmd.exe.
    let script = r###"
$ErrorActionPreference = 'Stop'
$exe = $env:CZT3D_EXE
$cwd = $env:CZT3D_CWD
$package = $env:CZT3D_PACKAGE
$expected = $env:CZT3D_DIGEST
$pin = $env:CZT3D_PIN
$publicKey = $env:CZT3D_PUBLIC_KEY
$signature = $env:CZT3D_SIGNATURE
$version = $env:CZT3D_VERSION
$simulation = $env:CZT3D_SIMULATION -eq '1'
$parentId = [int]$env:CZT3D_PARENT
$logFile = Join-Path ([IO.Path]::GetTempPath()) ('CommandZtain-Build3D-' + $parentId + '.log')
function Log([string]$message) { Add-Content -LiteralPath $logFile -Value ((Get-Date -Format o) + ' ' + $message) -Encoding UTF8 }
function Notify([string]$message) {
    try { Add-Type -AssemblyName System.Windows.Forms; [void][System.Windows.Forms.MessageBox]::Show($message, 'CommandZtain Software Update') } catch {}
}
function Read-MsiProperty($database, [string]$name) {
    $view = $database.OpenView("SELECT ``Value`` FROM ``Property`` WHERE ``Property``='$name'")
    try {
        [void]$view.Execute()
        $row = $view.Fetch()
        if ($null -eq $row) {
            throw "Missing MSI property $name"
        }
        $value = $row.StringData(1)
        if ($value -isnot [string]) {
            throw "Invalid MSI property type: $name"
        }
        return $value
    } finally {
        [void]$view.Close()
    }
}
$lock = $null
try {
    Log ('Helper started; simulation=' + $simulation)
    $parent = Get-Process -Id $parentId -ErrorAction SilentlyContinue
    if ($null -ne $parent) {
        if (-not $parent.WaitForExit(120000)) { throw 'Application did not exit within 120 seconds; update aborted.' }
        $parent.Dispose()
    }
    Log 'Original application exited.'
    if (-not $simulation) {
        if ($expected -notmatch '^[0-9a-fA-F]{64}$' -or (-not $pin -and -not $publicKey)) { throw 'Missing trusted signing or integrity metadata.' }
        if (-not (Test-Path -LiteralPath $package -PathType Leaf)) { throw 'Verified installer is missing.' }
        # Deny writes/deletion while checking and installing the package.
        $lock = [IO.File]::Open($package,[IO.FileMode]::Open,[IO.FileAccess]::Read,[IO.FileShare]::Read)
        $hash = (Get-FileHash -LiteralPath $package -Algorithm SHA256).Hash
        if ($hash -ne $expected) { throw 'SHA-256 mismatch at installation time.' }
        if ($publicKey) {
            if (-not $signature) { throw 'Missing detached publisher signature.' }
            $csp = [Security.Cryptography.CspParameters]::new(24)
            $rsa = [Security.Cryptography.RSACryptoServiceProvider]::new(3072, $csp)
            $rsa.PersistKeyInCsp = $false
            try {
                $rsa.FromXmlString([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($publicKey)))
                if ($rsa.KeySize -ne 3072) { throw 'Invalid publisher key size.' }
                $hashBytes = New-Object byte[] 32
                for ($i = 0; $i -lt 32; $i++) { $hashBytes[$i] = [Convert]::ToByte($hash.Substring(2*$i,2),16) }
                $sigBytes = [Convert]::FromBase64String($signature)
                if ($sigBytes.Length -ne 384 -or -not $rsa.VerifyHash($hashBytes, '2.16.840.1.101.3.4.2.1', $sigBytes)) { throw 'Detached publisher signature is invalid.' }
            } finally { $rsa.Dispose() }
            Log 'Detached publisher signature verified.'
        }
        if ($pin) {
            if ($pin -notmatch '^[0-9a-fA-F]{64}$') { throw 'Invalid certificate pin.' }
            $sig = Get-AuthenticodeSignature -LiteralPath $package
            if ($sig.Status -ne 'Valid' -or $null -eq $sig.SignerCertificate) { throw 'Installer Authenticode signature is not valid.' }
            $sha = [Security.Cryptography.SHA256]::Create()
            try { $actualPin = [BitConverter]::ToString($sha.ComputeHash($sig.SignerCertificate.RawData)).Replace('-','') } finally { $sha.Dispose() }
            if ($actualPin -ne $pin) { throw 'Installer signing certificate does not match the trusted publisher.' }
        }
        $wi = New-Object -ComObject WindowsInstaller.Installer
        $db = $wi.OpenDatabase($package,0)
        try {
            if ([guid](Read-MsiProperty $db 'UpgradeCode') -ne [guid]'44BC1D3A-10DA-4B2E-913B-109953462B01') { throw 'Wrong MSI upgrade identity.' }
            if ((Read-MsiProperty $db 'ProductVersion') -ne $version) { throw 'Wrong MSI product version.' }
            if ((Read-MsiProperty $db 'Manufacturer') -ne 'CommandZtain Community') { throw 'Wrong MSI manufacturer.' }
        } finally {
            [void][Runtime.InteropServices.Marshal]::ReleaseComObject($db)
            [void][Runtime.InteropServices.Marshal]::ReleaseComObject($wi)
        }
        Log 'Hash, publisher and MSI metadata verified. Starting Windows Installer.'
        $msiexec = Join-Path $env:SystemRoot 'System32\msiexec.exe'
        $msiLog = $logFile + '.msi.log'
        # No silent elevation, no forced reboot. Windows Installer handles normal consent.
        $arguments = '/i "' + $package + '" /norestart /L*v "' + $msiLog + '"'
        $install = Start-Process -FilePath $msiexec -ArgumentList $arguments -Wait -PassThru
        Log ('Windows Installer exit code: ' + $install.ExitCode)
        if ($install.ExitCode -eq 3010 -or $install.ExitCode -eq 1641) { Notify 'The update requires a Windows restart. CommandZtain will not reopen automatically.'; exit 0 }
        if ($install.ExitCode -ne 0) { throw ('Windows Installer did not complete successfully (code ' + $install.ExitCode + ').') }
    } else { Log 'Simulation only: no installer launched.' }
    if ($null -ne $lock) { $lock.Dispose(); $lock = $null }
    if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { throw 'Application executable is missing; cannot relaunch.' }
    Get-ChildItem Env: | Where-Object { $_.Name -like 'CZT3D_*' } | ForEach-Object { Remove-Item -LiteralPath ('Env:' + $_.Name) }
    Remove-Item Env:\COMMANDZTAIN_UPDATE_TEST,Env:\COMMANDZTAIN_UPDATE_CORRUPT -ErrorAction SilentlyContinue
    Start-Process -FilePath $exe -WorkingDirectory $cwd
    Log 'Relaunch requested successfully.'
} catch {
    $message = $_.Exception.Message
    try { Log ('FAILED: ' + $message) } catch {}
    Notify ($message + "`n`nNo automatic relaunch. Log: " + $logFile)
    exit 1
} finally { if ($null -ne $lock) { $lock.Dispose() } }
"###;
    let encoded = base64::engine::general_purpose::STANDARD.encode(
        script
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    );
    std::process::Command::new(powershell)
        .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
        .env("CZT3D_EXE", exe)
        .env("CZT3D_CWD", cwd)
        .env("CZT3D_PACKAGE", package)
        .env("CZT3D_DIGEST", digest)
        .env("CZT3D_PIN", pin)
        .env("CZT3D_PUBLIC_KEY", public_key)
        .env("CZT3D_SIGNATURE", signature)
        .env("CZT3D_VERSION", &notice.version)
        .env("CZT3D_PARENT", std::process::id().to_string())
        .env("CZT3D_SIMULATION", if notice.simulated { "1" } else { "0" })
        .creation_flags(0x0800_0000)
        .spawn()?;
    Ok(())
}

#[cfg(not(windows))]
fn launch_notice_restart(_: &ReleaseNotice, _: &DownloadState) -> anyhow::Result<()> {
    anyhow::bail!("Windows MSI update required")
}

#[cfg(test)]
mod build3d_restart_tests {
    use super::*;
    #[test]
    fn trust_pin_format() {
        assert!(valid_signer_pin(&"ab".repeat(32)));
        assert!(!valid_signer_pin(""));
        assert!(!valid_signer_pin(&"z".repeat(64)));
        assert!(!valid_signer_pin(&"a".repeat(40)));
    }
}

// COMMANDZTAIN_V251_BUILD3D_DETACHED_SIGNATURE
// RSA-3072 PKCS#1 v1.5 SHA-256 signatures over the exact MSI bytes.
// The public key is compiled into the app; the private key never ships.
fn update_public_key() -> Option<&'static str> {
    option_env!("COMMANDZTAIN_UPDATE_PUBLIC_KEY").filter(|key| !key.is_empty() && key.len() <= 4096)
}
fn has_update_trust(notice: &ReleaseNotice) -> bool {
    if update_public_key().is_some() {
        notice.signature.is_some()
    } else {
        update_signer_pin().is_some()
    }
}

async fn fetch_package_signature(
    release: &serde_json::Value,
    asset: &DownloadAsset,
) -> anyhow::Result<String> {
    use base64::Engine as _;
    let name = format!("{}.sig", asset.name);
    let url = format!("{}.sig", asset.url);
    let entries = release["assets"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("Missing assets"))?;
    let entry = entries
        .iter()
        .find(|a| {
            a["name"].as_str() == Some(name.as_str())
                && a["browser_download_url"].as_str() == Some(url.as_str())
                && a["state"].as_str() == Some("uploaded")
        })
        .ok_or_else(|| anyhow::anyhow!("Missing publisher signature asset"))?;
    let size = entry["size"].as_u64().unwrap_or(0);
    anyhow::ensure!(size > 0 && size <= 1024, "Invalid signature asset size");
    let http = crate::proxy::apply(reqwest::Client::builder())
        .user_agent(concat!("CommandZtain/", env!("CARGO_PKG_VERSION")))
        .https_only(true)
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.url().scheme() == "https"
                && matches!(
                    attempt.url().host_str(),
                    Some(
                        "github.com"
                            | "release-assets.githubusercontent.com"
                            | "objects.githubusercontent.com"
                    )
                )
                && attempt.previous().len() < 5
            {
                attempt.follow()
            } else {
                attempt.error("Untrusted signature redirect")
            }
        }))
        .build()?;
    let mut response = http.get(url).send().await?.error_for_status()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(
            bytes.len() + chunk.len() <= size as usize,
            "Signature response exceeded declared size"
        );
        bytes.extend_from_slice(&chunk);
    }
    anyhow::ensure!(
        bytes.len() == size as usize,
        "Incomplete signature response"
    );
    let signature = std::str::from_utf8(&bytes)?.trim();
    anyhow::ensure!(
        base64::engine::general_purpose::STANDARD
            .decode(signature)?
            .len()
            == 384,
        "Invalid RSA signature length"
    );
    Ok(signature.to_owned())
}
