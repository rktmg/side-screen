//! Security crate integration tests (protocol v5: Noise handshake + sealed frames).
use sidescreen_security::*;

fn secured() -> (Secured, Secured) {
    let (phone, mac) = (Identity::generate(), Identity::generate());
    let (mut p, mut m) = (handshake(&phone, true), handshake(&mac, false));
    m.read(&p.write(b"").unwrap()).unwrap();
    p.read(&m.write(b"").unwrap()).unwrap();
    m.read(&p.write(b"name").unwrap()).unwrap();
    (Secured::new(p, true).unwrap(), Secured::new(m, false).unwrap())
}

#[test]
fn end_to_end_sealed_exchange() {
    let (mut phone, mut mac) = secured();
    let mut wire = Vec::new();
    for i in 0u8..10 { wire.extend(seal(&mut phone.keys.send, &[i; 100]).unwrap()); }
    let mut reader = SealedReader::new();
    let mut src = wire.as_slice();
    for i in 0u8..10 {
        assert_eq!(reader.poll(&mut src, &mut mac.keys.recv).unwrap().unwrap(), vec![i; 100]);
    }
}

#[test]
fn messages_of_another_connection_are_refused() {
    let (mut phone, _) = secured();
    let (_, mut other_mac) = secured();
    let wire = seal(&mut phone.keys.send, b"hello").unwrap();
    assert!(matches!(SealedReader::new().poll(&mut wire.as_slice(), &mut other_mac.keys.recv),
        Err(ChannelError::Cipher(CipherError::AuthFailed))));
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
