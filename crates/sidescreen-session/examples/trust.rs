//! Prepares a test: makes the test phone known to a Mac that is not running,
//! by writing the same files that confirming the number on both would write.
//! The apps themselves have no way to skip the confirmation.
//!
//! `trust <data directory of the Mac> <directory of the test phone>`

use sidescreen_base::Result;
use sidescreen_security::{Admission, Identity, TrustStore};
use std::path::Path;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [mac, phone] = &args[..] else {
        sidescreen_base::bail!("usage: trust <mac directory> <phone directory>");
    };
    let phone = Identity::load_or_create(&Path::new(phone).join("identity.json"))?;
    let mac = Path::new(mac);
    let owner = Identity::load_or_create(&mac.join("identity.json"))?;
    TrustStore::open(&mac.join("trusted.json"), &owner).trust(phone.public(), "Test phone", Admission::random())?;
    println!("{} is trusted", phone.public());
    Ok(())
}
