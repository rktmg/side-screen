//! Finds an `adb` program that is safe to start.
//!
//! SideScreen may record the screen and move the mouse. A program that it starts
//! could be given the same permissions by macOS, so a planted "adb" would be worth
//! a lot. Therefore:
//!
//! * only a few fixed places are looked at, never `PATH`, other environment
//!   variables, or folders where downloads end up;
//! * neither the program nor any folder on the way to it may be changeable by
//!   other users;
//! * it must carry Google's signature ([`System::check_signature`]);
//! * it is started without SideScreen's permissions ([`System::run`]).

use sidescreen_base::{bail, Context, Result};
use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// What only the operating system can do.
pub trait System: Send {
    /// Fails unless the program is what Google has published.
    fn check_signature(&self, program: &Path) -> Result<()>;
    /// Runs a program to its end. It must not get this app's permissions,
    /// open files or environment.
    fn run(&self, program: &Path, args: &[&str]) -> Result<()>;
}

/// The places where Homebrew and Android Studio install it.
fn places(home: Option<&Path>) -> Vec<PathBuf> {
    let mut places = vec!["/opt/homebrew/bin/adb".into(), "/usr/local/bin/adb".into()];
    places.extend(home.map(|h| h.join("Library/Android/sdk/platform-tools/adb")));
    places
}

/// Who may own and change the program.
struct Rules {
    me: u32,
    /// Members of these can change everything anyway.
    admins: &'static [u32],
    /// Folders are checked from the program up to here.
    top: PathBuf,
}

const WHEEL: u32 = 0;
/// The group "admin" of macOS. Homebrew's folders belong to it.
const ADMIN: u32 = 80;

impl Rules {
    fn real() -> Self {
        extern "C" {
            fn getuid() -> u32;
        }
        // Safety: has no preconditions and cannot fail.
        Self { me: unsafe { getuid() }, admins: &[WHEEL, ADMIN], top: "/".into() }
    }

    fn check_owner(&self, path: &Path, m: &Metadata) -> Result<()> {
        if m.uid() != 0 && m.uid() != self.me {
            bail!("{} belongs to another user", path.display());
        }
        if m.mode() & 0o002 != 0 || m.mode() & 0o020 != 0 && !self.admins.contains(&m.gid()) {
            bail!("other users can change {}", path.display());
        }
        Ok(())
    }

    /// Whoever can change a folder can replace what is in it.
    fn check_folders(&self, path: &Path) -> Result<()> {
        for dir in path.ancestors().skip(1) {
            self.check_owner(dir, &std::fs::symlink_metadata(dir).context("adb's folder")?)?;
            if dir == self.top {
                break;
            }
        }
        Ok(())
    }

    /// Returns the program itself if `path` is a link, as Homebrew makes them.
    fn check(&self, path: &Path) -> Result<PathBuf> {
        let folder = path.parent().context("adb's folder")?.canonicalize()?;
        self.check_folders(&folder.join("adb"))?;
        let program = path.canonicalize()?;
        self.check_folders(&program)?;
        let m = std::fs::symlink_metadata(&program)?;
        if !m.is_file() || m.mode() & 0o111 == 0 {
            bail!("{} is not a program", program.display());
        }
        if m.mode() & 0o6000 != 0 {
            bail!("{} runs with another user's rights", program.display());
        }
        self.check_owner(&program, &m)?;
        Ok(program)
    }
}

/// `Ok(None)`: there is none. An error: there is one, but it may not be used.
fn find_in<S: System + ?Sized>(places: &[PathBuf], rules: &Rules, system: &S) -> Result<Option<PathBuf>> {
    let mut problem = None;
    for place in places.iter().filter(|p| p.symlink_metadata().is_ok()) {
        let found = rules.check(place).and_then(|program| {
            system.check_signature(&program)?;
            Ok(program)
        });
        match found {
            Ok(program) => return Ok(Some(program)),
            Err(e) => problem = problem.or(Some(e)),
        }
    }
    problem.map_or(Ok(None), Err)
}

