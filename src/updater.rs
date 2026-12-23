use crate::error::AppError;
use serde_json::Value;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

const GITHUB_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/satyakiabhijit/anyprint/releases/latest";
const RELEASES_PAGE_URL: &str = "https://github.com/satyakiabhijit/anyprint/releases";
const INSTALLER_ASSET_NAME: &str = "AnyPrint-Setup-x64.exe";
const PORTABLE_ZIP_ASSET_NAME: &str = "AnyPrint-Windows-x64.zip";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Metadata for a published GitHub Release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub version: String,
    pub notes: String,
    pub html_url: String,
    pub installer_url: Option<String>,
    pub portable_zip_url: Option<String>,
}

/// Outcome of checking GitHub Releases against the running version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    UpToDate { current_version: String },
    Available(ReleaseInfo),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallMode {
    Installer,
    PortableZip,
}

/// Parses a semver-like string (`"0.1.8"`, `"v0.2.0"`, `"v1.2.3-beta.1"`) into `(major, minor, patch)`.
pub fn parse_semver(version: &str) -> Option<(u32, u32, u32)> {
    let trimmed = version.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?.trim();
    if core.is_empty() {
        return None;
    }
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next().map_or(Some(0), |p| p.parse::<u32>().ok())?;
    let patch = parts.next().map_or(Some(0), |p| p.parse::<u32>().ok())?;
    Some((major, minor, patch))
}

/// Returns true when `candidate` is strictly newer than `current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

/// Parses a GitHub `/releases/latest` JSON payload into [`ReleaseInfo`].
pub fn parse_github_release_json(json_str: &str) -> Result<ReleaseInfo, AppError> {
    let root: Value = serde_json::from_str(json_str)
        .map_err(|e| AppError::Processing(format!("Invalid GitHub release response: {e}")))?;

    let tag_name = root
        .get("tag_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AppError::Processing("GitHub release response is missing tag_name.".to_owned())
        })?
        .to_owned();

    let (maj, min, pat) = parse_semver(&tag_name).ok_or_else(|| {
        AppError::Processing(format!("Unrecognized release version tag: {tag_name}"))
    })?;
    let version = format!("{maj}.{min}.{pat}");

    let notes = root
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();

    let html_url = root
        .get("html_url")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| RELEASES_PAGE_URL.to_owned());

    let mut installer_url = None;
    let mut portable_zip_url = None;
    if let Some(assets) = root.get("assets").and_then(Value::as_array) {
        for asset in assets {
            let name = asset.get("name").and_then(Value::as_str).unwrap_or("");
            let url = asset
                .get("browser_download_url")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if name.eq_ignore_ascii_case(INSTALLER_ASSET_NAME) {
                installer_url = url;
            } else if name.eq_ignore_ascii_case(PORTABLE_ZIP_ASSET_NAME) {
                portable_zip_url = url;
            }
        }
    }

    Ok(ReleaseInfo {
        tag_name,
        version,
        notes,
        html_url,
        installer_url,
        portable_zip_url,
    })
}

/// Checks GitHub Releases for a newer published version of AnyPrint.
pub fn check_for_updates() -> Result<UpdateCheckOutcome, AppError> {
    let json_text = fetch_url_text(GITHUB_LATEST_RELEASE_API)?;
    let info = parse_github_release_json(&json_text)?;

    if is_newer_version(CURRENT_VERSION, &info.version) {
        Ok(UpdateCheckOutcome::Available(info))
    } else {
        Ok(UpdateCheckOutcome::UpToDate {
            current_version: CURRENT_VERSION.to_owned(),
        })
    }
}

/// Determines whether the running binary was installed via Inno Setup (`unins000.exe` adjacent)
/// or is running standalone/portable.
pub fn detect_install_mode_for_exe(exe_path: &Path) -> InstallMode {
    if let Some(dir) = exe_path.parent() {
        if dir.join("unins000.exe").exists() {
            return InstallMode::Installer;
        }
    }
    InstallMode::PortableZip
}

/// Chooses the best download URL and corresponding mode for the given release and current binary.
pub fn select_update_asset(
    release: &ReleaseInfo,
    preferred: InstallMode,
) -> Option<(InstallMode, &str)> {
    match preferred {
        InstallMode::Installer => release
            .installer_url
            .as_deref()
            .map(|u| (InstallMode::Installer, u))
            .or_else(|| {
                release
                    .portable_zip_url
                    .as_deref()
                    .map(|u| (InstallMode::PortableZip, u))
            }),
        InstallMode::PortableZip => release
            .portable_zip_url
            .as_deref()
            .map(|u| (InstallMode::PortableZip, u))
            .or_else(|| {
                release
                    .installer_url
                    .as_deref()
                    .map(|u| (InstallMode::Installer, u))
            }),
    }
}

