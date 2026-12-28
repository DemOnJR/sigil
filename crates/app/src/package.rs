//! Sigil installed from its Debian package (`packaging/linux`). The program then belongs to the
//! system and Sigil can't replace it: newer builds go to a folder of the user's own, and
//! `/usr/bin/sigil-poe2` starts the newest one. The menu entry and the start with the system come
//! with the package; the shortcut on the desktop is made here, once.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::updater::{BUILD, stamp};

/// Called `sigil-poe2`, because Debian's `sigil` is an editor for e-books.
pub const NAME: &str = "sigil-poe2";
const PROGRAM: &str = "/usr/bin/sigil-poe2";

fn data() -> Option<PathBuf> {
    Some(directories::BaseDirs::new()?.data_dir().join(NAME))
}

/// Where the user's own newer builds are, each in a folder named after its version.
fn builds() -> Option<PathBuf> {
    Some(data()?.join("builds"))
}

/// This program's file. When the package was upgraded meanwhile, Linux says the old one is deleted.
fn running() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.to_str().and_then(|path| path.strip_suffix(" (deleted)")).map_or(exe.clone(), PathBuf::from))
}

/// The program of the package, when this is it or one of its newer builds.
pub fn program() -> Option<&'static Path> {
    let program = Path::new(PROGRAM);
    let exe = running()?;
    (exe == program || (program.exists() && exe.starts_with(builds()?))).then_some(program)
}

/// Where a newer build goes when Sigil comes from the package.
pub fn place_for(version: &str) -> Option<PathBuf> {
    program()?;
    Some(builds()?.join(version).join(NAME))
}

/// The newest build in `folder` that is newer than `than`.
fn newest(folder: &Path, than: u64) -> Option<PathBuf> {
    let found = std::fs::read_dir(folder).ok()?.flatten().filter_map(|entry| {
        let program = entry.path().join(NAME);
        let at = stamp(entry.file_name().to_str()?)?;
        (at > than && program.is_file()).then_some((at, program))
    });
    found.max().map(|(_, program)| program)
}

/// The package's program hands over to a newer build, if there is one. Returns when there is none.
pub fn hand_over() {
    use std::os::unix::process::CommandExt;
    if running().as_deref() != Some(Path::new(PROGRAM)) {
        return;
    }
    let newer = stamp(BUILD).zip(builds()).and_then(|(this, folder)| newest(&folder, this));
    if let Some(program) = newer {
        let err = std::process::Command::new(&program).args(std::env::args_os().skip(1)).exec();
        eprintln!("could not start {}: {err}", program.display());
    }
}

/// Remove the builds this one replaces.
pub fn clean() {
    let (Some(_), Some(this), Some(folder)) = (program(), stamp(BUILD), builds()) else { return };
    let running = running().unwrap_or_default();
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let at = entry.file_name().to_str().and_then(stamp);
        // One without a program is a download that never finished.
        let whole = entry.path().join(NAME).is_file();
        if !running.starts_with(entry.path()) && (at.is_none_or(|at| at <= this) || !whole) {
            std::fs::remove_dir_all(entry.path()).ok();
        }
    }
}

/// Put Sigil on the desktop, the first time only: removed by the player, it stays away.
pub fn desktop_shortcut() -> anyhow::Result<bool> {
    let (Some(_), Some(data), Some(dirs)) = (program(), data(), directories::UserDirs::new()) else { return Ok(false) };
    let done = data.join("desktop-shortcut-made");
    let Some(desktop) = dirs.desktop_dir().filter(|d| d.is_dir() && *d != dirs.home_dir()) else { return Ok(false) };
    if done.exists() {
        return Ok(false);
    }
    let shortcut = desktop.join(format!("{NAME}.desktop"));
    std::fs::copy(format!("/usr/share/applications/{NAME}.desktop"), &shortcut)?;
    std::fs::set_permissions(&shortcut, PermissionsExt::from_mode(0o755))?;
    // GNOME starts a file on the desktop only once it is marked as trusted; others don't ask.
    std::process::Command::new("gio").args(["set", "-t", "string"]).arg(&shortcut).args(["metadata::trusted", "true"]).output().ok();
    std::fs::create_dir_all(&data)?;
    std::fs::write(done, "")?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_build_is_started_and_never_an_older_one() {
        let folder = std::env::temp_dir().join(format!("sigil-builds-{}", std::process::id()));
        for version in ["aaaaaaa-202612010000", "bbbbbbb-202612030000", "ccccccc-202612020000"] {
            std::fs::create_dir_all(folder.join(version)).unwrap();
            std::fs::write(folder.join(version).join(NAME), "").unwrap();
        }
        // A download that never finished, and something else.
        std::fs::create_dir_all(folder.join("ddddddd-202612040000")).unwrap();
        std::fs::create_dir_all(folder.join("other")).unwrap();
        assert_eq!(newest(&folder, 202612010000), Some(folder.join("bbbbbbb-202612030000").join(NAME)));
        assert_eq!(newest(&folder, 202612030000), None);
        assert_eq!(newest(&folder.join("none"), 0), None);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
