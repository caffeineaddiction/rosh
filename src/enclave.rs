//! Keys in the Secure Enclave of a Mac.
//!
//! Two things are kept there:
//!
//! * an ssh key (`ecdsa-sha2-nistp256`, the only kind the enclave makes),
//!   which the agent signs with. Keys > Create Secure Enclave Key makes it;
//! * a key that encrypts the passphrases of the key files of `agent_keys`,
//!   so that Touch ID opens them instead of typing (Keys > Save Passphrases
//!   with Touch ID).
//!
//! Neither key can leave the enclave, and each use asks for Touch ID or the
//! password of the Mac. What is on disk, in `keys` next to `settings.json`,
//! is the enclave's own wrapped form of a key (`*.sekey`), which only the
//! enclave of this Mac can use, and the encrypted passphrases (`*.pass`).
//! Deleting a file destroys what it holds.
//!
//! The keys are not put in the keychain, which is what lets this work
//! without an entitlement, and so in a build that is not signed with a
//! Developer ID too. The enclave is told to load a key by the attribute
//! `toid`, as CryptoKit does.

use crate::agent::{self, Identity, Secret, Source, Ui};
use core_foundation::base::{CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::data::{CFData, CFDataRef};
use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
use core_foundation::error::{CFError, CFErrorRef};
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};
use std::path::PathBuf;

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecAttrKeyType: CFStringRef;
    static kSecAttrKeyTypeECSECPrimeRandom: CFStringRef;
    static kSecAttrKeySizeInBits: CFStringRef;
    static kSecAttrKeyClass: CFStringRef;
    static kSecAttrKeyClassPrivate: CFStringRef;
    static kSecAttrTokenID: CFStringRef;
    static kSecAttrTokenIDSecureEnclave: CFStringRef;
    static kSecAttrIsPermanent: CFStringRef;
    static kSecAttrAccessControl: CFStringRef;
    static kSecPrivateKeyAttrs: CFStringRef;
    static kSecAttrAccessibleWhenUnlockedThisDeviceOnly: CFStringRef;
    static kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly: CFStringRef;
    static kSecKeyAlgorithmECDSASignatureMessageX962SHA256: CFStringRef;
    static kSecKeyAlgorithmECIESEncryptionCofactorVariableIVX963SHA256AESGCM: CFStringRef;

    fn SecAccessControlCreateWithFlags(
        allocator: CFTypeRef,
        protection: CFTypeRef,
        flags: usize,
        error: *mut CFErrorRef,
    ) -> CFTypeRef;
    fn SecKeyCreateRandomKey(parameters: CFDictionaryRef, error: *mut CFErrorRef) -> CFTypeRef;
    fn SecKeyCreateWithData(data: CFDataRef, attributes: CFDictionaryRef, error: *mut CFErrorRef) -> CFTypeRef;
    fn SecKeyCopyAttributes(key: CFTypeRef) -> CFDictionaryRef;
    fn SecKeyCopyPublicKey(key: CFTypeRef) -> CFTypeRef;
    fn SecKeyCopyExternalRepresentation(key: CFTypeRef, error: *mut CFErrorRef) -> CFDataRef;
    fn SecKeyCreateSignature(key: CFTypeRef, algorithm: CFStringRef, data: CFDataRef, error: *mut CFErrorRef) -> CFDataRef;
    fn SecKeyCreateEncryptedData(key: CFTypeRef, algorithm: CFStringRef, data: CFDataRef, error: *mut CFErrorRef) -> CFDataRef;
    fn SecKeyCreateDecryptedData(key: CFTypeRef, algorithm: CFStringRef, data: CFDataRef, error: *mut CFErrorRef) -> CFDataRef;
}

/// `kSecAccessControlUserPresence`: Touch ID or the password, at each use.
const USER_PRESENCE: usize = 1 << 0;
/// `kSecAccessControlPrivateKeyUsage`: the enclave may use the key.
const PRIVATE_KEY_USAGE: usize = 1 << 30;

/// The attribute that holds the enclave's wrapped form of a key. Security
/// has no public name for it.
const TOKEN_OID: &str = "toid";

const SSH_KEY_FILE: &str = "enclave.sekey";
const WRAP_KEY_FILE: &str = "wrap.sekey";

/// A `SecKey`.
struct Key(CFType);

// SAFETY: a SecKey may be used from any thread.
unsafe impl Send for Key {}

/// A static string of Security as a value for a dictionary.
fn constant(string: CFStringRef) -> CFString {
    // SAFETY: the statics of Security are valid strings that are never freed.
    unsafe { CFString::wrap_under_get_rule(string) }
}

