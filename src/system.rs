//! OS integration: start at login, spotting Native Instruments' hardware
//! service (it keeps the X1's screens dark), and opening folders.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::paths::APP_NAME;

const NI_PROCESSES: [&str; 3] = ["NIHardwareAgent", "NIHardwareService", "NIHostIntegrationAgent"];

pub fn exe_path() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from(APP_NAME))
}

#[cfg(windows)]
fn hidden(cmd: &mut Command) -> &mut Command {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000) // CREATE_NO_WINDOW
}

#[cfg(not(windows))]
fn hidden(cmd: &mut Command) -> &mut Command {
    cmd
}

// ── start at login ───────────────────────────────────────────────────────────
#[cfg(windows)]
mod autostart {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE};
    use winreg::RegKey;

    use super::APP_NAME;
    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

    pub fn enabled() -> bool {
        target_value().is_some()
    }

    fn target_value() -> Option<String> {
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(RUN_KEY, KEY_READ)
            .and_then(|k| k.get_value::<String, _>(APP_NAME))
            .ok()
    }

    pub fn target() -> Option<std::path::PathBuf> {
        let v = target_value()?;
        let v = v.trim();
        let path = if let Some(rest) = v.strip_prefix('"') { rest.split('"').next()? } else { v.split(" --").next()? };
        Some(std::path::PathBuf::from(path))
    }

    pub fn set(enabled: bool, exe: &std::path::Path) {
        if let Ok(key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE) {
            let _ = if enabled {
                key.set_value(APP_NAME, &format!("\"{}\" --hidden", exe.display()))
            } else {
                key.delete_value(APP_NAME)
            };
        }
    }
}

#[cfg(target_os = "macos")]
mod autostart {
    use std::path::{Path, PathBuf};

    fn agent() -> PathBuf {
        dirs::home_dir().unwrap_or_default().join("Library/LaunchAgents/com.x1syndicate.bridge.plist")
    }

    pub fn enabled() -> bool {
        agent().exists()
    }

    pub fn target() -> Option<PathBuf> {
        let text = std::fs::read_to_string(agent()).ok()?;
        let start = text.find("<array><string>")? + "<array><string>".len();
        let end = text[start..].find("</string>")? + start;
        Some(PathBuf::from(&text[start..end]))
    }

    pub fn set(enabled: bool, exe: &Path) {
        let path = agent();
        if !enabled {
            let _ = std::fs::remove_file(path);
            return;
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\"><dict>\n\
             <key>Label</key><string>com.x1syndicate.bridge</string>\n\
             <key>ProgramArguments</key><array><string>{}</string><string>--hidden</string></array>\n\
             <key>RunAtLoad</key><true/>\n\
             </dict></plist>\n",
            exe.display()
        );
        let _ = std::fs::write(path, plist);
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod autostart {
    pub fn enabled() -> bool {
        false
    }
    pub fn target() -> Option<std::path::PathBuf> {
        None
    }
    pub fn set(_enabled: bool, _exe: &std::path::Path) {}
}

pub fn autostart_enabled() -> bool {
    autostart::enabled()
}

/// macOS runs apps opened straight from Downloads from a temporary, randomised
/// copy ("App Translocation"); a login item or update pointing there breaks.
pub fn running_from_temporary_location() -> bool {
    cfg!(target_os = "macos") && exe_path().to_string_lossy().contains("/AppTranslocation/")
}

/// Whether the program the login item starts still exists.
pub fn autostart_target_exists() -> bool {
    autostart::target().is_none_or(|p| p.exists())
}

pub fn set_autostart(enabled: bool, exe: &Path) {
    autostart::set(enabled, exe)
}

// ── Native Instruments service ───────────────────────────────────────────────
/// Name of a running NI hardware service, or None.
pub fn running_ni_service() -> Option<&'static str> {
    let out = if cfg!(windows) {
        hidden(Command::new("tasklist").args(["/fo", "csv", "/nh"])).output()
    } else {
        Command::new("ps").args(["-axo", "comm"]).output()
    }
    .ok()?;
    let list = String::from_utf8_lossy(&out.stdout).to_lowercase();
    NI_PROCESSES.into_iter().find(|name| list.contains(&name.to_lowercase()))
}

pub fn open_folder(path: &Path) {
    let opener = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = Command::new(opener).arg(path).spawn();
}

/// Start a process that outlives us (used to relaunch and to update).
pub fn spawn_detached(program: &Path, args: &[&str]) -> std::io::Result<()> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW
        cmd.creation_flags(0x0000_0008 | 0x0000_0200 | 0x0800_0000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    cmd.spawn().map(|_| ())
}

/// Run a PowerShell command without a window (Windows only).
#[allow(dead_code)]
pub fn powershell(script: &str) {
    let _ = hidden(Command::new("powershell").args(["-NoProfile", "-Command", script])).status();
}
