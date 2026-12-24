//! Security crate integration tests (protocol v4: CPace + sealed frames).
use sidescreen_security::*;

fn pake(code_client: &str, code_host: &str) -> ([u8; 64], [u8; 64]) {
    let (c, cm) = pake_start(code_client);
    let (h, hm) = pake_start(code_host);
    (c.finish(&hm).unwrap(), h.finish(&cm).unwrap())
}

#[test]
fn generated_code_has_six_digits() {
    let c = PairingCode::generate();
    assert!(is_valid_code_format(c.expose_for_local_ui()));
}

#[test]
fn host_pake_matches_client_with_same_code() {
    let host = PairingCode::from_env_or_generate();
    let code = host.expose_for_local_ui().to_string();
    let (hs, hm) = host.pake_start();
    let (cs, cm) = pake_start(&code);
    assert_eq!(hs.finish(&cm).unwrap(), cs.finish(&hm).unwrap());
}

#[test]
fn wrong_code_yields_different_secret() {
    let (a, b) = pake("000001", "000002");
    assert_ne!(a, b);
}

#[test]
fn rate_limiter_eventually_blocks() {
    let c = PairingCode::generate();
    for _ in 0..6 { let _ = c.try_guess(false); }
    assert!(matches!(c.check_allowed(), Err(PairingError::RateLimited { .. })));
}

#[test]
fn end_to_end_sealed_exchange() {
    let (cn, hn) = (generate_nonce(), generate_nonce());
    let (sc, sh) = pake("482915", "482915");
    let mut client = SessionKeys::for_client(&sc, &cn, &hn);
    let mut host   = SessionKeys::for_host(&sh, &cn, &hn);

    let mut wire = Vec::new();
    for i in 0u8..10 { wire.extend(seal(&mut client.send, &[i; 100]).unwrap()); }
    let mut reader = SealedReader::new();
    let mut src = wire.as_slice();
    for i in 0u8..10 {
        assert_eq!(reader.poll(&mut src, &mut host.recv).unwrap().unwrap(), vec![i; 100]);
    }
}

#[test]
fn reject_sentinel_is_reported() {
    let mut dec = SessionCipher::new(&[1u8; 32]);
    let mut r = SealedReader::new();
    assert!(matches!(r.poll(&mut &REJECT_SENTINEL[..], &mut dec), Err(ChannelError::Rejected)));
}

#[test]
fn replay_and_tamper_rejected() {
    let key = [0xCDu8; 32];
    let mut enc = SessionCipher::new(&key);
    let mut dec = SessionCipher::new(&key);
    let ct = enc.encrypt(b"first").unwrap();
    dec.decrypt(&ct).unwrap();
    assert!(matches!(dec.decrypt(&ct), Err(CipherError::Replay { .. })));
    let mut ct2 = enc.encrypt(b"second").unwrap();
    ct2[10] ^= 0xFF;
    assert!(matches!(dec.decrypt(&ct2), Err(CipherError::AuthFailed)));
}
