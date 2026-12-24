//! Starting the Mac app when the user logs in.
//!
//! Apple's current way (`SMAppService`) needs macOS 13. A launch agent, a small
//! file in `~/Library/LaunchAgents`, works on every version from 11 on and
//! needs no helper program. macOS 13 and newer list it under Login Items,
//! where the user can also switch it off.
//!
//! It is on unless the user turned it off, and the choice is remembered.

use sidescreen_json::{required_bool, FromJson, SchemaError, ToJson, Value};
use sidescreen_storage::{load_json, save_json_private, StorageError};
use std::path::{Path, PathBuf};

const LABEL: &str = "com.sidescreen.host.login";
/// Tells the app to start without its window.
pub const BACKGROUND_FLAG: &str = "--background";

pub struct LoginItem {
    agent: PathBuf,
    choice: PathBuf,
    program: PathBuf,
}

/// The user's choice.
struct Choice(bool);
impl ToJson for Choice {
    fn to_json(&self) -> Value {
        Value::object(vec![("start_at_login", self.0.into())])
    }
}
impl FromJson for Choice {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        Ok(Self(required_bool(v, "start_at_login")?))
    }
}

impl LoginItem {
    /// `home` is the user's home directory, `data` the app's own directory and
    /// `program` the running executable.
    pub fn new(home: &Path, data: &Path, program: &Path) -> Self {
        Self {
            agent: home.join("Library/LaunchAgents").join(format!("{LABEL}.plist")),
            choice: data.join("login.json"),
            program: program.into(),
        }
    }

    /// Only an installed app can be started later: a disk image is gone after
    /// a restart, and macOS runs apps from the Downloads folder in a random
    /// temporary place.
    pub fn is_possible(&self) -> bool {
        let p = self.program.to_string_lossy();
        p.contains("/Applications/") && p.contains(".app/Contents/MacOS/") && !p.contains("/AppTranslocation/") && !p.starts_with("/Volumes/")
    }

    pub fn is_wanted(&self) -> bool {
        load_json::<Choice>(&self.choice).map_or(true, |c| c.0)
    }

    pub fn is_on(&self) -> bool {
        self.is_possible() && self.is_wanted()
    }

    /// Remember the user's choice and carry it out.
    pub fn set(&self, on: bool) -> Result<(), StorageError> {
        save_json_private(&self.choice, &Choice(on))?;
        self.apply()
    }

    /// Make the launch agent match the choice. Called at every start, because
    /// the app may have been moved.
    pub fn apply(&self) -> Result<(), StorageError> {
        if !self.is_wanted() {
            return match std::fs::remove_file(&self.agent) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            };
        }
        // A copy that is not installed must not replace the installed one.
        if !self.is_possible() {
            return Ok(());
        }
        let content = self.content();
        if std::fs::read_to_string(&self.agent).is_ok_and(|old| old == content) {
            return Ok(()); // macOS announces every change to the user
        }
        if let Some(dir) = self.agent.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let temp = self.agent.with_extension("tmp");
        std::fs::write(&temp, content)?;
        std::fs::rename(&temp, &self.agent)?;
        Ok(())
    }

    fn content(&self) -> String {
        let program = self.program.to_string_lossy().replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key><string>{LABEL}</string>
    <key>ProgramArguments</key>
    <array><string>{program}</string><string>{BACKGROUND_FLAG}</string></array>
    <key>RunAtLoad</key><true/>
    <key>LimitLoadToSessionType</key><string>Aqua</string>
    <key>ProcessType</key><string>Interactive</string>
    <key>AssociatedBundleIdentifiers</key><string>com.sidescreen.host</string>
</dict>
</plist>
"#
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INSTALLED: &str = "/Applications/SideScreen.app/Contents/MacOS/SideScreen";

    struct Home(PathBuf);
    impl Home {
        fn new(name: &str) -> Self {
            let d = std::env::temp_dir().join(format!("sidescreen-login-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            Self(d)
        }
        fn item(&self, program: &str) -> LoginItem {
            LoginItem::new(&self.0, &self.0.join("data"), Path::new(program))
        }
        fn agent(&self) -> Option<String> {
            std::fs::read_to_string(self.0.join("Library/LaunchAgents/com.sidescreen.host.login.plist")).ok()
        }
    }
    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn is_on_from_the_start_and_starts_in_the_background() {
        let home = Home::new("default");
        let item = home.item(INSTALLED);
        assert!(item.is_on());
        item.apply().unwrap();
        let agent = home.agent().unwrap();
        assert!(agent.contains(&format!("<string>{INSTALLED}</string><string>--background</string>")), "{agent}");
    }

    #[test]
    fn switching_it_off_lasts() {
        let home = Home::new("off");
        home.item(INSTALLED).apply().unwrap();
        home.item(INSTALLED).set(false).unwrap();
        assert!(home.agent().is_none());
        // The next start of the app does not bring it back.
        let item = home.item(INSTALLED);
        item.apply().unwrap();
        assert!(home.agent().is_none() && !item.is_on());
        item.set(true).unwrap();
        assert!(home.agent().is_some() && home.item(INSTALLED).is_on());
    }

    #[test]
    fn a_copy_that_is_not_installed_changes_nothing() {
        let home = Home::new("dmg");
        home.item(INSTALLED).apply().unwrap();
        let before = home.agent();
        for program in [
            "/Volumes/SideScreen/SideScreen.app/Contents/MacOS/SideScreen",
            "/Volumes/x/Applications/SideScreen.app/Contents/MacOS/SideScreen",
            "/private/var/folders/x/AppTranslocation/1/d/Applications/SideScreen.app/Contents/MacOS/SideScreen",
            "/Users/a/Downloads/SideScreen.app/Contents/MacOS/SideScreen",
            "/Users/a/side-screen/target/release/sidescreen-macos-host",
        ] {
            let item = home.item(program);
            assert!(!item.is_possible() && !item.is_on(), "{program}");
            item.apply().unwrap();
            assert_eq!(home.agent(), before);
        }
        assert!(home.item("/Users/a/Applications/SideScreen.app/Contents/MacOS/SideScreen").is_possible());
    }

    #[test]
    fn follows_the_app_when_it_moves() {
        let home = Home::new("moved");
        home.item(INSTALLED).apply().unwrap();
        home.item("/Applications/Tools & <More>/SideScreen.app/Contents/MacOS/SideScreen").apply().unwrap();
        assert!(home.agent().unwrap().contains("/Applications/Tools &amp; &lt;More&gt;/SideScreen.app/"));
    }
}
