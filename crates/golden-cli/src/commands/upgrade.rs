//! `golden upgrade` (alias `update`): self-upgrade via the original install
//! method: Homebrew, the cargo-dist shell installer, or (Windows) print the
//! PowerShell one-liner since a running .exe can't overwrite itself.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::exit::FATAL;

const REPO: &str = "Andriiklymiuk/golden-cli";
const TAP_FORMULA: &str = "andriiklymiuk/homebrew-tools/golden";
const INSTALLER_SH: &str =
    "https://github.com/Andriiklymiuk/golden-cli/releases/latest/download/golden-cli-installer.sh";
const INSTALLER_PS1: &str =
    "https://github.com/Andriiklymiuk/golden-cli/releases/latest/download/golden-cli-installer.ps1";

#[derive(Debug, PartialEq, Eq)]
pub enum InstallMethod {
    Homebrew,
    Script,
    Windows,
    Unknown,
}

pub fn execute() -> i32 {
    let current = env!("CARGO_PKG_VERSION");
    let latest = match latest_tag() {
        Ok(t) => t.trim_start_matches('v').to_string(),
        Err(e) => {
            eprintln!("golden: could not fetch the latest version: {e}");
            return FATAL;
        }
    };
    if !is_outdated(current, &latest) {
        println!("golden is already the latest version ({current}).");
        return 0;
    }
    println!("current: {current}");
    println!("latest:  {latest}");

    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("golden: cannot locate own executable: {e}");
            return FATAL;
        }
    };
    let exe_dir = exe.parent().unwrap_or(&exe);

    match detect_method(
        exe_dir,
        brew_prefix().as_deref(),
        &script_dirs(),
        cfg!(windows),
    ) {
        InstallMethod::Homebrew => {
            println!("Homebrew install detected, upgrading via brew...");
            let _ = Command::new("brew").arg("update").status();
            // Homebrew 5 "ask mode" prompts before upgrading; the user already
            // confirmed by running `golden upgrade`, so skip the second prompt.
            match Command::new("brew")
                .env("HOMEBREW_NO_ASK", "1")
                .args(["upgrade", TAP_FORMULA])
                .status()
            {
                Ok(s) if s.success() => {
                    let installed = installed_version(&exe);
                    println!("{}", brew_outcome(current, installed.as_deref(), &latest));
                    0
                }
                _ => {
                    eprintln!("golden: brew upgrade failed");
                    FATAL
                }
            }
        }
        InstallMethod::Script => {
            println!("Re-running the install script for the latest release...");
            match run_installer() {
                Ok(()) => {
                    println!("Upgraded.");
                    0
                }
                Err(e) => {
                    eprintln!("golden: {e}");
                    FATAL
                }
            }
        }
        InstallMethod::Windows => {
            println!("Windows install. Run this in a new PowerShell window to upgrade:");
            println!("  irm {INSTALLER_PS1} | iex");
            0
        }
        InstallMethod::Unknown => {
            println!(
                "Could not detect how golden was installed ({}).",
                exe.display()
            );
            println!("Upgrade with whichever you used:");
            println!("  brew upgrade {TAP_FORMULA}");
            println!("  curl --proto '=https' --tlsv1.2 -LsSf {INSTALLER_SH} | sh");
            if cfg!(windows) {
                println!("  irm {INSTALLER_PS1} | iex");
            }
            0
        }
    }
}

/// Decide the install method from the executable's dir, the Homebrew prefix (if
/// `brew` is on PATH), the known shell-installer dirs, and the OS.
pub fn detect_method(
    exe_dir: &Path,
    brew_prefix: Option<&Path>,
    script_dirs: &[PathBuf],
    is_windows: bool,
) -> InstallMethod {
    if is_windows {
        return InstallMethod::Windows;
    }
    if let Some(prefix) = brew_prefix {
        if exe_dir.starts_with(prefix) {
            return InstallMethod::Homebrew;
        }
    }
    if script_dirs.iter().any(|d| paths_equal(exe_dir, d)) {
        return InstallMethod::Script;
    }
    InstallMethod::Unknown
}

/// True when `latest` is a newer version than `current`. A "latest" release that
/// is older (releases can finish out of order) is never an upgrade.
pub fn is_outdated(current: &str, latest: &str) -> bool {
    fn parts(v: &str) -> Vec<u64> {
        v.trim_start_matches('v')
            .split(['.', '-', '+'])
            .map_while(|p| p.parse().ok())
            .collect()
    }
    parts(latest) > parts(current)
}

/// What to tell the user after `brew upgrade` exits 0, which it also does when the tap has nothing newer.
pub fn brew_outcome(before: &str, installed: Option<&str>, latest: &str) -> String {
    let Some(installed) = installed else {
        return "brew finished. Run `golden --version` to check what is installed.".to_string();
    };
    if !is_outdated(installed, latest) {
        return format!("Upgraded to {installed}.");
    }
    let later = format!(
        "Homebrew does not have {latest} yet (a new release takes a few minutes to reach it). \
         Run `golden upgrade` again later."
    );
    if is_outdated(before, installed) {
        format!("Upgraded to {installed}. {later}")
    } else {
        format!("Nothing changed: golden is still {installed}. {later}")
    }
}

pub fn parse_version(version_output: &str) -> Option<String> {
    let version = version_output.split_whitespace().nth(1)?;
    version
        .starts_with(|c: char| c.is_ascii_digit())
        .then(|| version.to_string())
}

fn installed_version(exe: &Path) -> Option<String> {
    let out = Command::new(exe).arg("--version").output().ok()?;
    parse_version(&String::from_utf8(out.stdout).ok()?)
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    let ca = std::fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let cb = std::fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    ca == cb
}

