//! Self-update and start-with-Windows.
//!
//! Every push to main is built by GitHub Actions (`.github/workflows/release.yml`) and published
//! as a GitHub release `build-<version>` holding `sigil.exe` and `latest.json`, and for Linux
//! `sigil-linux-x86_64` and `latest-linux.json`
//! (`{version, sha256, size, published_at, commit, notes}`). Release files are public, so no token
//! is ever shipped.
//! The app asks for `latest.json` at startup and every 30 minutes (one conditional request, ETag),
//! downloads a newer build next to the exe, checks its size and sha256, swaps the files and
//! restarts itself. Any failure keeps the running exe; the next check tries again.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::Notify;

/// The build this exe was made from: `<git short sha>-<UTC yyyymmddHHMM>`, set by CI.
pub const BUILD: &str = match option_env!("SIGIL_BUILD") {
    Some(b) => b,
    None => "dev",
};

/// The releases of the public repository; `SIGIL_UPDATE_URL` overrides it (for testing).
const DEFAULT_BASE: &str = "https://github.com/DemOnJR/sigil/releases";
/// What this system's build is called in a release, and the file that describes it.
const ASSET: &str = if cfg!(target_os = "linux") { "sigil-linux-x86_64" } else { "sigil.exe" };
const LATEST: &str = if cfg!(target_os = "linux") { "latest-linux.json" } else { "latest.json" };
/// How a program of this system begins.
const MAGIC: &[u8] = if cfg!(target_os = "linux") { b"\x7fELF" } else { b"MZ" };
const CHECK_EVERY: Duration = Duration::from_secs(30 * 60);
const FIRST_CHECK_AFTER: Duration = Duration::from_secs(20);
/// The new exe may take this long on a slow or busy link, as long as it keeps coming.
const DOWNLOAD_AT_MOST: Duration = Duration::from_secs(30 * 60);
const STALLED_AFTER: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Idle,
    Checking,
    UpToDate,
    /// A newer build exists but automatic updates are off.
    Available(String),
    Downloading,
    Restarting,
    Failed(String),
    /// A local build without `SIGIL_BUILD`: never replaced.
    DevBuild,
}

struct State {
    status: Status,
    last_check: Option<SystemTime>,
}

static STATE: Mutex<State> = Mutex::new(State { status: Status::Idle, last_check: None });
static AUTO: AtomicBool = AtomicBool::new(true);
static MANUAL: AtomicBool = AtomicBool::new(false);
static WAKE: OnceLock<Arc<Notify>> = OnceLock::new();
/// The version downloaded and handed to `on_ready`, which has yet to be installed.
static STAGED: Mutex<Option<String>> = Mutex::new(None);

/// What a check calls for.
enum Outcome {
    Nothing,
    /// A verified exe to swap in.
    Ready(PathBuf),
    /// The newest build is already waiting to be swapped in.
    Waiting,
}

pub fn status() -> Status {
    STATE.lock().unwrap().status.clone()
}

pub fn last_check() -> Option<SystemTime> {
    STATE.lock().unwrap().last_check
}

/// True while a check or download is under way (the settings window polls until it ends).
pub fn busy() -> bool {
    matches!(status(), Status::Checking | Status::Downloading | Status::Restarting)
}

fn set_status(status: Status) {
    STATE.lock().unwrap().status = status;
}

pub fn set_auto(on: bool) {
    AUTO.store(on, Ordering::Relaxed);
}

/// The "Check for updates" button: check now and, if there is a newer build, install it even
/// when automatic updates are off.
pub fn check_now() {
    if busy() {
        return;
    }
    MANUAL.store(true, Ordering::Relaxed);
    set_status(Status::Checking);
    if let Some(wake) = WAKE.get() {
        wake.notify_one();
    }
}

#[derive(Debug, Clone, Deserialize)]
struct Latest {
    version: String,
    sha256: String,
    size: u64,
    #[serde(default)]
    #[allow(dead_code)]
    published_at: String,
    #[serde(default)]
    #[allow(dead_code)]
    notes: Vec<String>,
}

