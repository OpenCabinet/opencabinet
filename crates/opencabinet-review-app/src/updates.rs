// SPDX-FileCopyrightText: 2026 OpenCabinet contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Keeps an installed Review up to date with Velopack
//! (<https://velopack.io>).
//!
//! Each release on GitHub carries, beside its installers, a list of
//! packages (`releases.review-win.json`, `releases.review-osx.json`) and,
//! for every version after the first, a delta package: only what changed
//! since the version before. Review asks GitHub for that list, downloads
//! the delta in the background, and the update is put in place the next
//! time Review opens, or at once when the person presses Restart.
//!
//! Only a copy installed by Review's installer can update itself: one
//! built with `cargo` or copied by hand has no updater beside it, and
//! [`fetch`] says so. The check can be turned off (see
//! [`crate::chest::Settings::updates`]).

use velopack::sources::{FileSource, GithubSource, UpdateSource};
use velopack::{UpdateCheck, UpdateManager, VelopackApp};

/// Where Review's releases are published.
const REPOSITORY: &str = "https://github.com/OpenCabinet/opencabinet";

/// Lets Velopack finish what it was doing when it started Review: an
/// install, an uninstall, or an update downloaded before, which it puts
/// in place now and opens Review again. Call it first thing in `main`;
/// it may end the process. For a copy that was not installed it does
/// nothing.
pub fn start() {
    let app = VelopackApp::build();
    #[cfg(windows)]
    let app = app
        .on_after_install_fast_callback(|_| open_with::register())
        .on_after_update_fast_callback(|_| open_with::register())
        .on_before_uninstall_fast_callback(|_| open_with::unregister());
    let mut app = app;
    app.run();
}

/// On Windows, Review offers itself in Explorer's "Open with" for PDFs,
/// for the person who installed it (no administrator rights needed), as
/// the installer before Velopack did.
#[cfg(windows)]
mod open_with {
    const KEYS: [&str; 2] = [
        r"HKCU\Software\Classes\Applications\opencabinet-review.exe",
        r"HKCU\Software\Classes\.pdf\OpenWithList\opencabinet-review.exe",
    ];

    fn reg(args: &[&str]) {
        use std::os::windows::process::CommandExt;
        // No console window flashing while the installer runs.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("reg.exe")
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }

    pub fn register() {
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let command = format!("\"{}\" \"%1\"", exe.display());
        let app = KEYS[0];
        reg(&[
            "add",
            &format!(r"{app}\shell\open\command"),
            "/ve",
            "/d",
            &command,
            "/f",
        ]);
        reg(&[
            "add",
            &format!(r"{app}\SupportedTypes"),
            "/v",
            ".pdf",
            "/d",
            "",
            "/f",
        ]);
        reg(&["add", KEYS[1], "/f"]);
    }

    pub fn unregister() {
        for key in KEYS {
            reg(&["delete", key, "/f"]);
        }
    }
}

/// What looking for an update found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    /// This copy was not installed by an installer, so it cannot update.
    NotInstalled,
    /// This is the newest version.
    Latest(String),
    /// A newer version was downloaded, and is put in place when Review
    /// next opens or restarts.
    Ready(String),
    /// GitHub could not be reached, or the download failed.
    Failed(String),
}

/// Whether `version` is a pre-release such as `1.0.0-beta.1`: a beta
/// also takes the betas after it, a final version only final versions.
fn is_prerelease(version: &str) -> bool {
    version.split('+').next().is_some_and(|v| v.contains('-'))
}

/// Where the installers' tests put the packages of a newer version, a
/// folder, to see a copy update itself without GitHub.
const FEED_VARIABLE: &str = "OPENCABINET_REVIEW_FEED";

fn manager() -> Option<UpdateManager> {
    let source: Box<dyn UpdateSource> = if let Some(folder) = std::env::var_os(FEED_VARIABLE) {
        Box::new(FileSource::new(folder))
    } else {
        let prerelease = is_prerelease(env!("CARGO_PKG_VERSION"));
        Box::new(GithubSource::new(REPOSITORY, None, prerelease))
    };
    UpdateManager::new_boxed(source, None, None).ok()
}

/// Looks on GitHub for a newer version and downloads it; this waits for
/// the network, so call it away from the window's thread.
#[must_use]
pub fn fetch() -> Found {
    let Some(manager) = manager() else {
        return Found::NotInstalled;
    };
    if let Some(waiting) = manager.get_update_pending_restart() {
        return Found::Ready(waiting.Version);
    }
    match manager.check_for_updates() {
        Ok(UpdateCheck::UpdateAvailable(update)) => match manager.download_updates(&update, None) {
            Ok(()) => Found::Ready(update.TargetFullRelease.Version.clone()),
            Err(e) => Found::Failed(e.to_string()),
        },
        Ok(UpdateCheck::NoUpdateAvailable | UpdateCheck::RemoteIsEmpty) => {
            Found::Latest(manager.get_current_version_as_string())
        }
        Err(e) => Found::Failed(e.to_string()),
    }
}

/// Starts the updater, which waits for Review to close, puts the
/// downloaded version in place and opens Review again. The caller then
/// closes Review.
///
/// # Errors
/// When nothing was downloaded, or the updater cannot start.
pub fn restart_when_closed() -> Result<(), String> {
    let manager = manager().ok_or("This copy of Review was not installed.")?;
    let update = manager
        .get_update_pending_restart()
        .ok_or("No update has been downloaded.")?;
    manager
        .wait_exit_then_apply_updates(&update, false, true, Vec::<String>::new())
        .map_err(|e| e.to_string())
}

/// The words for the status bar about what [`fetch`] found; `asked` when
/// the person asked, so that "nothing new" is worth saying.
#[must_use]
pub fn describe(found: &Found, asked: bool) -> Option<String> {
    match found {
        Found::Ready(version) => Some(format!(
            "Review {version} is downloaded: it is installed the next time Review opens, or now with Restart."
        )),
        Found::Latest(version) if asked => Some(format!("Review {version} is the newest version.")),
        Found::NotInstalled if asked => Some(
            "This copy of Review was not installed with its installer, so it cannot update itself."
                .into(),
        ),
        Found::Failed(why) if asked => Some(format!("Could not look for updates: {why}")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_beta_takes_betas_and_a_final_version_does_not() {
        assert!(is_prerelease("1.0.0-beta.1"));
        assert!(is_prerelease("1.0.0-beta.1+dev.7"));
        assert!(!is_prerelease("1.0.0"));
        assert!(!is_prerelease("1.0.0+dev.7"));
    }

    #[test]
    fn a_copy_that_was_not_installed_says_so() {
        // Tests run from `target/`, never from an installed copy.
        assert_eq!(fetch(), Found::NotInstalled);
    }

    #[test]
    fn only_what_matters_is_said_unasked() {
        let ready = Found::Ready("1.0.1".into());
        assert!(describe(&ready, false).unwrap().contains("1.0.1"));
        assert_eq!(describe(&Found::Latest("1.0.0".into()), false), None);
        assert_eq!(describe(&Found::Failed("offline".into()), false), None);
        assert_eq!(describe(&Found::NotInstalled, false), None);
        assert!(
            describe(&Found::Failed("offline".into()), true)
                .unwrap()
                .contains("offline")
        );
    }
}
