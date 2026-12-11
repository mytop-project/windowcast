//! Starting the app with the computer, out of sight in the tray
//! (`--no-window`): an XDG autostart entry on Linux, the user's Run key on
//! Windows. Kept in step with the "Start with this computer" setting each
//! time the app starts and whenever the setting changes.

/// What starts the app hidden: this program, or the single-file build that
/// contains it.
fn command() -> Result<(std::path::PathBuf, Vec<&'static str>), String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?;
    #[cfg(target_os = "linux")]
    {
        // Run from the single-file build, this program is inside a mount
        // that is gone once it ends: start the file itself.
        if let Some(file) = ["RUNIMAGE", "APPIMAGE"]
            .iter()
            .find_map(|key| std::env::var_os(key).filter(|path| !path.is_empty()))
        {
            return Ok((file.into(), vec!["app", "--no-window"]));
        }
        if std::env::var_os("RUNDIR").is_some_and(|dir| exe.starts_with(dir)) {
            return Err("install windowcast first to start it with the computer".into());
        }
    }
    Ok((exe, vec!["--no-window"]))
}

/// Starts the app with the computer, or stops doing so.
pub fn set(on: bool) -> Result<(), String> {
    platform::set(on)
}

#[cfg(target_os = "linux")]
mod platform {
    use std::path::PathBuf;

    fn entry() -> Option<PathBuf> {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
        Some(config.join("autostart").join("windowcast-app.desktop"))
    }

    /// A word of an `Exec` line, quoted as the desktop entry spec says.
    fn quote(word: &str) -> String {
        let mut quoted = String::from("\"");
        for c in word.chars() {
            if matches!(c, '"' | '`' | '$' | '\\') {
                quoted.push('\\');
            }
            quoted.push(c);
        }
        quoted.push('"');
        quoted
    }

    pub fn set(on: bool) -> Result<(), String> {
        let path = entry().ok_or("no home folder to start from")?;
        if !on {
            return match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    Err(format!("cannot remove {}: {e}", path.display()))
                }
                _ => Ok(()),
            };
        }
        let (program, args) = super::command()?;
        let mut exec = quote(&program.to_string_lossy());
        for arg in args {
            exec.push(' ');
            exec.push_str(arg);
        }
        let text = format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name=windowcast\n\
             Comment=Share this computer and connect to your others\n\
             Exec={exec}\n\
             Icon=video-display\n\
             X-KDE-Wayland-Interfaces=org_kde_plasma_window_management,zkde_screencast_unstable_v1,org_kde_kwin_fake_input\n\
             X-GNOME-Autostart-enabled=true\n"
        );
        if std::fs::read_to_string(&path).is_ok_and(|old| old == text) {
            return Ok(());
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
        }
        std::fs::write(&path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn exec_words_are_quoted() {
            assert_eq!(super::quote("/opt/my app/w$x"), "\"/opt/my app/w\\$x\"");
        }
    }
}

#[cfg(windows)]
mod platform {
    use windows::core::w;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{
        RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ,
    };

    const RUN: windows::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    const VALUE: windows::core::PCWSTR = w!("windowcast");

    pub fn set(on: bool) -> Result<(), String> {
        unsafe {
            if !on {
                let result = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, VALUE);
                return if result == ERROR_SUCCESS || result == ERROR_FILE_NOT_FOUND {
                    Ok(())
                } else {
                    Err(format!("cannot stop starting with Windows: {result:?}"))
                };
            }
            let (program, args) = super::command()?;
            let line = format!("\"{}\" {}", program.display(), args.join(" "));
            let wide: Vec<u16> = line.encode_utf16().chain([0]).collect();
            let result = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN,
                VALUE,
                REG_SZ.0,
                Some(wide.as_ptr().cast()),
                (wide.len() * 2) as u32,
            );
            if result == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(format!("cannot start with Windows: {result:?}"))
            }
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod platform {
    pub fn set(on: bool) -> Result<(), String> {
        if on {
            Err("starting with the computer is not supported here".into())
        } else {
            Ok(())
        }
    }
}