/// The time part of a version (`abc1234-202612171530` → 202612171530), to never go backwards.
pub fn stamp(version: &str) -> Option<u64> {
    version.rsplit('-').next()?.parse().ok()
}

fn newer(remote: &str, local: &str) -> bool {
    if remote == local {
        return false;
    }
    match (stamp(remote), stamp(local)) {
        (Some(r), Some(l)) => r > l,
        _ => true,
    }
}

/// Start the update loop on the network runtime. `on_ready` is called with the verified new exe
/// when it should be swapped in; the caller picks the moment (idle) and calls [`install`].
pub fn start(rt: &tokio::runtime::Handle, on_ready: impl Fn(PathBuf) + Send + Sync + 'static) {
    let wake = WAKE.get_or_init(|| Arc::new(Notify::new())).clone();
    rt.spawn(async move {
        let client = match reqwest::Client::builder()
            .user_agent(format!("Sigil/{BUILD}"))
            .timeout(Duration::from_secs(120))
            .connect_timeout(Duration::from_secs(15))
            .build()
        {
            Ok(c) => c,
            Err(err) => {
                tracing::warn!(%err, "updater: no http client");
                return;
            }
        };
        let base = std::env::var("SIGIL_UPDATE_URL").unwrap_or_else(|_| DEFAULT_BASE.to_owned());
        let mut etag: Option<String> = None;
        let mut latest: Option<Latest> = None;
        tracing::info!(build = BUILD, %base, "updater: started");
        let mut wait = FIRST_CHECK_AFTER;
        loop {
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = wake.notified() => {}
            }
            wait = CHECK_EVERY;
            let manual = MANUAL.swap(false, Ordering::Relaxed);
            if BUILD == "dev" {
                set_status(Status::DevBuild);
                continue;
            }
            set_status(Status::Checking);
            let outcome = cycle(&client, &base, &mut etag, &mut latest, manual).await;
            STATE.lock().unwrap().last_check = Some(SystemTime::now());
            match outcome {
                Ok(Outcome::Ready(path)) => {
                    set_status(Status::Restarting);
                    on_ready(path);
                }
                Ok(Outcome::Waiting) => set_status(Status::Restarting),
                Ok(Outcome::Nothing) => {
                    let pending = latest.as_ref().filter(|l| newer(&l.version, BUILD));
                    set_status(match pending {
                        Some(l) => Status::Available(l.version.clone()),
                        None => Status::UpToDate,
                    });
                }
                Err(err) => {
                    tracing::warn!(%err, "updater: failed, keeping the running build; will retry");
                    set_status(Status::Failed(err.to_string()));
                }
            }
        }
    });
}

