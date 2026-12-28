//! Sigil's entry in the Start menu, so Windows search finds it. Sigil is one file without an
//! installer, and Windows only lists programs that have a shortcut there: at startup Sigil
//! writes one that points at wherever its exe is now.

/// The shortcut's file name, which is also what search shows.
const NAME: &str = "Sigil POE2 Overlay.lnk";

/// Write or repair the shortcut on a thread of its own (the shell calls can take a moment).
/// A local development build leaves the Start menu alone unless `SIGIL_START_MENU` is set.
pub fn sync() {
    if crate::updater::BUILD == "dev" && std::env::var_os("SIGIL_START_MENU").is_none() {
        return;
    }
    std::thread::Builder::new()
        .name("sigil-start-menu".into())
        .spawn(|| match imp::sync(NAME) {
            Ok(true) => tracing::info!("Start menu shortcut written"),
            Ok(false) => {}
            Err(err) => tracing::warn!(%err, "could not write the Start menu shortcut"),
        })
        .ok();
}

/// Take the shortcut away again.
#[cfg(windows)]
pub fn remove() {
    if let Some(folder) = imp::programs() {
        std::fs::remove_file(folder.join(NAME)).ok();
    }
}

#[cfg(windows)]
mod imp {
    use std::path::PathBuf;

    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, STGM_READ};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::{HSTRING, Interface};

    /// The per-user Programs folder of the Start menu.
    pub fn programs() -> Option<PathBuf> {
        Some(PathBuf::from(std::env::var_os("APPDATA")?).join("Microsoft\\Windows\\Start Menu\\Programs"))
    }

    /// `Ok(true)` when the shortcut was written, `Ok(false)` when it already pointed here.
    pub fn sync(name: &str) -> anyhow::Result<bool> {
        let exe = std::env::current_exe()?;
        let folder = programs().ok_or_else(|| anyhow::anyhow!("no APPDATA"))?;
        if !folder.is_dir() {
            anyhow::bail!("{} is not a folder", folder.display());
        }
        let file = folder.join(name);
        // SAFETY: COM is initialised for this thread first and released last; every pointer
        // passed is a live local, and the buffer's length is the one given.
        unsafe {
            let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let result = (|| -> anyhow::Result<bool> {
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
                let persist: IPersistFile = link.cast()?;
                if file.exists() && persist.Load(&HSTRING::from(file.as_os_str()), STGM_READ).is_ok() {
                    let mut buf = [0u16; 1024];
                    if link.GetPath(&mut buf, std::ptr::null_mut(), 0).is_ok() {
                        let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
                        if PathBuf::from(String::from_utf16_lossy(&buf[..n])) == exe {
                            return Ok(false);
                        }
                    }
                }
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
                link.SetPath(&HSTRING::from(exe.as_os_str()))?;
                // Started from the Start menu, Sigil shows its settings (it has no other window).
                link.SetArguments(&HSTRING::from("--settings"))?;
                if let Some(dir) = exe.parent() {
                    link.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()))?;
                }
                link.SetDescription(&HSTRING::from("Price overlay for Path of Exile 2"))?;
                link.cast::<IPersistFile>()?.Save(&HSTRING::from(file.as_os_str()), true)?;
                Ok(true)
            })();
            if init.is_ok() {
                CoUninitialize();
            }
            result
        }
    }
}

/// A path as the `Exec` line of a desktop entry wants it.
#[cfg(target_os = "linux")]
pub fn quoted(exe: &std::path::Path) -> String {
    let mut out = String::from("\"");
    for c in exe.to_string_lossy().chars() {
        match c {
            // Escaped once for the quotes and once more for the file.
            '"' | '`' | '$' => out.extend(['\\', '\\', c]),
            '\\' => out.push_str("\\\\\\\\"),
            '%' => out.push_str("%%"),
            c => out.push(c),
        }
    }
    out + "\""
}

/// On Linux: a desktop entry and Sigil's icon, in the user's own folders.
#[cfg(target_os = "linux")]
mod imp {
    use crate::package::{NAME, program};

    /// Ours for sure: another program can have a file of the same name.
    fn remove_own(entry: &std::path::Path) {
        if std::fs::read_to_string(entry).is_ok_and(|text| text.contains("Name=Sigil POE2 Overlay\n")) {
            std::fs::remove_file(entry).ok();
        }
    }

    pub fn sync(_: &str) -> anyhow::Result<bool> {
        let dirs = directories::BaseDirs::new().ok_or_else(|| anyhow::anyhow!("no home folder"))?;
        let entry = dirs.data_dir().join(format!("applications/{NAME}.desktop"));
        // The first Linux build called them `sigil`, which is also the name of an e-book editor.
        remove_own(&dirs.data_dir().join("applications/sigil.desktop"));
        remove_own(&dirs.config_dir().join("autostart/sigil.desktop"));
        if program().is_some() {
            // The package has its own entry, which one left by the single file would hide.
            remove_own(&entry);
            return crate::package::desktop_shortcut();
        }
        let exe = std::env::current_exe()?;
        let text = format!(
            "[Desktop Entry]\nType=Application\nName=Sigil POE2 Overlay\nComment=Price overlay for Path of Exile 2\nExec={} --settings\nIcon={NAME}\nCategories=Game;Utility;\nTerminal=false\nStartupWMClass={NAME}\n",
            super::quoted(&exe)
        );
        if std::fs::read_to_string(&entry).is_ok_and(|old| old == text) {
            return Ok(false);
        }
        let icons = dirs.data_dir().join("icons/hicolor/256x256/apps");
        std::fs::create_dir_all(&icons)?;
        let mut picture = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(icons.join(format!("{NAME}.png")))?), 256, 256);
        picture.set_color(png::ColorType::Rgba);
        picture.set_depth(png::BitDepth::Eight);
        picture.write_header()?.write_image_data(&crate::icon::rgba(256))?;
        std::fs::create_dir_all(entry.parent().unwrap_or(dirs.data_dir()))?;
        std::fs::write(&entry, text)?;
        Ok(true)
    }

    #[cfg(test)]
    #[test]
    fn paths_are_quoted_for_a_desktop_entry() {
        let quoted = |path: &str| super::quoted(std::path::Path::new(path));
        assert_eq!(quoted("/home/a b/sigil"), "\"/home/a b/sigil\"");
        assert_eq!(quoted("/x/100%$/s"), "\"/x/100%%\\\\$/s\"");
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    pub fn sync(_: &str) -> anyhow::Result<bool> {
        Ok(false)
    }
}