fn brew_prefix() -> Option<PathBuf> {
    let out = Command::new("brew").arg("--prefix").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?;
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

fn script_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![PathBuf::from("/usr/local/bin")];
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        dirs.push(home.join(".local/bin"));
        dirs.push(home.join(".cargo/bin"));
        dirs.push(home.join(".golden/bin"));
    }
    dirs
}

fn run_installer() -> Result<(), String> {
    let fetch = if which("curl") {
        format!("curl --proto '=https' --tlsv1.2 -LsSf {INSTALLER_SH}")
    } else if which("wget") {
        format!("wget -qO- {INSTALLER_SH}")
    } else {
        return Err("need curl or wget on PATH to fetch the installer".to_string());
    };
    let status = Command::new("sh")
        .arg("-c")
        .arg(format!("{fetch} | sh"))
        .status()
        .map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err("install script failed".to_string())
    }
}

fn which(bin: &str) -> bool {
    Command::new(bin)
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Reads the redirect of the public release page: it has no hourly request limit, unlike the REST API.
fn latest_tag() -> Result<String, String> {
    let page = format!("https://github.com/{REPO}/releases/latest");
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| lookup_failure(&e.to_string()))?;
    let response = client
        .get(&page)
        .header("User-Agent", "golden-cli")
        .send()
        .map_err(|e| lookup_failure(&e.to_string()))?;
    response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|location| location.to_str().ok())
        .and_then(tag_from_location)
        .ok_or_else(|| {
            lookup_failure(&format!(
                "the release page answered {} and named no release",
                response.status().as_u16()
            ))
        })
}

pub fn tag_from_location(location: &str) -> Option<String> {
    let (_, tag) = location.rsplit_once("/releases/tag/")?;
    (!tag.is_empty() && !tag.contains('/')).then(|| tag.to_string())
}

pub fn lookup_failure(reason: &str) -> String {
    format!("{reason}. Check the network, or upgrade by hand: brew upgrade {TAP_FORMULA}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_is_detected_first() {
        assert_eq!(
            detect_method(Path::new("/anything"), None, &[], true),
            InstallMethod::Windows
        );
    }

    #[test]
    fn homebrew_when_exe_under_brew_prefix() {
        assert_eq!(
            detect_method(
                Path::new("/opt/homebrew/bin"),
                Some(Path::new("/opt/homebrew")),
                &[],
                false
            ),
            InstallMethod::Homebrew
        );
    }

    #[test]
    fn script_when_exe_in_known_dir() {
        let dir = std::env::temp_dir();
        assert_eq!(
            detect_method(&dir, None, std::slice::from_ref(&dir), false),
            InstallMethod::Script
        );
    }

    #[test]
    fn unknown_when_nothing_matches() {
        assert_eq!(
            detect_method(
                Path::new("/some/random/place"),
                Some(Path::new("/opt/homebrew")),
                &[],
                false
            ),
            InstallMethod::Unknown
        );
    }

    #[test]
    fn brew_that_changed_nothing_is_not_called_an_upgrade() {
        let message = brew_outcome("2.2.1", Some("2.2.1"), "2.2.3");
        assert!(!message.contains("Upgraded"), "{message}");
        assert!(message.contains("still 2.2.1"), "{message}");
        assert!(message.contains("2.2.3"), "{message}");
        assert!(message.contains("golden upgrade"), "{message}");
    }

    #[test]
    fn brew_that_reached_the_latest_version_says_so() {
        assert_eq!(
            brew_outcome("2.2.1", Some("2.2.4"), "2.2.4"),
            "Upgraded to 2.2.4."
        );
    }

    #[test]
    fn brew_that_stopped_short_of_the_latest_names_both_versions() {
        let message = brew_outcome("2.2.0", Some("2.2.1"), "2.2.3");
        assert!(message.starts_with("Upgraded to 2.2.1."), "{message}");
        assert!(message.contains("2.2.3"), "{message}");
    }

    #[test]
    fn an_unreadable_version_after_brew_asks_the_user_to_check() {
        let message = brew_outcome("2.2.1", None, "2.2.3");
        assert!(!message.contains("Upgraded"), "{message}");
        assert!(message.contains("golden --version"), "{message}");
    }

    #[test]
    fn version_is_read_from_the_version_line() {
        assert_eq!(parse_version("golden 2.2.4\n"), Some("2.2.4".to_string()));
        assert_eq!(parse_version("nonsense"), None);
    }

    #[test]
    fn latest_tag_is_the_end_of_the_release_page_redirect() {
        assert_eq!(
            tag_from_location("https://github.com/Andriiklymiuk/golden-cli/releases/tag/v2.2.4"),
            Some("v2.2.4".to_string())
        );
        assert_eq!(
            tag_from_location("https://github.com/Andriiklymiuk/golden-cli/releases"),
            None
        );
        assert_eq!(
            tag_from_location("https://example.test/releases/tag/"),
            None
        );
    }

    #[test]
    fn a_failed_version_lookup_says_how_to_upgrade_by_hand() {
        let message = lookup_failure("the release page answered 429");
        assert!(message.contains("answered 429"), "{message}");
        assert!(
            message.contains("brew upgrade andriiklymiuk/homebrew-tools/golden"),
            "{message}"
        );
    }

    #[test]
    fn outdated_ignores_v_prefix() {
        assert!(!is_outdated("2.0.8", "v2.0.8"));
        assert!(!is_outdated("v2.0.8", "2.0.8"));
        assert!(is_outdated("2.0.8", "v2.1.0"));
        assert!(!is_outdated("2.1.4", "v2.1.3"));
        assert!(is_outdated("2.1.9", "2.1.10"));
    }
}