/// Downloads the latest release asset to `%TEMP%\AnyPrint-Update`, verifies it, and spawns a
/// detached background script that completes the upgrade and relaunches AnyPrint once this
/// process exits.
pub fn download_and_launch_update(release: &ReleaseInfo) -> Result<(), AppError> {
    let current_exe = std::env::current_exe()
        .map_err(|e| AppError::Processing(format!("Could not locate current executable: {e}")))?;

    let preferred_mode = detect_install_mode_for_exe(&current_exe);
    let Some((mode, url)) = select_update_asset(release, preferred_mode) else {
        return Err(AppError::Processing(format!(
            "Release {} is published, but its Windows download is still building on GitHub. Please try again in 2-3 minutes.",
            release.tag_name
        )));
    };

    let update_dir = std::env::temp_dir().join("AnyPrint-Update");
    let _ = fs::remove_dir_all(&update_dir);
    fs::create_dir_all(&update_dir)
        .map_err(|e| AppError::Processing(format!("Could not create temp update folder: {e}")))?;

    let pid = std::process::id();
    let script_path = update_dir.join("apply_update.ps1");

    let script_body = match mode {
        InstallMode::Installer => {
            let setup_path = update_dir.join(INSTALLER_ASSET_NAME);
            download_file(url, &setup_path)?;
            verify_file_header(&setup_path, b"MZ", "Windows installer")?;

            format!(
                "Wait-Process -Id {pid} -Timeout 20 -ErrorAction SilentlyContinue\r\n\
                 Start-Sleep -Milliseconds 300\r\n\
                 $p = Start-Process -FilePath '{setup}' -ArgumentList '/SP- /SILENT /CLOSEAPPLICATIONS /NORESTART' -Wait -PassThru\r\n\
                 if ($p.ExitCode -eq 0 -and (Test-Path -LiteralPath '{exe}')) {{\r\n\
                     Start-Process -FilePath '{exe}'\r\n\
                 }}\r\n",
                setup = ps_single_quote(&setup_path.to_string_lossy()),
                exe = ps_single_quote(&current_exe.to_string_lossy()),
            )
        }
        InstallMode::PortableZip => {
            let zip_path = update_dir.join(PORTABLE_ZIP_ASSET_NAME);
            download_file(url, &zip_path)?;
            verify_file_header(&zip_path, b"PK", "portable ZIP archive")?;

            let extract_dir = update_dir.join("extracted");
            extract_zip(&zip_path, &extract_dir)?;

            let new_exe = find_exe_in_dir(&extract_dir).ok_or_else(|| {
                AppError::Processing(
                    "Downloaded update archive did not contain anyprint.exe.".to_owned(),
                )
            })?;
            verify_file_header(&new_exe, b"MZ", "updated executable")?;

            format!(
                "Wait-Process -Id {pid} -Timeout 20 -ErrorAction SilentlyContinue\r\n\
                 Start-Sleep -Milliseconds 350\r\n\
                 Copy-Item -LiteralPath '{new_exe}' -Destination '{cur_exe}' -Force\r\n\
                 Start-Process -FilePath '{cur_exe}'\r\n",
                new_exe = ps_single_quote(&new_exe.to_string_lossy()),
                cur_exe = ps_single_quote(&current_exe.to_string_lossy()),
            )
        }
    };

    fs::write(&script_path, script_body)
        .map_err(|e| AppError::Processing(format!("Could not prepare update runner: {e}")))?;

    Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
        ])
        .arg(&script_path)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| AppError::Processing(format!("Could not launch updater script: {e}")))?;

    Ok(())
}

fn ps_single_quote(s: &str) -> String {
    s.replace('\'', "''")
}

fn verify_file_header(path: &Path, magic: &[u8], label: &str) -> Result<(), AppError> {
    let bytes = fs::read(path)
        .map_err(|e| AppError::Processing(format!("Could not read downloaded {label}: {e}")))?;
    if bytes.len() < 100_000 || !bytes.starts_with(magic) {
        return Err(AppError::Processing(format!(
            "Downloaded {label} appears incomplete or corrupted."
        )));
    }
    Ok(())
}

fn find_exe_in_dir(dir: &Path) -> Option<PathBuf> {
    let direct = dir.join("anyprint.exe");
    if direct.is_file() {
        return Some(direct);
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file()
            && p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        {
            return Some(p);
        }
    }
    None
}

