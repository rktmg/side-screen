//! The phone app needs Android 9 (API 28). This finds a place that says
//! otherwise; the finished APK is checked by scripts/build-android.sh.

use std::path::PathBuf;

const OLDEST: u32 = 28;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &str) -> String {
    std::fs::read_to_string(root().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

#[test]
fn the_apk_is_built_for_android_9() {
    let script = read("scripts/build-android.sh");
    let set: Vec<_> = script.lines().filter(|l| l.trim_start().starts_with("MIN_SDK=")).collect();
    assert_eq!(set, [format!("MIN_SDK={OLDEST} # Android 9")], "set once");
    // The same number for the native code, the package and the final check.
    for place in ["${TARGET}${MIN_SDK}-clang", "--min-sdk-version \"$MIN_SDK\"", "(minS|s)dkVersion:'$MIN_SDK'"] {
        assert!(script.contains(place), "{place} is missing");
    }
}

#[test]
fn nothing_else_names_a_version() {
    // It would win over the number given to aapt2.
    assert!(!read("platforms/android/AndroidManifest.xml").contains("uses-sdk"));
    // Resources for versions that no phone with this app has.
    for entry in std::fs::read_dir(root().join("platforms/android/res")).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        let version = name.rsplit_once("-v").and_then(|(_, v)| v.parse::<u32>().ok());
        assert!(version.is_none_or(|v| v > OLDEST), "{name} is obsolete");
    }
}

#[test]
fn the_oldest_version_is_tried_and_documented() {
    let workflow = read(".github/workflows/build.yml");
    let list = workflow.lines().find_map(|l| l.trim().strip_prefix("api: [")?.strip_suffix(']')).expect("a list of versions");
    let tried: Vec<u32> = list.split(", ").map(|v| v.parse().unwrap()).collect();
    assert_eq!(tried.iter().min(), Some(&OLDEST), "{tried:?}");
    assert!(read("README.md").contains("| Phone | Android 9 (API 28) or newer, 64-bit |"));
}