/// One check: fetch latest.json, and if it names a newer build (and updating is allowed) download
/// and verify it.
async fn cycle(
    client: &reqwest::Client,
    base: &str,
    etag: &mut Option<String>,
    latest: &mut Option<Latest>,
    manual: bool,
) -> anyhow::Result<Outcome> {
    let url = format!("{base}/latest/download/{LATEST}");
    let mut req = client.get(&url);
    if let (Some(tag), true) = (etag.as_deref(), latest.is_some()) {
        req = req.header(reqwest::header::IF_NONE_MATCH, tag);
    }
    let resp = req.send().await?;
    if resp.status() == reqwest::StatusCode::NOT_MODIFIED {
        tracing::info!("updater: latest.json not modified");
    } else if cfg!(target_os = "linux") && resp.status() == reqwest::StatusCode::NOT_FOUND {
        // No Linux build has succeeded yet: a later check finds it.
        tracing::info!("updater: the newest release has no Linux build yet");
        return Ok(Outcome::Nothing);
    } else {
        let resp = resp.error_for_status()?;
        let tag = resp.headers().get(reqwest::header::ETAG).and_then(|v| v.to_str().ok()).map(str::to_owned);
        let body = resp.text().await?;
        *latest = Some(serde_json::from_str(&body)?);
        // Only now: the tag of a body that never arrived would keep the older one for good.
        *etag = tag;
    }
    let Some(remote) = latest.clone() else { return Ok(Outcome::Nothing) };
    tracing::info!(current = BUILD, latest = %remote.version, "updater: checked");
    if !newer(&remote.version, BUILD) {
        return Ok(Outcome::Nothing);
    }
    if !AUTO.load(Ordering::Relaxed) && !manual {
        tracing::info!(latest = %remote.version, "updater: newer build available, automatic updates are off");
        return Ok(Outcome::Nothing);
    }
    anyhow::ensure!(
        !remote.version.is_empty() && remote.version.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.'),
        "unexpected version string"
    );
    let target = staged_path(&remote.version)?;
    if STAGED.lock().unwrap().as_deref() == Some(remote.version.as_str()) && target.exists() {
        return Ok(Outcome::Waiting);
    }
    set_status(Status::Downloading);
    // The exe gets the name it is installed from only after it has been verified.
    let part = target.with_extension("part");
    if let Some(folder) = target.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let url = format!("{base}/download/build-{}/{ASSET}", remote.version);
    let fetched = async {
        download(client, &url, &part, &remote).await?;
        std::fs::rename(&part, &target)?;
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if let Err(err) = fetched {
        std::fs::remove_file(&part).ok();
        return Err(err);
    }
    *STAGED.lock().unwrap() = Some(remote.version);
    Ok(Outcome::Ready(target))
}

fn staged_path(version: &str) -> anyhow::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    if let Some(program) = crate::package::place_for(version) {
        return Ok(sibling(&program, ".new"));
    }
    let _ = version;
    let exe = std::env::current_exe()?;
    Ok(sibling(&exe, ".new"))
}

/// `sigil.exe` → `sigil.exe.<suffix>` in the same folder (same volume, so renames are atomic).
fn sibling(exe: &Path, suffix: &str) -> PathBuf {
    let mut name: OsString = exe.file_name().unwrap_or_default().to_owned();
    name.push(suffix);
    exe.with_file_name(name)
}

