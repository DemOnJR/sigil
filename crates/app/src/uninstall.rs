//! "Uninstall Sigil" in the settings: takes away every file Sigil put on this computer (settings,
//! prices and pictures kept on disk, shortcuts, the start with the system) and the program
//! itself. The last step runs with nothing else of Sigil alive that could write a file again.

use std::path::Path;

/// Remove Sigil and end it. Comes back only when nothing was removed, with the reason.
pub fn run() -> anyhow::Error {
    tracing::info!("uninstalling");
    match imp::run() {
        Ok(never) => match never {},
        Err(err) => {
            tracing::warn!(%err, "not uninstalled");
            err
        }
    }
}

/// What an update can leave beside a program that is a single file.
const BESIDE: [&str; 3] = [".old", ".new", ".part"];

fn beside(exe: &Path, suffix: &str) -> std::path::PathBuf {
    let mut name = exe.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

#[cfg(target_os = "linux")]
pub use imp::finish;

#[cfg(target_os = "linux")]
mod imp {
    use std::convert::Infallible;
    use std::path::{Path, PathBuf};

    use anyhow::Context;

    use super::{BESIDE, beside};
    use crate::package::{NAME, program};

    /// Told to the program as it starts again only to remove what is left.
    const FINISH: &str = "--finish-uninstall";

    pub fn run() -> anyhow::Result<Infallible> {
        use std::os::unix::process::CommandExt;
        let packaged = program().is_some();
        if packaged {
            // The package stops a running Sigil by its name, and this one still has work to do.
            std::fs::write("/proc/self/comm", "sigil-uninstall").ok();
            let asked = std::process::Command::new("pkexec").args(["dpkg", "--purge", NAME]).output();
            if !asked.as_ref().is_ok_and(|out| out.status.success()) {
                std::fs::write("/proc/self/comm", NAME).ok();
            }
            let out = asked.context("the system could not ask for your password")?;
            match out.status.code() {
                Some(0) => {}
                Some(126 | 127) => anyhow::bail!("it needs your password, and none was given"),
                _ => anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("dpkg failed")),
            }
        }
        // The same program in place of this one: every other thread is gone, and the link works
        // even when the package took the file along.
        let failed = std::process::Command::new("/proc/self/exe").args([FINISH, if packaged { "package" } else { "file" }]).exec();
        Err(failed.into())
    }

    /// The last step, when this start of Sigil is one: true means there is nothing more to do.
    pub fn finish() -> bool {
        let mut args = std::env::args().skip(1);
        if args.next().as_deref() != Some(FINISH) {
            return false;
        }
        if let Some(dirs) = directories::BaseDirs::new() {
            let desktop = directories::UserDirs::new().and_then(|d| d.desktop_dir().map(Path::to_owned));
            for left in remove(dirs.config_dir(), dirs.data_dir(), desktop.as_deref()) {
                eprintln!("could not remove {}", left.display());
            }
        }
        if args.next().as_deref() == Some("file") && crate::updater::BUILD != "dev" && let Ok(exe) = std::env::current_exe() {
            std::fs::remove_file(&exe).ok();
            BESIDE.iter().for_each(|suffix| _ = std::fs::remove_file(beside(&exe, suffix)));
        }
        true
    }

    /// Everything of Sigil's in the user's folders. Returns what is still there.
    fn remove(config: &Path, data: &Path, desktop: Option<&Path>) -> Vec<PathBuf> {
        let folders = [config.join("sigil"), data.join(NAME)];
        let icons = data.join("icons/hicolor/256x256/apps");
        let mut files = vec![icons.join(format!("{NAME}.png"))];
        let mut entries = vec![config.join(format!("autostart/{NAME}.desktop")), data.join(format!("applications/{NAME}.desktop"))];
        entries.extend(desktop.map(|d| d.join(format!("{NAME}.desktop"))));
        // The first Linux build called them `sigil`, as an e-book editor does: only if it is ours.
        let first = [config.join("autostart/sigil.desktop"), data.join("applications/sigil.desktop")];
        let ours = |entry: &PathBuf| std::fs::read_to_string(entry).is_ok_and(|text| text.contains("Name=Sigil POE2 Overlay\n"));
        if first.iter().any(ours) {
            files.push(icons.join("sigil.png"));
        }
        files.extend(first.into_iter().chain(entries).filter(ours));
        folders.iter().for_each(|folder| _ = std::fs::remove_dir_all(folder));
        files.iter().for_each(|file| _ = std::fs::remove_file(file));
        // Folders made for the icon: one with anything in it stays.
        for folder in icons.ancestors().take_while(|folder| *folder != data) {
            if std::fs::remove_dir(folder).is_err() {
                break;
            }
        }
        folders.into_iter().chain(files).filter(|path| path.symlink_metadata().is_ok()).collect()
    }

    #[cfg(test)]
    #[test]
    fn only_what_is_sigils_goes() {
        let home = std::env::temp_dir().join(format!("sigil-uninstall-{}", std::process::id()));
        let (config, data, desktop) = (home.join("config"), home.join("data"), home.join("Desktop"));
        let put = |file: PathBuf, text: &str| {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        };
        let ours = "[Desktop Entry]\nName=Sigil POE2 Overlay\n";
        put(config.join("sigil/config.toml"), "");
        put(config.join("sigil/icons/a.png"), "");
        put(data.join("sigil-poe2/builds/a-1/sigil-poe2"), "");
        put(data.join("icons/hicolor/256x256/apps/sigil-poe2.png"), "");
        put(config.join("autostart/sigil-poe2.desktop"), ours);
        put(data.join("applications/sigil-poe2.desktop"), ours);
        put(desktop.join("sigil-poe2.desktop"), ours);
        // The e-book editor's, and another program's.
        put(data.join("applications/sigil.desktop"), "[Desktop Entry]\nName=Sigil\n");
        put(data.join("icons/hicolor/48x48/apps/other.png"), "");
        put(desktop.join("notes.txt"), "");
        assert_eq!(remove(&config, &data, Some(&desktop)), Vec::<PathBuf>::new());
        let mut left = Vec::new();
        let mut look = vec![home.clone()];
        while let Some(folder) = look.pop() {
            for entry in std::fs::read_dir(folder).unwrap().flatten() {
                if entry.path().is_dir() { look.push(entry.path()) } else { left.push(entry.path()) }
            }
        }
        left.sort();
        assert_eq!(left, [desktop.join("notes.txt"), data.join("applications/sigil.desktop"), data.join("icons/hicolor/48x48/apps/other.png")]);
        std::fs::remove_dir_all(home).unwrap();
    }
}

