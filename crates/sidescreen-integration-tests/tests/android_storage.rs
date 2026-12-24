//! The phone's key must never leave it. This checks what the manifest tells
//! Android about backups and transfers to a new phone.

use std::path::PathBuf;

fn read(path: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../platforms/android");
    std::fs::read_to_string(root.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// Every kind of storage a rule can name, see "Back up user data with Auto
/// Backup" in Android's documentation.
const DOMAINS: [&str; 9] = [
    "root", "file", "database", "sharedpref", "external",
    "device_root", "device_file", "device_database", "device_sharedpref",
];

/// The text between `<name …>` and `</name>`.
fn section<'a>(xml: &'a str, name: &str) -> &'a str {
    let start = xml.find(&format!("<{name}")).unwrap_or_else(|| panic!("no <{name}>: Android would then copy everything"));
    let end = xml.find(&format!("</{name}>")).unwrap_or_else(|| panic!("<{name}> is empty"));
    &xml[start..end]
}

fn excludes_everything(rules: &str) {
    assert!(!rules.contains("<include"), "an exception: {rules}");
    for d in DOMAINS {
        assert!(rules.contains(&format!("<exclude domain=\"{d}\" path=\".\" />")), "{d} is not excluded: {rules}");
    }
}

#[test]
fn android_11_and_older_back_up_nothing() {
    let manifest = read("AndroidManifest.xml");
    assert!(manifest.contains("android:allowBackup=\"false\""));
    assert!(manifest.contains("android:fullBackupContent=\"@xml/backup_rules\""));
    excludes_everything(section(&read("res/xml/backup_rules.xml"), "full-backup-content"));
}

/// Since Android 12 `allowBackup="false"` no longer stops the transfer from an
/// old phone to a new one.
#[test]
fn android_12_and_newer_neither_back_up_nor_transfer_anything() {
    let manifest = read("AndroidManifest.xml");
    assert!(manifest.contains("android:dataExtractionRules=\"@xml/data_extraction_rules\""));
    let rules = read("res/xml/data_extraction_rules.xml");
    for kind in ["cloud-backup", "device-transfer", "cross-platform-transfer"] {
        excludes_everything(section(&rules, kind));
    }
}

#[test]
fn nothing_else_opens_the_private_files() {
    let manifest = read("AndroidManifest.xml");
    assert!(!manifest.contains("android:debuggable=\"true\""));
    assert!(!manifest.contains("sharedUserId"));
    assert!(!manifest.contains("<provider"), "nothing may offer the app's files");
}