/// The program that may be used, checked anew.
pub(crate) fn find<S: System + ?Sized>(system: &S) -> Result<Option<PathBuf>> {
    // `HOME` only leads to one more place to look at; all checks apply there.
    let home = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute());
    find_in(&places(home.as_deref()), &Rules::real(), system)
}

/// Start the adb server. `Ok(false)` if there is no adb. The program is checked
/// each time, because it may have been replaced since.
pub fn start_server(system: &dyn System) -> Result<bool> {
    let Some(program) = find(system)? else { return Ok(false) };
    system.run(&program, &["start-server"]).context("cannot start adb")?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::sync::Mutex;

    /// Accepts files that begin with "genuine". Notes what is run.
    #[derive(Default)]
    struct TestSystem(Mutex<Vec<PathBuf>>);
    impl System for TestSystem {
        fn check_signature(&self, program: &Path) -> Result<()> {
            if fs::read(program)?.starts_with(b"genuine") { Ok(()) } else { bail!("not signed by Google") }
        }
        fn run(&self, program: &Path, _: &[&str]) -> Result<()> {
            self.0.lock().unwrap().push(program.into());
            Ok(())
        }
    }

    struct Folder(PathBuf);
    impl Folder {
        fn new(name: &str) -> Self {
            let p = std::env::temp_dir().join(format!("sidescreen-adb-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p.canonicalize().unwrap())
        }
        fn add(&self, path: &str, content: &str, mode: u32) -> PathBuf {
            let p = self.0.join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            for d in p.ancestors().skip(1).take_while(|d| d.starts_with(&self.0)) {
                fs::set_permissions(d, fs::Permissions::from_mode(0o755)).unwrap();
            }
            fs::write(&p, content).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(mode)).unwrap();
            p
        }
        fn rules(&self) -> Rules {
            Rules { admins: &[], top: self.0.clone(), ..Rules::real() }
        }
        fn find(&self, places: &[&PathBuf]) -> Result<Option<PathBuf>, String> {
            let places: Vec<_> = places.iter().map(|p| (*p).clone()).collect();
            find_in(&places, &self.rules(), &TestSystem::default()).map_err(|e| e.to_string())
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn only_fixed_places_are_looked_at() {
        let home = Path::new("/Users/sita");
        for p in places(Some(home)) {
            assert!(["/opt/homebrew/bin", "/usr/local/bin", "/Users/sita/Library/Android/sdk/platform-tools"]
                .contains(&p.parent().unwrap().to_str().unwrap()), "{p:?}");
        }
        assert_eq!(places(None).len(), 2);
    }

    /// Another process would have to be started to change its environment, so
    /// this test starts itself.
    #[test]
    fn the_environment_cannot_choose_the_program() {
        const INNER: &str = "SIDESCREEN_TEST_INNER";
        if std::env::var_os(INNER).is_some() {
            let system = TestSystem::default();
            let started = start_server(&system);
            assert!(system.0.lock().unwrap().is_empty(), "{:?}", system.0.lock().unwrap());
            assert!(!matches!(started, Ok(true)));
            return;
        }
        let f = Folder::new("environment");
        for place in ["Downloads/platform-tools/adb", "platform-tools/adb", "bin/adb", "Android/Sdk/platform-tools/adb"] {
            f.add(place, "genuine", 0o755);
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "program::tests::the_environment_cannot_choose_the_program"])
            .env(INNER, "1")
            .env("HOME", &f.0)
            .env("PATH", f.0.join("bin"))
            .env("SIDESCREEN_ADB", f.0.join("bin/adb"))
            .env("ANDROID_HOME", &f.0)
            .env("ANDROID_SDK_ROOT", &f.0)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
    }

    #[test]
    fn a_genuine_program_is_found_also_behind_a_link() {
        let f = Folder::new("genuine");
        let adb = f.add("Caskroom/platform-tools/adb", "genuine", 0o755);
        fs::create_dir_all(f.0.join("bin")).unwrap();
        fs::set_permissions(f.0.join("bin"), fs::Permissions::from_mode(0o755)).unwrap();
        let link = f.0.join("bin/adb");
        symlink("../Caskroom/platform-tools/adb", &link).unwrap();
        assert_eq!(f.find(&[&link]), Ok(Some(adb.clone())), "the program itself, not the link");
        assert_eq!(f.find(&[&f.0.join("nothing/adb"), &adb]), Ok(Some(adb)));
        assert_eq!(f.find(&[&f.0.join("nothing/adb")]), Ok(None));
    }

    #[test]
    fn a_program_that_others_can_change_is_refused() {
        let f = Folder::new("changeable");
        for (mode, why) in [(0o757, "other users"), (0o775, "other users"), (0o644, "not a program"), (0o4755, "another user's rights")] {
            let adb = f.add("tools/adb", "genuine", mode);
            assert!(f.find(&[&adb]).unwrap_err().contains(why), "{mode:o}");
            fs::remove_file(adb).unwrap();
        }
        // A folder on the way to it, however far up.
        for folder in ["a", "a/b"] {
            let adb = f.add("a/b/adb", "genuine", 0o755);
            assert!(f.find(&[&adb]).is_ok());
            for mode in [0o777, 0o1777, 0o775] {
                fs::set_permissions(f.0.join(folder), fs::Permissions::from_mode(mode)).unwrap();
                assert!(f.find(&[&adb]).unwrap_err().contains("other users"), "{folder} {mode:o}");
            }
        }
        // A good link to a bad place, and the reverse.
        let good = f.add("good/adb", "genuine", 0o755);
        let bad = f.add("bad/adb", "genuine", 0o755);
        let (to_bad, to_good) = (f.0.join("good/link"), f.0.join("bad/link"));
        symlink(&bad, &to_bad).unwrap();
        symlink(&good, &to_good).unwrap();
        fs::set_permissions(f.0.join("bad"), fs::Permissions::from_mode(0o777)).unwrap();
        for link in [to_bad, to_good] {
            assert!(f.find(&[&link]).unwrap_err().contains("other users"), "{link:?}");
        }
        assert!(f.find(&[&f.0.join("good")]).unwrap_err().contains("not a program"));
    }

    #[test]
    fn homebrews_shared_folders_are_accepted_for_admins_only() {
        let f = Folder::new("group");
        let adb = f.add("bin/adb", "genuine", 0o755);
        fs::set_permissions(f.0.join("bin"), fs::Permissions::from_mode(0o775)).unwrap();
        let gid = fs::metadata(f.0.join("bin")).unwrap().gid();
        let admins: &'static [u32] = Box::leak(Box::new([gid]));
        let find = |admins| find_in(std::slice::from_ref(&adb), &Rules { admins, ..f.rules() }, &TestSystem::default());
        assert!(find(admins).is_ok());
        assert!(find(&[]).is_err());
    }

    #[test]
    fn a_program_of_another_user_is_refused() {
        let f = Folder::new("owner");
        let adb = f.add("adb", "genuine", 0o755);
        let owner = fs::metadata(&adb).unwrap().uid();
        let rules = Rules { me: 12345, ..f.rules() };
        // Root may own it, everybody else may not.
        assert_eq!(rules.check(&adb).is_ok(), owner == 0);
        if owner == 0 {
            std::os::unix::fs::chown(&adb, Some(4321), None).unwrap();
            assert!(rules.check(&adb).unwrap_err().to_string().contains("another user"));
        }
    }

    #[test]
    fn without_googles_signature_it_is_not_used() {
        let f = Folder::new("signature");
        let planted = f.add("one/adb", "planted", 0o755);
        assert_eq!(f.find(&[&planted]), Err("not signed by Google".into()));
        let good = f.add("two/adb", "genuine", 0o755);
        assert_eq!(f.find(&[&planted, &good]), Ok(Some(good)), "the next place is tried");
    }
}