/// What went wrong, from the error a call left. Empty when the user said
/// no to Touch ID: they know.
fn failure(what: &str, error: CFErrorRef) -> String {
    if error.is_null() {
        return format!("{what} failed");
    }
    // SAFETY: the call that failed made the error and gave it to us.
    let error = unsafe { CFError::wrap_under_create_rule(error) };
    // LAErrorUserCancel and errSecUserCanceled.
    if matches!(error.code(), -2 | -128) {
        return String::new();
    }
    format!("{what}: {} ({})", error.description(), error.code())
}

/// Takes what a `Create` or `Copy` call returned, or says what went wrong.
fn made(what: &str, object: CFTypeRef, error: CFErrorRef) -> Result<CFType, String> {
    if object.is_null() {
        return Err(failure(what, error));
    }
    // SAFETY: not null, and the caller owns what such a call returns.
    Ok(unsafe { CFType::wrap_under_create_rule(object) })
}

fn made_data(what: &str, data: CFDataRef, error: CFErrorRef) -> Result<Vec<u8>, String> {
    if data.is_null() {
        return Err(failure(what, error));
    }
    // SAFETY: as in `made`.
    Ok(unsafe { CFData::wrap_under_create_rule(data) }.bytes().to_vec())
}

/// Makes a key in the enclave and returns its wrapped form. `presence`: each
/// use asks for Touch ID or the password. The tests make keys without, to
/// run where nobody can answer.
fn generate(presence: bool) -> Result<Vec<u8>, String> {
    let mut error: CFErrorRef = std::ptr::null_mut();
    let (flags, protection) = if presence {
        // SAFETY: reading a constant of Security.
        (PRIVATE_KEY_USAGE | USER_PRESENCE, unsafe { kSecAttrAccessibleWhenUnlockedThisDeviceOnly })
    } else {
        // SAFETY: as above.
        (PRIVATE_KEY_USAGE, unsafe { kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly })
    };
    // SAFETY: valid arguments; the result is checked in `made`.
    let access = unsafe { SecAccessControlCreateWithFlags(std::ptr::null(), protection.cast(), flags, &mut error) };
    let access = made("access control", access, error)?;

    // SAFETY: reading constants of Security, here and below.
    let private = CFDictionary::from_CFType_pairs(&[
        (constant(unsafe { kSecAttrIsPermanent }), CFBoolean::false_value().as_CFType()),
        (constant(unsafe { kSecAttrAccessControl }), access),
    ]);
    let attributes = CFDictionary::from_CFType_pairs(&[
        (constant(unsafe { kSecAttrKeyType }), constant(unsafe { kSecAttrKeyTypeECSECPrimeRandom }).as_CFType()),
        (constant(unsafe { kSecAttrKeySizeInBits }), CFNumber::from(256).as_CFType()),
        (constant(unsafe { kSecAttrTokenID }), constant(unsafe { kSecAttrTokenIDSecureEnclave }).as_CFType()),
        (constant(unsafe { kSecPrivateKeyAttrs }), private.as_CFType()),
    ]);
    // SAFETY: a dictionary of the attributes the call documents.
    let key = unsafe { SecKeyCreateRandomKey(attributes.as_concrete_TypeRef(), &mut error) };
    let key = made("making a key in the Secure Enclave", key, error)?;

    // SAFETY: `key` is a SecKey; the caller owns the dictionary.
    let described = unsafe { SecKeyCopyAttributes(key.as_CFTypeRef()) };
    if described.is_null() {
        return Err("the new key has no attributes".into());
    }
    // SAFETY: not null, ours.
    let described: CFDictionary<CFString, CFType> = unsafe { CFDictionary::wrap_under_create_rule(described) };
    let wrapped = described.find(CFString::from_static_string(TOKEN_OID)).and_then(|value| value.downcast::<CFData>());
    Ok(wrapped.ok_or("the new key is not in the Secure Enclave")?.bytes().to_vec())
}

/// Has the enclave take up a key from its wrapped form. Nothing is asked
/// of the user for that.
fn load(wrapped: &[u8]) -> Result<Key, String> {
    let mut error: CFErrorRef = std::ptr::null_mut();
    // SAFETY: reading constants of Security.
    let attributes = CFDictionary::from_CFType_pairs(&[
        (constant(unsafe { kSecAttrKeyType }), constant(unsafe { kSecAttrKeyTypeECSECPrimeRandom }).as_CFType()),
        (constant(unsafe { kSecAttrKeyClass }), constant(unsafe { kSecAttrKeyClassPrivate }).as_CFType()),
        (constant(unsafe { kSecAttrTokenID }), constant(unsafe { kSecAttrTokenIDSecureEnclave }).as_CFType()),
        (CFString::from_static_string(TOKEN_OID), CFData::from_buffer(wrapped).as_CFType()),
    ]);
    // The key's data is in the attributes: the data itself is empty.
    let nothing = CFData::from_buffer(&[]);
    // SAFETY: valid data and attributes.
    let key = unsafe { SecKeyCreateWithData(nothing.as_concrete_TypeRef(), attributes.as_concrete_TypeRef(), &mut error) };
    Ok(Key(made("loading the key of the Secure Enclave (was it made on another Mac?)", key, error)?))
}

