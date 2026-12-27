//! First-time help: fetching Google's `adb`, and putting the phone app that
//! comes with the Mac app onto the phone. Nothing here runs unless the user
//! asks for it.

use crate::program::{self, System};
use sidescreen_base::{bail, Context, Result};
use std::path::{Path, PathBuf};

/// Google's own address for the newest platform tools for macOS.
pub const DOWNLOAD: &str = "https://dl.google.com/android/repository/platform-tools-latest-darwin.zip";
/// The terms that the user has to agree to before the download.
pub const TERMS: &str = "https://developer.android.com/studio/terms";
pub const PACKAGE: &str = "com.sidescreen.client";

pub trait Tools: System {
    /// Fetch over HTTPS only.
    fn download(&self, url: &str, to: &Path) -> Result<()>;
    fn unzip(&self, archive: &Path, into: &Path) -> Result<()>;
    /// What a program prints. An error if it cannot be run at all.
    fn output(&self, program: &Path, args: &[&str]) -> Result<String>;
}

/// Where Android Studio installs it, and SideScreen looks for it.
fn folder(home: &Path) -> PathBuf {
    home.join("Library/Android/sdk/platform-tools")
}

/// Download `adb` and put it where SideScreen looks for it. Nothing that is
/// there already is replaced.
pub fn install_adb(tools: &dyn Tools, home: &Path) -> Result<()> {
    let target = folder(home);
    if target.symlink_metadata().is_ok() {
        tools.check_signature(&target.join("adb")).context(&format!("{} exists already, without a usable adb", target.display()))?;
        return Ok(());
    }
    let sdk = target.parent().context("the folder for adb")?;
    std::fs::create_dir_all(sdk).context("the folder for adb")?;
    // Beside the target, so that the last step is a simple rename.
    let work = sdk.join(format!(".sidescreen-download-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir(&work).context("a folder for the download")?;
    let result = (|| {
        let archive = work.join("platform-tools.zip");
        tools.download(DOWNLOAD, &archive).context("the download failed")?;
        tools.unzip(&archive, &work).context("unpacking failed")?;
        let unpacked = work.join("platform-tools");
        // Before anything of it is run or kept.
        tools.check_signature(&unpacked.join("adb")).context("the download is not what Google publishes")?;
        tools.output(&unpacked.join("adb"), &["version"]).context("this adb does not run on this Mac")?;
        std::fs::rename(&unpacked, &target).context("moving adb into place")
    })();
    let _ = std::fs::remove_dir_all(&work);
    result
}

/// The version of SideScreen on the phone, if it has one.
pub fn installed_version(tools: &dyn Tools, adb: &Path, serial: &str) -> Result<Option<String>> {
    let text = tools.output(adb, &["-s", serial, "shell", "dumpsys", "package", PACKAGE])?;
    Ok(text.lines().find_map(|l| l.trim().strip_prefix("versionName=")).map(str::to_string))
}

/// Install or update the phone app. It is never removed first: that would take
/// its settings and trusted Macs with it.
pub fn install_apk(tools: &dyn Tools, adb: &Path, serial: &str, apk: &Path) -> Result<()> {
    let apk = apk.to_str().context("the path of the phone app")?;
    let text = tools.output(adb, &["-s", serial, "install", "-r", apk])?;
    if text.lines().any(|l| l.trim() == "Success") {
        return Ok(());
    }
    for (code, why) in [
        ("INSTALL_FAILED_UPDATE_INCOMPATIBLE", "The phone has a SideScreen that was signed with another key, so it cannot be updated. To replace it, uninstall SideScreen on the phone yourself. Its settings and trusted Macs are lost then."),
        ("INSTALL_FAILED_VERSION_DOWNGRADE", "The phone has a newer SideScreen than this Mac app."),
        ("INSTALL_FAILED_INSUFFICIENT_STORAGE", "The phone's storage is full."),
        ("INSTALL_FAILED_OLDER_SDK", "This phone's Android is too old. SideScreen needs Android 9."),
        ("INSTALL_FAILED_NO_MATCHING_ABIS", "SideScreen needs a 64-bit phone."),
        ("INSTALL_FAILED_USER_RESTRICTED", "The phone did not allow the installation. Allow installing over USB in Developer options."),
    ] {
        if text.contains(code) {
            bail!("{why}");
        }
    }
    bail!("The phone refused the installation: {}", text.lines().last().unwrap_or("no reason given"));
}

/// Google's `adb`, checked like before every start. `Ok(None)` if there is none.
pub fn find_adb(tools: &dyn Tools) -> Result<Option<PathBuf>> {
    program::find(tools)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Fake {
        /// What `output` answers.
        answer: String,
        unsigned: bool,
        calls: Mutex<Vec<String>>,
    }

    impl System for Fake {
        fn check_signature(&self, program: &Path) -> Result<()> {
            if self.unsigned || !program.is_file() {
                bail!("not signed by Google");
            }
            Ok(())
        }
        fn run(&self, _: &Path, _: &[&str]) -> Result<()> {
            Ok(())
        }
    }

    impl Tools for Fake {
        fn download(&self, url: &str, to: &Path) -> Result<()> {
            self.calls.lock().unwrap().push(url.to_string());
            Ok(std::fs::write(to, b"zip")?)
        }
        fn unzip(&self, _: &Path, into: &Path) -> Result<()> {
            std::fs::create_dir(into.join("platform-tools"))?;
            Ok(std::fs::write(into.join("platform-tools/adb"), b"adb")?)
        }
        fn output(&self, _: &Path, args: &[&str]) -> Result<String> {
            self.calls.lock().unwrap().push(args.join(" "));
            Ok(self.answer.clone())
        }
    }

    fn home(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sidescreen-setup-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect()
    }

    #[test]
    fn adb_is_installed_once_and_nothing_is_left_over() {
        let home = home("ok");
        let fake = Fake::default();
        install_adb(&fake, &home).unwrap();
        install_adb(&fake, &home).unwrap();
        assert!(folder(&home).join("adb").is_file());
        assert_eq!(names(folder(&home).parent().unwrap()), ["platform-tools"]);
        assert_eq!(*fake.calls.lock().unwrap(), [DOWNLOAD, "version"]);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_download_that_google_did_not_sign_is_neither_run_nor_kept() {
        let home = home("unsigned");
        let fake = Fake { unsigned: true, ..Fake::default() };
        assert!(install_adb(&fake, &home).is_err());
        assert_eq!(names(folder(&home).parent().unwrap()), [""; 0]);
        assert_eq!(*fake.calls.lock().unwrap(), [DOWNLOAD]);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn an_existing_folder_is_never_replaced() {
        let home = home("taken");
        std::fs::create_dir_all(folder(&home)).unwrap();
        std::fs::write(folder(&home).join("keep"), b"x").unwrap();
        let fake = Fake::default();
        assert!(install_adb(&fake, &home).is_err());
        assert_eq!(names(&folder(&home)), ["keep"]);
        assert!(fake.calls.lock().unwrap().is_empty());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn installing_keeps_the_app_and_explains_refusals() {
        let answering = |answer: &str| Fake { answer: answer.into(), ..Fake::default() };
        let (adb, apk) = (Path::new("/adb"), Path::new("/My App/SideScreen.apk"));
        let fake = answering("Performing Streamed Install\nSuccess\n");
        install_apk(&fake, adb, "R58", apk).unwrap();
        assert_eq!(*fake.calls.lock().unwrap(), ["-s R58 install -r /My App/SideScreen.apk"]);

        let fake = answering("Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE: signatures do not match]");
        let error = install_apk(&fake, adb, "R58", apk).unwrap_err().to_string();
        assert!(error.contains("signed with another key"), "{error}");
        assert_eq!(fake.calls.lock().unwrap().len(), 1, "nothing is uninstalled");
        assert!(install_apk(&answering("Failure [SOMETHING]"), adb, "R58", apk).unwrap_err().to_string().contains("SOMETHING"));
    }

    #[test]
    fn the_installed_version_is_read() {
        let fake = Fake { answer: "Packages:\n    versionCode=6 minSdk=28\n    versionName=0.6.0\n".into(), ..Fake::default() };
        assert_eq!(installed_version(&fake, Path::new("/adb"), "R58").unwrap().as_deref(), Some("0.6.0"));
        assert_eq!(installed_version(&Fake::default(), Path::new("/adb"), "R58").unwrap(), None);
    }
}