#[cfg(windows)]
mod imp {
    use std::convert::Infallible;
    use std::os::windows::process::CommandExt;
    use std::path::Path;

    use super::{BESIDE, beside};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// Windows keeps the file of a running program. A command window nobody sees tries for a
    /// minute to remove `exe`, which works once Sigil has ended, and then the folder of settings.
    fn remove_after(exe: &Path, folder: &Path) -> std::io::Result<std::process::Child> {
        // The paths go in its environment: there they can hold any character, and `!` reads them.
        let script = "/d /v:on /s /c \"for /l %i in (1,1,60) do (ping -n 2 127.0.0.1 >nul \
                      & del /f /q \"!SIGIL_EXE!\" 2>nul \
                      & if not exist \"!SIGIL_EXE!\" (rmdir /s /q \"!SIGIL_FOLDER!\" 2>nul \
                      & if not exist \"!SIGIL_FOLDER!\" exit))\"";
        std::process::Command::new("cmd.exe")
            .raw_arg(script)
            .env("SIGIL_EXE", exe)
            .env("SIGIL_FOLDER", folder)
            .current_dir(std::env::temp_dir())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
    }

    pub fn run() -> anyhow::Result<Infallible> {
        anyhow::ensure!(crate::updater::BUILD != "dev", "this is a local development build");
        let exe = std::env::current_exe()?;
        // %APPDATA%\sigil, which holds only the folder `config`.
        let dirs = directories::ProjectDirs::from("", "", "sigil").ok_or_else(|| anyhow::anyhow!("no settings folder"))?;
        let folder = dirs.config_dir().parent().filter(|p| p.ends_with("sigil")).unwrap_or(dirs.config_dir());
        remove_after(&exe, folder)?;
        crate::updater::set_autostart(false);
        crate::startmenu::remove();
        BESIDE.iter().for_each(|suffix| _ = std::fs::remove_file(beside(&exe, suffix)));
        std::process::exit(0)
    }

    #[cfg(test)]
    #[test]
    fn the_program_and_its_folder_go_once_it_has_ended() {
        let home = std::env::temp_dir().join(format!("sigil & (uninstall) 100% ü {}", std::process::id()));
        let (exe, folder) = (home.join("my sigil.exe"), home.join("sigil"));
        std::fs::create_dir_all(folder.join("config/icons")).unwrap();
        std::fs::write(folder.join("config/icons/a.png"), "").unwrap();
        std::fs::write(home.join("other.txt"), "").unwrap();
        // A program that runs for about three seconds stands in for Sigil.
        let ping = Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32/ping.exe");
        std::fs::copy(ping, &exe).unwrap();
        let mut running = std::process::Command::new(&exe).args(["-n", "4", "127.0.0.1"]).spawn().unwrap();
        remove_after(&exe, &folder).unwrap().wait().unwrap();
        assert!(running.try_wait().unwrap().is_some(), "removed only after it ended");
        assert!(!exe.exists() && !folder.exists());
        assert!(home.join("other.txt").exists());
        std::fs::remove_dir_all(home).unwrap();
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    pub fn run() -> anyhow::Result<std::convert::Infallible> {
        anyhow::bail!("not on this system")
    }
}
