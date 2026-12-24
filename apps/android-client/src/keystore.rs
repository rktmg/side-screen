//! Seals the phone's key with one that is kept by Android's Keystore, in secure
//! hardware on most phones. That one can be used on this phone by this app, but
//! never read. The sealed file is therefore worthless on any other phone.
//!
//! The Keystore itself cannot do the handshake: X25519 came with Android 13.
//! Everything used here exists since Android 6.

use crate::ffi::ANativeActivity;
use crate::jni::{int, object, Jni, Object};
use sidescreen_security::{Vault, VaultError};
use std::ffi::CStr;
use std::path::PathBuf;
use std::ptr::null_mut;

const STORE: &str = "AndroidKeyStore";
const ALIAS: &str = "sidescreen-identity";
const CIPHER: &str = "AES/GCM/NoPadding";
const CONTEXT: &[u8] = b"SideScreen identity v1";
const ENCRYPT: i32 = 1;
const DECRYPT: i32 = 2;
const TAG_BITS: i32 = 128;

/// Usable on a thread without access to Java.
pub struct Keystore(pub *mut ANativeActivity);

impl Vault for Keystore {
    /// `[length of the IV][IV][ciphertext and tag]`
    fn seal(&self, secret: &[u8]) -> Result<Vec<u8>, VaultError> {
        self.run(|jni| {
            let key = existing_key(jni)?.or_else(|| new_key(jni))?;
            let cipher = jni.get_static(c"javax/crypto/Cipher", c"getInstance", CIPHER_TYPE, &[object(jni.string(CIPHER)?)])?;
            let init = |key| jni.run(cipher, c"init", c"(ILjava/security/Key;)V", &[int(ENCRYPT), object(key)]);
            if init(key).is_none() {
                // A new key replaces one that Android has invalidated.
                if !jni.threw(INVALIDATED) {
                    return None;
                }
                init(new_key(jni)?)?;
            }
            let iv = jni.bytes(jni.get(cipher, c"getIV", c"()[B", &[])?)?;
            jni.run(cipher, c"updateAAD", c"([B)V", &[object(jni.byte_array(CONTEXT)?)])?;
            let sealed = jni.bytes(jni.get(cipher, c"doFinal", c"([B)[B", &[object(jni.byte_array(secret)?)])?)?;
            Some([&[u8::try_from(iv.len()).ok()?], &iv[..], &sealed].concat())
        })
        .ok_or_else(|| VaultError::Unavailable("the Keystore does not work on this phone".into()))
    }

    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, VaultError> {
        let lost = |why: &str| VaultError::Lost(why.into());
        let (iv, sealed) = sealed
            .split_first()
            .and_then(|(n, rest)| rest.split_at_checked(usize::from(*n)))
            .ok_or_else(|| lost("malformed"))?;
        self.run(|jni| {
            let Some(key) = existing_key(jni)? else { return Some(Err(lost("its Keystore key is not on this phone"))) };
            let cipher = jni.get_static(c"javax/crypto/Cipher", c"getInstance", CIPHER_TYPE, &[object(jni.string(CIPHER)?)])?;
            let iv = [int(TAG_BITS), object(jni.byte_array(iv)?)];
            let iv = jni.new_object(c"javax/crypto/spec/GCMParameterSpec", c"(I[B)V", &iv)?;
            let init = c"(ILjava/security/Key;Ljava/security/spec/AlgorithmParameterSpec;)V";
            if jni.run(cipher, c"init", init, &[int(DECRYPT), object(key), object(iv)]).is_none() {
                let gone = jni.threw(INVALIDATED);
                return gone.then(|| Err(lost("its Keystore key was invalidated")));
            }
            jni.run(cipher, c"updateAAD", c"([B)V", &[object(jni.byte_array(CONTEXT)?)])?;
            match jni.get(cipher, c"doFinal", c"([B)[B", &[object(jni.byte_array(sealed)?)]) {
                Some(secret) => Some(Ok(jni.bytes(secret)?)),
                None => jni.threw(c"javax/crypto/AEADBadTagException").then(|| Err(lost("altered, or sealed by another key"))),
            }
        })
        .unwrap_or_else(|| Err(VaultError::Unavailable("the Keystore does not answer".into())))
    }
}

const INVALIDATED: &CStr = c"android/security/keystore/KeyPermanentlyInvalidatedException";
const CIPHER_TYPE: &CStr = c"(Ljava/lang/String;)Ljavax/crypto/Cipher;";

impl Keystore {
    fn run<R>(&self, f: impl FnOnce(&Jni) -> Option<R>) -> Option<R> {
        // Safety: the activity outlives the thread that owns `self`.
        unsafe { Jni::on_this_thread(self.0, |jni, _| f(jni)) }
    }
}

/// `None`: the Keystore failed. `Some(None)`: it has no such key.
fn existing_key(jni: &Jni) -> Option<Option<Object>> {
    let kind = c"(Ljava/lang/String;)Ljava/security/KeyStore;";
    let store = jni.get_static(c"java/security/KeyStore", c"getInstance", kind, &[object(jni.string(STORE)?)])?;
    jni.run(store, c"load", c"(Ljava/security/KeyStore$LoadStoreParameter;)V", &[object(null_mut())])?;
    let args = [object(jni.string(ALIAS)?), object(null_mut())];
    let key = jni.get(store, c"getKey", c"(Ljava/lang/String;[C)Ljava/security/Key;", &args);
    (key.is_some() || !jni.has_thrown()).then_some(key)
}

fn new_key(jni: &Jni) -> Option<Object> {
    const BUILDER: &CStr = c"android/security/keystore/KeyGenParameterSpec$Builder";
    let builder = jni.new_object(BUILDER, c"(Ljava/lang/String;I)V", &[object(jni.string(ALIAS)?), int(ENCRYPT | DECRYPT)])?;
    let list = c"([Ljava/lang/String;)Landroid/security/keystore/KeyGenParameterSpec$Builder;";
    jni.get(builder, c"setBlockModes", list, &[object(jni.string_array("GCM")?)])?;
    jni.get(builder, c"setEncryptionPaddings", list, &[object(jni.string_array("NoPadding")?)])?;
    jni.get(builder, c"setKeySize", c"(I)Landroid/security/keystore/KeyGenParameterSpec$Builder;", &[int(256)])?;
    let spec = jni.get(builder, c"build", c"()Landroid/security/keystore/KeyGenParameterSpec;", &[])?;
    let kind = c"(Ljava/lang/String;Ljava/lang/String;)Ljavax/crypto/KeyGenerator;";
    let names = [object(jni.string("AES")?), object(jni.string(STORE)?)];
    let generator = jni.get_static(c"javax/crypto/KeyGenerator", c"getInstance", kind, &names)?;
    jni.run(generator, c"init", c"(Ljava/security/spec/AlgorithmParameterSpec;)V", &[object(spec)])?;
    jni.get(generator, c"generateKey", c"()Ljavax/crypto/SecretKey;", &[])
}

/// The app's directory whose content Android never backs up or transfers.
///
/// # Safety
/// The activity must be valid, and this thread without access to Java.
pub unsafe fn private_directory(activity: *mut ANativeActivity) -> Option<PathBuf> {
    unsafe {
        Jni::on_this_thread(activity, |jni, a| {
            let file = jni.get(a, c"getNoBackupFilesDir", c"()Ljava/io/File;", &[])?;
            jni.text(jni.get(file, c"getAbsolutePath", c"()Ljava/lang/String;", &[])?)
        })
        .map(PathBuf::from)
    }
}