fn fetch_url_text(url: &str) -> Result<String, AppError> {
    if let Ok(output) = Command::new("curl.exe")
        .args([
            "-fsSL",
            "--max-time",
            "15",
            "-H",
            "Accept: application/vnd.github+json",
            "-A",
            "AnyPrint-Updater",
            url,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        if output.status.success() {
            return String::from_utf8(output.stdout).map_err(|e| {
                AppError::Processing(format!("Invalid UTF-8 response from GitHub: {e}"))
            });
        }
    }

    // Fallback to PowerShell Invoke-WebRequest if curl.exe is unavailable or failed.
    let ps_cmd = format!(
        "[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12; \
         $r = Invoke-WebRequest -Uri '{}' -Headers @{{'User-Agent'='AnyPrint-Updater'; 'Accept'='application/vnd.github+json'}} -TimeoutSec 15 -UseBasicParsing; \
         [Console]::Out.Write($r.Content)",
        ps_single_quote(url)
    );
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &ps_cmd,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| AppError::Processing(format!("Update check failed: {e}")))?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::Processing(format!(
            "Could not reach GitHub to check for updates: {}",
            err.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn download_file(url: &str, dest: &Path) -> Result<(), AppError> {
    if let Ok(output) = Command::new("curl.exe")
        .args(["-fsSL", "--max-time", "180", "-A", "AnyPrint-Updater", "-o"])
        .arg(dest)
        .arg(url)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        if output.status.success() && dest.is_file() {
            return Ok(());
        }
    }

    let ps_cmd = format!(
        "[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12; \
         Invoke-WebRequest -Uri '{}' -OutFile '{}' -Headers @{{'User-Agent'='AnyPrint-Updater'}} -TimeoutSec 180 -UseBasicParsing",
        ps_single_quote(url),
        ps_single_quote(&dest.to_string_lossy()),
    );
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &ps_cmd,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| AppError::Processing(format!("Could not start update download: {e}")))?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::Processing(format!(
            "Failed to download update: {}",
            err.trim()
        )));
    }
    Ok(())
}

fn extract_zip(zip_path: &Path, extract_dir: &Path) -> Result<(), AppError> {
    let ps_cmd = format!(
        "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
        ps_single_quote(&zip_path.to_string_lossy()),
        ps_single_quote(&extract_dir.to_string_lossy()),
    );
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &ps_cmd,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| AppError::Processing(format!("Could not extract update archive: {e}")))?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::Processing(format!(
            "Could not extract downloaded update: {}",
            err.trim()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parsing_and_comparison_work() {
        assert_eq!(parse_semver("v0.1.8"), Some((0, 1, 8)));
        assert_eq!(parse_semver("0.2.0-rc1"), Some((0, 2, 0)));
        assert!(is_newer_version("0.1.8", "v0.1.9"));
        assert!(is_newer_version("0.1.9", "0.1.10"));
        assert!(is_newer_version("0.9.9", "v1.0.0"));
        assert!(!is_newer_version("0.1.8", "v0.1.8"));
        assert!(!is_newer_version("0.2.0", "v0.1.9"));
    }

    #[test]
    fn parses_github_release_json_and_picks_assets() {
        let sample = r#"{
            "tag_name": "v0.1.9",
            "html_url": "https://github.com/satyakiabhijit/anyprint/releases/tag/v0.1.9",
            "body": "Added auto-updater and improved auto-crop.",
            "assets": [
                {
                    "name": "AnyPrint-Setup-x64.exe",
                    "browser_download_url": "https://example.com/AnyPrint-Setup-x64.exe"
                },
                {
                    "name": "AnyPrint-Windows-x64.zip",
                    "browser_download_url": "https://example.com/AnyPrint-Windows-x64.zip"
                }
            ]
        }"#;

        let info = parse_github_release_json(sample);
        assert!(info.is_ok());
        if let Ok(rel) = info {
            assert_eq!(rel.tag_name, "v0.1.9");
            assert_eq!(rel.version, "0.1.9");
            assert_eq!(
                select_update_asset(&rel, InstallMode::Installer),
                Some((
                    InstallMode::Installer,
                    "https://example.com/AnyPrint-Setup-x64.exe"
                ))
            );
            assert_eq!(
                select_update_asset(&rel, InstallMode::PortableZip),
                Some((
                    InstallMode::PortableZip,
                    "https://example.com/AnyPrint-Windows-x64.zip"
                ))
            );
        }
    }
}
