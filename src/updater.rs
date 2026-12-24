//! Self-update from GitHub releases (release builds only).
//!
//! At startup a newer release is installed straight away (nothing is playing
//! yet); while running, updates are only offered in the tray menu so a set is
//! never interrupted. Applying an update hands over to a small script that
//! waits for this process to exit, swaps in the new files and starts the app.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use log::info;

use crate::paths::APP_NAME;
use crate::system;

const REPO: &str = "sergiodesa/x1-syndicate";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
#[cfg(windows)]
const ASSET: &str = "X1-Syndicate-Windows.zip";
#[cfg(not(windows))]
const ASSET: &str = "X1-Syndicate-macOS.zip";
#[cfg(windows)]
const EXE_NAME: &str = "X1 Syndicate.exe";

/// Updating only makes sense for an installed release build.
pub fn enabled() -> bool {
    !cfg!(debug_assertions) && (cfg!(windows) || app_bundle().is_some()) && !system::running_from_temporary_location()
}

fn parse(version: &str) -> (u64, u64, u64) {
    let mut p = version.trim_start_matches('v').split(['.', '-']).map(|x| x.parse().unwrap_or(0));
    (p.next().unwrap_or(0), p.next().unwrap_or(0), p.next().unwrap_or(0))
}

/// Newer (version, download url) than this build, if any.
pub fn available_update() -> Result<Option<(String, String)>, String> {
    if !enabled() {
        return Ok(None);
    }
    let release: serde_json::Value = ureq::get(&format!("https://api.github.com/repos/{REPO}/releases/latest"))
        .set("User-Agent", APP_NAME)
        .set("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(10))
        .call()
        .map_err(|e| e.to_string())?
        .into_json()
        .map_err(|e| e.to_string())?;
    let tag = release["tag_name"].as_str().unwrap_or("").trim_start_matches('v').to_string();
    let url = release["assets"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["name"] == ASSET))
        .and_then(|x| x["browser_download_url"].as_str())
        .map(String::from);
    Ok(match url {
        Some(url) if parse(&tag) > parse(VERSION) => Some((tag, url)),
        _ => None,
    })
}

fn download(url: &str, dest: &Path) -> Result<(), String> {
    let resp = ureq::get(url).set("User-Agent", APP_NAME).call().map_err(|e| e.to_string())?;
    let mut file = fs::File::create(dest).map_err(|e| e.to_string())?;
    io::copy(&mut resp.into_reader(), &mut file).map_err(|e| e.to_string())?;
    Ok(())
}

fn work_dir() -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join(format!("x1update-{}", std::process::id()));
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

/// The .app bundle this build runs from (macOS).
fn app_bundle() -> Option<PathBuf> {
    let exe = system::exe_path();
    let bundle = exe.parent()?.parent()?.parent()?.to_path_buf(); // X.app/Contents/MacOS/x
    bundle.extension().is_some_and(|e| e == "app").then_some(bundle)
}

// ── Windows ──────────────────────────────────────────────────────────────────
/// Where the Windows build lives so it can update itself without admin rights.
#[cfg(windows)]
fn home_dir() -> PathBuf {
    dirs::data_local_dir().unwrap_or_default().join(APP_NAME).join("app")
}

/// Windows: if running from somewhere else (e.g. Downloads), copy the app to
/// its own folder, add a Start Menu shortcut and relaunch from there.
/// Returns true when this process should exit.
#[cfg(windows)]
pub fn ensure_installed() -> bool {
    if !enabled() {
        return false;
    }
    let home = home_dir();
    let exe = system::exe_path();
    if exe.parent().and_then(|p| p.canonicalize().ok()) == home.canonicalize().ok() {
        return false;
    }
    info!("installing to {}", home.display());
    if fs::create_dir_all(&home).is_err() || fs::copy(&exe, home.join(EXE_NAME)).is_err() {
        return false;
    }
    let target = home.join(EXE_NAME);
    if let Some(programs) = dirs::data_dir().map(|d| d.join(r"Microsoft\Windows\Start Menu\Programs")) {
        system::powershell(&format!(
            "$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{}');$s.TargetPath='{}';$s.WorkingDirectory='{}';$s.Save()",
            programs.join(format!("{APP_NAME}.lnk")).display(),
            target.display(),
            home.display()
        ));
    }
    if system::autostart_enabled() {
        system::set_autostart(true, &target);
    }
    system::spawn_detached(&target, &[]).is_ok()
}

#[cfg(not(windows))]
pub fn ensure_installed() -> bool {
    false
}

/// Download the release and start the swap script. The caller must exit the
/// app right after this returns Ok.
pub fn apply_update(url: &str) -> Result<(), String> {
    let work = work_dir()?;
    let archive = work.join(ASSET);
    info!("downloading update {url}");
    download(url, &archive)?;
    let new = work.join("new");
    let pid = std::process::id();
    #[cfg(windows)]
    {
        let file = fs::File::open(&archive).map_err(|e| e.to_string())?;
        zip::ZipArchive::new(file).and_then(|mut z| z.extract(&new)).map_err(|e| e.to_string())?;
        if !new.join(EXE_NAME).exists() {
            return Err(format!("update archive has no {EXE_NAME}"));
        }
        let root = system::exe_path().parent().map(Path::to_path_buf).ok_or("no install folder")?;
        let script = work.join("update.ps1");
        fs::write(
            &script,
            format!(
                "while (Get-Process -Id {pid} -ErrorAction SilentlyContinue) {{ Start-Sleep -Milliseconds 300 }}\n\
                 robocopy '{new}' '{root}' /MIR /R:5 /W:1 /NFL /NDL /NJH /NJS | Out-Null\n\
                 Start-Process '{exe}'\n\
                 Remove-Item -Recurse -Force '{work}'\n",
                new = new.display(),
                root = root.display(),
                exe = root.join(EXE_NAME).display(),
                work = work.display()
            ),
        )
        .map_err(|e| e.to_string())?;
        system::spawn_detached(
            Path::new("powershell"),
            &["-NoProfile", "-WindowStyle", "Hidden", "-ExecutionPolicy", "Bypass", "-File", &script.to_string_lossy()],
        )
        .map_err(|e| e.to_string())?;
    }
    #[cfg(not(windows))]
    {
        let root = app_bundle().ok_or("not running from an app bundle")?;
        let status = std::process::Command::new("ditto")
            .args(["-x", "-k"])
            .arg(&archive)
            .arg(&new)
            .status()
            .map_err(|e| e.to_string())?;
        let bundle = new.join(format!("{APP_NAME}.app"));
        if !status.success() || !bundle.exists() {
            return Err("update archive has no app bundle".into());
        }
        let script = work.join("update.sh");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nwhile kill -0 {pid} 2>/dev/null; do sleep 0.3; done\n\
                 rm -rf \"{root}.old\"; mv \"{root}\" \"{root}.old\" && mv \"{bundle}\" \"{root}\" && rm -rf \"{root}.old\"\n\
                 open \"{root}\"\nrm -rf \"{work}\"\n",
                root = root.display(),
                bundle = bundle.display(),
                work = work.display()
            ),
        )
        .map_err(|e| e.to_string())?;
        system::spawn_detached(Path::new("/bin/sh"), &[&script.to_string_lossy()]).map_err(|e| e.to_string())?;
    }
    info!("update staged; restarting");
    Ok(())
}