impl Key {
    /// The public point, 65 bytes.
    fn public(&self) -> Result<(CFType, Vec<u8>), String> {
        let mut error: CFErrorRef = std::ptr::null_mut();
        // SAFETY: `self.0` is a SecKey.
        let public = made("the public key", unsafe { SecKeyCopyPublicKey(self.0.as_CFTypeRef()) }, std::ptr::null_mut())?;
        // SAFETY: `public` is a SecKey.
        let point = unsafe { SecKeyCopyExternalRepresentation(public.as_CFTypeRef(), &mut error) };
        let point = made_data("the public key", point, error)?;
        Ok((public, point))
    }

    /// Signs `data` (the enclave hashes it with SHA-256): a signature in DER.
    fn sign(&self, data: &[u8]) -> Result<Vec<u8>, String> {
        let mut error: CFErrorRef = std::ptr::null_mut();
        let data = CFData::from_buffer(data);
        // SAFETY: a SecKey, a constant of Security and valid data.
        let signature = unsafe {
            SecKeyCreateSignature(
                self.0.as_CFTypeRef(),
                kSecKeyAlgorithmECDSASignatureMessageX962SHA256,
                data.as_concrete_TypeRef(),
                &mut error,
            )
        };
        made_data("signing in the Secure Enclave", signature, error)
    }

    /// Encrypts for this key. Needs only the public half: nothing is asked.
    fn encrypt(&self, plain: &[u8]) -> Result<Vec<u8>, String> {
        let mut error: CFErrorRef = std::ptr::null_mut();
        let (public, _) = self.public()?;
        let plain = CFData::from_buffer(plain);
        // SAFETY: as in `sign`.
        let encrypted = unsafe {
            SecKeyCreateEncryptedData(
                public.as_CFTypeRef(),
                kSecKeyAlgorithmECIESEncryptionCofactorVariableIVX963SHA256AESGCM,
                plain.as_concrete_TypeRef(),
                &mut error,
            )
        };
        made_data("encrypting", encrypted, error)
    }

    fn decrypt(&self, encrypted: &[u8]) -> Result<zeroize::Zeroizing<Vec<u8>>, String> {
        let mut error: CFErrorRef = std::ptr::null_mut();
        let encrypted = CFData::from_buffer(encrypted);
        // SAFETY: as in `sign`.
        let plain = unsafe {
            SecKeyCreateDecryptedData(
                self.0.as_CFTypeRef(),
                kSecKeyAlgorithmECIESEncryptionCofactorVariableIVX963SHA256AESGCM,
                encrypted.as_concrete_TypeRef(),
                &mut error,
            )
        };
        made_data("decrypting in the Secure Enclave", plain, error).map(zeroize::Zeroizing::new)
    }
}

/// Where the wrapped keys and the encrypted passphrases are.
fn dir() -> Option<PathBuf> {
    Some(crate::settings::path()?.parent()?.join("keys"))
}

/// Writes a file that only the user can read.
fn write_private(name: &str, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let dir = dir().ok_or("no configuration directory")?;
    let say = |err: std::io::Error| format!("{}: {err}", dir.join(name).display());
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).map_err(say)?;
    let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(dir.join(name)).map_err(say)?;
    file.write_all(bytes).map_err(say)
}

fn read(name: &str) -> Option<Vec<u8>> {
    std::fs::read(dir()?.join(name)).ok()
}

fn identity_of(key: &Key) -> Result<Identity, String> {
    let (_, point) = key.public()?;
    Ok(Identity { blob: agent::ecdsa_blob("nistp256", &point), comment: "rosh Secure Enclave".into() })
}

/// Whether there is an ssh key in the enclave.
pub fn exists() -> bool {
    read(SSH_KEY_FILE).is_some()
}

/// Makes the ssh key and returns its line for `authorized_keys`.
pub fn create() -> Result<String, String> {
    if exists() {
        return Err("There is a key already. Keys > Copy Public Keys gives its public half.".into());
    }
    let wrapped = generate(true)?;
    let identity = identity_of(&load(&wrapped)?)?;
    write_private(SSH_KEY_FILE, &wrapped)?;
    identity.line().ok_or_else(|| "the new key cannot be written as a line".into())
}

/// Destroys the ssh key: what is in the file is all there is of it.
pub fn delete() -> Result<(), String> {
    let path = dir().ok_or("no configuration directory")?.join(SSH_KEY_FILE);
    std::fs::remove_file(&path).map_err(|err| format!("{}: {err}", path.display()))
}