async fn download(client: &reqwest::Client, url: &str, target: &Path, expect: &Latest) -> anyhow::Result<()> {
    use std::io::Write;
    tracing::info!(%url, size = expect.size, "updater: downloading");
    let request = client.get(url).timeout(DOWNLOAD_AT_MOST).send();
    let mut resp = tokio::time::timeout(STALLED_AFTER, request).await??.error_for_status()?;
    let mut file = std::fs::File::create(target)?;
    let mut hasher = Sha256::new();
    let mut written = 0u64;
    while let Some(chunk) = tokio::time::timeout(STALLED_AFTER, resp.chunk()).await?? {
        written += chunk.len() as u64;
        anyhow::ensure!(written <= expect.size, "download is larger than announced");
        hasher.update(&chunk);
        file.write_all(&chunk)?;
    }
    // On the disk before it can take the running exe's place.
    file.sync_all()?;
    drop(file);
    anyhow::ensure!(written == expect.size, "size mismatch: got {written}, expected {}", expect.size);
    let digest = hex(&hasher.finalize());
    anyhow::ensure!(digest.eq_ignore_ascii_case(&expect.sha256), "sha256 mismatch: got {digest}");
    let mut magic = [0u8; MAGIC.len()];
    std::io::Read::read_exact(&mut std::fs::File::open(target)?, &mut magic)?;
    anyhow::ensure!(magic == MAGIC, "not a program for this system");
    #[cfg(unix)]
    std::fs::set_permissions(target, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    tracing::info!(%digest, "updater: download verified");
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Swap the verified exe in, start it with the same arguments and return; the caller then exits.
/// On failure the old exe is back in place.
pub fn install(staged: &Path) -> anyhow::Result<()> {
    // From a package: the new build gets a place of its own, and there is nothing to swap.
    #[cfg(target_os = "linux")]
    if crate::package::program().is_some() {
        let program = staged.with_extension("");
        tracing::info!(program = %program.display(), "updater: installing");
        std::fs::rename(staged, &program)?;
        if let Err(err) = start_new(&program) {
            std::fs::remove_file(&program).ok();
            anyhow::bail!("could not start the new build: {err}");
        }
        tracing::info!("updater: new build started, exiting");
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    let old = sibling(&exe, ".old");
    tracing::info!(exe = %exe.display(), "updater: installing");
    std::fs::remove_file(&old).ok();
    std::fs::rename(&exe, &old).map_err(|e| anyhow::anyhow!("could not move the running exe aside: {e}"))?;
    if let Err(err) = std::fs::rename(staged, &exe) {
        std::fs::rename(&old, &exe).ok();
        anyhow::bail!("could not move the new exe into place: {err}");
    }
    if let Err(err) = start_new(&exe) {
        // Put the working build back.
        std::fs::remove_file(&exe).ok();
        std::fs::rename(&old, &exe).ok();
        anyhow::bail!("could not start the new exe: {err}");
    }
    tracing::info!("updater: new build started, exiting");
    Ok(())
}

fn start_new(exe: &Path) -> std::io::Result<std::process::Child> {
    std::process::Command::new(exe).args(std::env::args_os().skip(1)).env("SIGIL_RESTARTED", "1").spawn()
}

/// Called after a failed [`install`] so the settings window shows why.
pub fn install_failed(err: &anyhow::Error) {
    tracing::warn!(%err, "updater: install failed, keeping the running build");
    // The next check downloads it again.
    *STAGED.lock().unwrap() = None;
    set_status(Status::Failed(err.to_string()));
}

/// First thing at startup: the leftovers of an update.
pub fn clean_leftovers() {
    #[cfg(target_os = "linux")]
    if crate::package::program().is_some() {
        return crate::package::clean();
    }
    let Ok(exe) = std::env::current_exe() else { return };
    for suffix in [".old", ".new", ".part"] {
        let path = sibling(&exe, suffix);
        if path.exists() {
            match std::fs::remove_file(&path) {
                Ok(()) => tracing::info!(path = %path.display(), "updater: removed leftover"),
                Err(err) => tracing::warn!(path = %path.display(), %err, "updater: could not remove leftover"),
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// One instance at a time, and Start with Windows (HKCU\...\Run; on Linux
// an entry in ~/.config/autostart).

#[cfg(windows)]
mod system {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GetLastError};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
        RegQueryValueExW, RegSetValueExW,
    };
    use windows_sys::Win32::System::Threading::{CreateEventW, CreateMutexW, INFINITE, SetEvent, WaitForSingleObject};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Own the "one Sigil" mutex for the life of the process. A freshly updated process waits
    /// for its predecessor to exit; any other second start gives up.
    pub fn single_instance(wait: bool) -> bool {
        let name = wide("Local\\SigilOverlaySingleInstance");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(if wait { 20 } else { 0 });
        loop {
            let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
            let exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
            if !handle.is_null() && !exists {
                // Deliberately never closed: the mutex lives as long as the process.
                return true;
            }
            if !handle.is_null() {
                unsafe { CloseHandle(handle) };
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }

    /// Signalled by a second start of Sigil: the running one then shows its settings.
    const OPEN_EVENT: &str = "Local\\SigilOverlayOpenSettings";

    /// Ask the Sigil that is already running to show its settings.
    pub fn ask_open_settings() {
        let name = wide(OPEN_EVENT);
        // SAFETY: a named auto-reset event; the handle is closed after the one signal.
        unsafe {
            let handle = CreateEventW(std::ptr::null(), 0, 0, name.as_ptr());
            if !handle.is_null() {
                SetEvent(handle);
                CloseHandle(handle);
            }
        }
    }

    /// Call `open` each time another start of Sigil asks for the settings.
    pub fn on_open_settings(open: impl Fn() + Send + 'static) {
        let name = wide(OPEN_EVENT);
        // SAFETY: as above; this handle lives as long as the process.
        let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) };
        if handle.is_null() {
            return;
        }
        let handle = handle as usize;
        std::thread::Builder::new()
            .name("sigil-open-settings".into())
            .spawn(move || {
                // SAFETY: the handle above, never closed.
                while unsafe { WaitForSingleObject(handle as _, INFINITE) } == 0 {
                    open();
                }
            })
            .ok();
    }

    const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    const VALUE: &str = "Sigil";

    fn open(access: u32) -> Option<HKEY> {
        let mut key: HKEY = std::ptr::null_mut();
        let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, wide(RUN_KEY).as_ptr(), 0, access, &mut key) };
        (rc == ERROR_SUCCESS).then_some(key)
    }

    pub fn autostart_get() -> Option<String> {
        let key = open(KEY_QUERY_VALUE)?;
        let name = wide(VALUE);
        let mut kind = 0u32;
        let mut len = 0u32;
        let probe = unsafe {
            RegQueryValueExW(key, name.as_ptr(), std::ptr::null(), &mut kind, std::ptr::null_mut(), &mut len)
        };
        let mut out = None;
        if probe == ERROR_SUCCESS && kind == REG_SZ && len >= 2 {
            let mut buf = vec![0u16; (len as usize).div_ceil(2)];
            let mut bytes = len;
            let rc = unsafe {
                RegQueryValueExW(key, name.as_ptr(), std::ptr::null(), &mut kind, buf.as_mut_ptr().cast(), &mut bytes)
            };
            if rc == ERROR_SUCCESS {
                let units = (bytes as usize / 2).min(buf.len());
                out = Some(String::from_utf16_lossy(&buf[..units]).trim_end_matches('\0').to_owned());
            }
        }
        unsafe { RegCloseKey(key) };
        out
    }

    pub fn autostart_set(command: Option<&str>) -> bool {
        let Some(key) = open(KEY_SET_VALUE) else { return false };
        let name = wide(VALUE);
        let rc = match command {
            Some(cmd) => {
                let data = wide(cmd);
                unsafe { RegSetValueExW(key, name.as_ptr(), 0, REG_SZ, data.as_ptr().cast(), (data.len() * 2) as u32) }
            }
            None => unsafe { RegDeleteValueW(key, name.as_ptr()) },
        };
        unsafe { RegCloseKey(key) };
        // Deleting a value that is not there is fine.
        rc == ERROR_SUCCESS || (command.is_none() && rc == 2)
    }
}

#[cfg(target_os = "linux")]
mod system {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::sync::Mutex;

    use crate::package::{NAME, program};

    /// Whoever listens here is the one Sigil of this user. The name lives in the kernel, not on
    /// the disk: it is gone with the process, however that ends.
    static LISTENER: Mutex<Option<UnixListener>> = Mutex::new(None);

    fn address() -> std::io::Result<SocketAddr> {
        use std::os::unix::fs::MetadataExt;
        let user = std::fs::metadata("/proc/self")?.uid();
        SocketAddr::from_abstract_name(format!("sigil-overlay-{user}"))
    }

    pub fn single_instance(wait: bool) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(if wait { 20 } else { 0 });
        loop {
            match address().and_then(|a| UnixListener::bind_addr(&a)) {
                Ok(listener) => {
                    *LISTENER.lock().unwrap() = Some(listener);
                    return true;
                }
                // Whatever else went wrong is no other Sigil.
                Err(err) if err.kind() != std::io::ErrorKind::AddrInUse => return true,
                Err(_) if std::time::Instant::now() >= deadline => return false,
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(200)),
            }
        }
    }

    pub fn ask_open_settings() {
        address().and_then(|a| UnixStream::connect_addr(&a)).ok();
    }

    /// Being called is the whole message.
    pub fn on_open_settings(open: impl Fn() + Send + 'static) {
        let Some(listener) = LISTENER.lock().unwrap().take() else { return };
        std::thread::Builder::new()
            .name("sigil-open-settings".into())
            .stack_size(128 << 10)
            .spawn(move || {
                while listener.accept().is_ok() {
                    open();
                }
            })
            .ok();
    }

    fn entry() -> Option<PathBuf> {
        Some(directories::BaseDirs::new()?.config_dir().join(format!("autostart/{NAME}.desktop")))
    }

    pub fn autostart_get() -> Option<String> {
        let text = std::fs::read_to_string(entry()?);
        if let (Some(program), Err(_)) = (program(), &text) {
            // The package's own entry starts it.
            return Some(crate::startmenu::quoted(program));
        }
        let text = text.ok()?;
        text.lines().find_map(|line| line.strip_prefix("Exec=")).map(str::to_owned)
    }

    pub fn autostart_set(command: Option<&str>) -> bool {
        let Some(entry) = entry() else { return false };
        let remove = || std::fs::remove_file(&entry).map_or_else(|err| err.kind() == std::io::ErrorKind::NotFound, |()| true);
        match command {
            Some(_) if program().is_some() => remove(),
            Some(command) => {
                let text = format!("[Desktop Entry]\nType=Application\nName=Sigil POE2 Overlay\nExec={command}\nIcon={NAME}\nX-GNOME-Autostart-enabled=true\n");
                entry.parent().is_some_and(|dir| std::fs::create_dir_all(dir).is_ok()) && std::fs::write(&entry, text).is_ok()
            }
            // The package starts Sigil for everyone: this file in its place says not for this user.
            None if program().is_some() => {
                let text = "[Desktop Entry]\nType=Application\nName=Sigil POE2 Overlay\nHidden=true\n";
                entry.parent().is_some_and(|dir| std::fs::create_dir_all(dir).is_ok()) && std::fs::write(&entry, text).is_ok()
            }
            None => remove(),
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod system {
    pub fn single_instance(_: bool) -> bool {
        true
    }
    pub fn ask_open_settings() {}
    pub fn on_open_settings(_: impl Fn() + Send + 'static) {}
    pub fn autostart_get() -> Option<String> {
        None
    }
    pub fn autostart_set(_: Option<&str>) -> bool {
        false
    }
}

/// Ask the Sigil that is already running to show its settings (a second start does this).
pub fn ask_open_settings() {
    system::ask_open_settings();
}

/// Call `open` each time another start of Sigil asks for the settings.
pub fn on_open_settings(open: impl Fn() + Send + 'static) {
    system::on_open_settings(open);
}

/// Take the single-instance lock; false = another Sigil is running, so this one should exit.
/// A process started by the updater waits for the old one to go.
pub fn single_instance() -> bool {
    system::single_instance(std::env::var_os("SIGIL_RESTARTED").is_some())
}

fn run_command() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    #[cfg(target_os = "linux")]
    let exe = crate::package::program().map_or(exe, Path::to_owned);
    #[cfg(target_os = "linux")]
    return Some(crate::startmenu::quoted(&exe));
    #[cfg(not(target_os = "linux"))]
    Some(format!("\"{}\"", exe.display()))
}

/// Add or remove the Run entry.
pub fn set_autostart(on: bool) {
    let ok = if on { run_command().is_some_and(|cmd| system::autostart_set(Some(&cmd))) } else { system::autostart_set(None) };
    tracing::info!(on, ok, "start with Windows");
}

/// At startup, when Start with Windows is on: make the entry point at this exe (it moved, or it
/// was never written). When it is off nothing is touched.
pub fn sync_autostart(wanted: bool) {
    if !wanted {
        return;
    }
    let Some(cmd) = run_command() else { return };
    if system::autostart_get().as_deref() != Some(cmd.as_str()) {
        let ok = system::autostart_set(Some(&cmd));
        tracing::info!(%cmd, ok, "start with Windows: entry written");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_never_goes_backwards() {
        assert!(newer("abc1234-202612171530", "def5678-202612171500"));
        assert!(!newer("abc1234-202612171400", "def5678-202612171500"));
        assert!(!newer("abc1234-202612171530", "abc1234-202612171530"));
        assert!(newer("abc1234", "dev"));
    }

    #[test]
    fn sibling_keeps_the_folder() {
        let p = sibling(Path::new("C:\\a\\sigil.exe"), ".old");
        assert_eq!(p, PathBuf::from("C:\\a\\sigil.exe.old"));
    }
}
