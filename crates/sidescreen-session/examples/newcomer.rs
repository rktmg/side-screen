//! Test phone that the Mac does not know yet: asks to be trusted, prints the
//! number and confirms it. Whether it is trusted is decided on the Mac.
//!
//! Its key is kept in `$SIDESCREEN_PHONE_DIR`.

use sidescreen_base::Result;
use sidescreen_protocol::{VideoConfig, DEFAULT_PORT};
use sidescreen_security::Identity;
use sidescreen_session::client::{connect, Cancel, Event, Me, VideoSink};
use sidescreen_video::Codec;

struct Nothing;
impl VideoSink for Nothing {
    fn configure(&mut self, _: &VideoConfig, _: Codec, _: &[u8]) -> Result<()> {
        Ok(())
    }
    fn decode(&mut self, _: &[u8], _: u64, _: bool) -> Result<()> {
        Ok(())
    }
}

fn main() -> Result<()> {
    let dir = std::env::var("SIDESCREEN_PHONE_DIR").unwrap_or_else(|_| "/tmp/sidescreen-new-phone".into());
    let identity = Identity::load_or_create(&std::path::Path::new(&dir).join("identity.json"))?;
    let me = Me { identity, name: "New test phone".into(), app_version: "test".into(), trusted: Default::default() };
    let connection = connect(([127, 0, 0, 1], DEFAULT_PORT).into(), &me, &Cancel::default())?;
    println!("FOUND {}", connection.host.name);
    let remote = connection.remote.clone();
    remote.request_trust();
    Ok(connection.run(&mut Nothing, &mut |event| match event {
        Event::Number(n) => {
            println!("NUMBER {}", n.number());
            remote.confirm(&n);
        }
        Event::Trusted(_) => println!("TRUSTED"),
        Event::TrustFailed { why, .. } => println!("REFUSED {why}"),
        _ => {}
    })?)
}