/// The file with the passphrase of the key file with this fingerprint.
fn passphrase_file(fingerprint: &str) -> String {
    let name: String = fingerprint.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    format!("{name}.pass")
}

/// The key that encrypts the passphrases; made at the first use.
fn wrap_key(make: bool) -> Result<Key, String> {
    match read(WRAP_KEY_FILE) {
        Some(wrapped) => load(&wrapped),
        None if make => {
            let wrapped = generate(true)?;
            write_private(WRAP_KEY_FILE, &wrapped)?;
            load(&wrapped)
        }
        None => Err("no passphrases are stored".into()),
    }
}

/// Stores a passphrase so that only the enclave, after Touch ID, gives it
/// back.
pub fn store_passphrase(fingerprint: &str, passphrase: &Secret) -> Result<(), String> {
    let encrypted = wrap_key(true)?.encrypt(passphrase.as_bytes())?;
    write_private(&passphrase_file(fingerprint), &encrypted)
}

/// The stored passphrase of a key file, if there is one and the user lets
/// the enclave give it.
pub fn stored_passphrase(fingerprint: &str) -> Option<Secret> {
    let encrypted = read(&passphrase_file(fingerprint))?;
    let plain = wrap_key(false).ok()?.decrypt(&encrypted).ok()?;
    Some(Secret::new(String::from_utf8(plain.to_vec()).ok()?))
}

pub fn forget_passphrase(fingerprint: &str) {
    if let Some(dir) = dir() {
        let _ = std::fs::remove_file(dir.join(passphrase_file(fingerprint)));
    }
}

/// Removes every stored passphrase and the key that encrypted them, and
/// returns how many there were.
pub fn forget_passphrases() -> usize {
    let Some(dir) = dir() else { return 0 };
    let mut count = 0;
    for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        if entry.path().extension().is_some_and(|extension| extension == "pass") && std::fs::remove_file(entry.path()).is_ok() {
            count += 1;
        }
    }
    let _ = std::fs::remove_file(dir.join(WRAP_KEY_FILE));
    count
}

/// The ssh key of the enclave as a source of the agent.
#[derive(Default)]
pub struct Enclave {
    /// The key as it was last read from its file, with the file's content:
    /// the menu makes and deletes the file while the agent runs.
    loaded: Option<(Vec<u8>, Key, Identity)>,
}

impl Enclave {
    fn current(&mut self) -> Option<&(Vec<u8>, Key, Identity)> {
        let wrapped = read(SSH_KEY_FILE);
        if wrapped.as_deref() != self.loaded.as_ref().map(|(bytes, ..)| bytes.as_slice()) {
            self.loaded = wrapped.and_then(|wrapped| {
                let key = load(&wrapped).ok()?;
                let identity = identity_of(&key).ok()?;
                Some((wrapped, key, identity))
            });
        }
        self.loaded.as_ref()
    }
}

impl Source for Enclave {
    fn identities(&mut self) -> Vec<Identity> {
        self.current().map(|(_, _, identity)| identity.clone()).into_iter().collect()
    }

    fn sign(&mut self, blob: &[u8], data: &[u8], _flags: u32, _ui: &Ui) -> Option<Result<Vec<u8>, String>> {
        let (_, key, _) = self.current().filter(|(_, _, identity)| identity.blob == blob)?;
        // macOS asks for Touch ID or the password itself.
        Some(key.sign(data).and_then(|der| agent::ecdsa_signature("nistp256", &der)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // These talk to the real enclave, with keys that do not ask for the
    // user, so that they run from ssh. The keys are never stored.

    #[test]
    fn a_key_is_made_loaded_again_and_signs() {
        use signature::Verifier;
        let wrapped = generate(false).unwrap();
        let key = load(&wrapped).unwrap();
        let identity = identity_of(&key).unwrap();
        let line = identity.line().unwrap();
        assert!(line.starts_with("ecdsa-sha2-nistp256 AAAA"), "{line}");

        let signature = agent::ecdsa_signature("nistp256", &key.sign(b"to be signed").unwrap()).unwrap();
        let signature = ssh_key::Signature::try_from(&signature[..]).unwrap();
        let public = ssh_key::PublicKey::from_bytes(&identity.blob).unwrap();
        public.key_data().verify(b"to be signed", &signature).unwrap();
    }

    #[test]
    fn what_the_key_encrypts_it_decrypts() {
        let key = load(&generate(false).unwrap()).unwrap();
        let encrypted = key.encrypt(b"open sesame").unwrap();
        assert_ne!(encrypted, b"open sesame");
        assert_eq!(&key.decrypt(&encrypted).unwrap()[..], b"open sesame");
    }

    #[test]
    fn a_fingerprint_names_a_file() {
        assert_eq!(passphrase_file("SHA256:ab/c+d"), "SHA256_ab_c_d.pass");
    }
}
