//! The key in a YubiKey's PIV applet, as a source of the agent.
//!
//! The key is the one in slot 9a ("PIV Authentication"), which is also what
//! `ssh -I` and `yubico-piv-tool` use for ssh. It never leaves the YubiKey:
//! every signature is made there, after the PIN and, if the key was made
//! that way, a touch. `ykman piv keys generate 9a` makes one.
//!
//! The YubiKey is opened for each request and let go afterwards, so that
//! other programs (gpg, ykman) can use it in between. The PIN is kept until
//! Keys > Lock Keys, since a new connection has to give it again.

use crate::agent::{self, Action, Advice, Does, Identity, Secret, Source, Ui};
use std::path::{Path, PathBuf};
use ssh_key::HashAlg;
use yubikey::piv::{AlgorithmId, ManagementAlgorithmId, SlotId};
use yubikey::{Error, TouchPolicy, YubiKey};

const SLOT: SlotId = SlotId::Authentication;

/// `DigestInfo` of PKCS #1 v1.5 for SHA-256 and SHA-512, up to the hash.
const SHA256_PREFIX: &[u8] = &[
    0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05, 0x00, 0x04, 0x20,
];
const SHA512_PREFIX: &[u8] = &[
    0x30, 0x51, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03, 0x05, 0x00, 0x04, 0x40,
];

/// Where Yubico's page for `ykman`, the tool that makes a key, is.
const YKMAN_PAGE: &str = "https://www.yubico.com/support/download/yubikey-manager/";

/// What `ykman` is given to make a key in slot 9a. The public key it
/// writes is not needed: rosh reads it from the YubiKey.
const GENERATE: &str = "piv keys generate --algorithm ECCP256 --pin-policy ONCE --touch-policy CACHED 9a yubikey-9a.pem";

/// How a package manager installs `ykman`, where there is one to name.
const INSTALL: Option<&str> = if cfg!(windows) {
    Some("winget install Yubico.YubiKeyManagerCLI")
} else if cfg!(target_os = "macos") {
    Some("brew install ykman")
} else {
    None
};

/// Finds `ykman`: in the directories of `PATH`, or where its installer
/// puts it. A program started from the Dock or the Start menu does not
/// always have the `PATH` of a shell.
fn find_ykman(path: &[PathBuf]) -> Option<PathBuf> {
    let name = if cfg!(windows) { "ykman.exe" } else { "ykman" };
    let usual: &[&str] = if cfg!(windows) {
        &[r"C:\Program Files\Yubico\YubiKey Manager CLI", r"C:\Program Files\Yubico\YubiKey Manager"]
    } else {
        &["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"]
    };
    let usual = usual.iter().map(PathBuf::from);
    path.iter().cloned().chain(usual).map(|directory| directory.join(name)).find(|file| file.is_file())
}

/// What to tell the user whose YubiKey has no key in the slot. `ykman` is
/// where the tool is, if it is installed.
fn no_key_advice(ykman: Option<&Path>) -> Advice {
    let copy = |label: &str, text: String| Action { label: label.into(), does: Does::Copy(text) };
    let no_key = "The YubiKey has no key in PIV slot 9a that rosh can use (P-256, P-384 or RSA 2048).";
    let after = "It asks for the management key (Enter, if it was never changed) and makes the key in the YubiKey. \
                 Then tick Keys > Use YubiKey again.";
    match ykman {
        Some(ykman) => {
            // By its full name, quoted: it may not be on the PATH of the shell.
            let command = format!("\"{}\" {GENERATE}", ykman.display());
            let command = if cfg!(windows) { format!("& {command}") } else { command };
            Advice {
                detail: format!("{no_key} ykman makes one:\n\n{command}\n\n{after}"),
                actions: vec![copy("Copy Command", command), agent::guide("yubikey.md#make-the-key")],
            }
        }
        None => {
            let command = format!("ykman {GENERATE}");
            let mut actions = vec![Action { label: "Open Download Page".into(), does: Does::Open(YKMAN_PAGE.into()) }];
            let install = match INSTALL {
                Some(install) => {
                    actions.push(copy("Copy Install Command", install.to_string()));
                    format!("{YKMAN_PAGE}\nor: {install}")
                }
                None => YKMAN_PAGE.to_string(),
            };
            actions.push(copy("Copy Key Command", command.clone()));
            actions.push(agent::guide("yubikey.md#make-the-key"));
            Advice {
                detail: format!(
                    "{no_key} ykman, Yubico's tool, makes one, and it is not installed. Get it from\n\n{install}\n\n\
                     Then, in a new tab:\n\n{command}\n\n{after}"
                ),
                actions,
            }
        }
    }
}

/// What is known of the key in the slot.
#[derive(Clone)]
struct Key {
    blob: Vec<u8>,
    algorithm: AlgorithmId,
    serial: u32,
    /// Whether a signature may wait for a touch.
    touch: bool,
}

#[derive(Default)]
pub struct Piv {
    pin: Option<Secret>,
}

/// The public key of a slot, as the YubiKey tells it or as the slot's
/// certificate has it: the algorithm and the key's bytes.
fn public_key(yubikey: &mut YubiKey) -> Option<(AlgorithmId, Vec<u8>, bool)> {
    if let Ok(metadata) = yubikey::piv::metadata(yubikey, SLOT)
        && let (ManagementAlgorithmId::Asymmetric(algorithm), Some(public)) = (metadata.algorithm, metadata.public)
    {
        let touch = !matches!(metadata.policy, Some((_, TouchPolicy::Never)));
        return Some((algorithm, public.subject_public_key.raw_bytes().to_vec(), touch));
    }
    // An older YubiKey: the certificate that came with the key.
    let certificate = yubikey::certificate::Certificate::read(yubikey, SLOT).ok()?;
    let bytes = certificate.subject_pki().subject_public_key.raw_bytes().to_vec();
    let algorithm = match bytes.len() {
        65 => AlgorithmId::EccP256,
        97 => AlgorithmId::EccP384,
        _ => AlgorithmId::Rsa2048,
    };
    Some((algorithm, bytes, true))
}

fn read_key(yubikey: &mut YubiKey) -> Option<Key> {
    let (algorithm, bytes, touch) = public_key(yubikey)?;
    let blob = match algorithm {
        AlgorithmId::EccP256 => agent::ecdsa_blob("nistp256", &bytes),
        AlgorithmId::EccP384 => agent::ecdsa_blob("nistp384", &bytes),
        AlgorithmId::Rsa2048 => {
            let (modulus, exponent) = agent::der_pair(&bytes)?;
            let mut blob = Vec::new();
            agent::put_string(&mut blob, b"ssh-rsa");
            agent::put_mpint(&mut blob, exponent);
            agent::put_mpint(&mut blob, modulus);
            blob
        }
        // RSA with 1024 bits: no server should take it.
        _ => return None,
    };
    Some(Key { blob, algorithm, serial: yubikey.serial().0, touch })
}

/// What the YubiKey signs for `data`, and the name of the signature.
fn to_sign(algorithm: AlgorithmId, data: &[u8], flags: u32) -> Result<(Vec<u8>, &'static str), String> {
    match algorithm {
        AlgorithmId::EccP256 => Ok((HashAlg::Sha256.digest(data), "nistp256")),
        AlgorithmId::EccP384 => {
            use ssh_key::sha2::Digest;
            Ok((ssh_key::sha2::Sha384::digest(data).to_vec(), "nistp384"))
        }
        _ => {
            let (hash, prefix, name) = match flags {
                flags if flags & 4 != 0 => (HashAlg::Sha512, SHA512_PREFIX, "rsa-sha2-512"),
                flags if flags & 2 != 0 => (HashAlg::Sha256, SHA256_PREFIX, "rsa-sha2-256"),
                _ => return Err("the server wants an ssh-rsa (SHA-1) signature, which rosh does not make".into()),
            };
            let digest = hash.digest(data);
            // 00 01 ff ... ff 00 DigestInfo, as long as the modulus (2048 bits).
            let mut padded = vec![0xff; 256];
            let start = 256 - prefix.len() - digest.len();
            padded[0] = 0;
            padded[1] = 1;
            padded[start - 1] = 0;
            padded[start..start + prefix.len()].copy_from_slice(prefix);
            padded[start + prefix.len()..].copy_from_slice(&digest);
            Ok((padded, name))
        }
    }
}

impl Piv {
    /// Gives the YubiKey the PIN, asking for it if it is not known. An
    /// empty error means the user declined.
    fn verify(&mut self, yubikey: &mut YubiKey, ui: &Ui) -> Result<(), String> {
        let mut detail = "For signatures with the key in the YubiKey.".to_string();
        loop {
            let pin = match self.pin.take() {
                Some(pin) => pin,
                None => ui.secret("PIN of the YubiKey", &detail).ok_or_else(String::new)?,
            };
            match yubikey.verify_pin(pin.as_bytes()) {
                Ok(()) => {
                    self.pin = Some(pin);
                    return Ok(());
                }
                // Never try a PIN twice: three wrong ones block the YubiKey.
                Err(Error::WrongPin { tries: 0 }) | Err(Error::PinLocked) => {
                    // With buttons, and so not as the error: that one
                    // would be a second message.
                    let command = "ykman piv access unblock-pin";
                    ui.offer(
                        "The PIN of the YubiKey is blocked",
                        &format!("Three wrong PINs block it. The PUK unblocks it and sets a new PIN:\n\n{command}"),
                        vec![Action { label: "Copy Command".into(), does: Does::Copy(command.into()) }, agent::guide("yubikey.md#a-blocked-pin")],
                    );
                    return Err(String::new());
                }
                Err(Error::WrongPin { tries }) => detail = format!("That was not the PIN. {tries} tries are left."),
                Err(err) => return Err(format!("YubiKey: {err}")),
            }
        }
    }

    fn sign_with(&mut self, key: &Key, data: &[u8], flags: u32, ui: &Ui) -> Result<Vec<u8>, String> {
        let (input, name) = to_sign(key.algorithm, data, flags)?;
        let mut yubikey = YubiKey::open_by_serial(yubikey::Serial(key.serial)).map_err(|err| format!("YubiKey: {err}"))?;
        // Without a PIN first: the key may not want one. A YubiKey that
        // does refuses at once, before it waits for a touch.
        let mut signed = if self.pin.is_none() { self.touch(&mut yubikey, key, &input, ui) } else { Err(Error::AuthenticationError) };
        if signed.is_err() {
            self.verify(&mut yubikey, ui)?;
            signed = self.touch(&mut yubikey, key, &input, ui);
        }
        let signed = signed.map_err(|err| format!("YubiKey: {err} (was it touched in time?)"))?;
        if name.starts_with("nistp") {
            agent::ecdsa_signature(name, &signed)
        } else {
            let mut signature = Vec::new();
            agent::put_string(&mut signature, name.as_bytes());
            agent::put_string(&mut signature, &signed);
            Ok(signature)
        }
    }

    /// One signature, with a line in the window while the YubiKey may be
    /// waiting to be touched.
    fn touch(&self, yubikey: &mut YubiKey, key: &Key, input: &[u8], ui: &Ui) -> Result<yubikey::Buffer, Error> {
        if key.touch {
            ui.notice(Some("Touch the YubiKey if it blinks"));
        }
        let signed = yubikey::piv::sign_data(yubikey, input, key.algorithm, SLOT);
        if key.touch {
            ui.notice(None);
        }
        signed
    }
}

impl Source for Piv {
    fn identities(&mut self) -> Vec<Identity> {
        // Asked of the YubiKey each time: it may have been pulled, or
        // swapped for another.
        let Some(key) = YubiKey::open().ok().and_then(|mut yubikey| read_key(&mut yubikey)) else {
            return Vec::new();
        };
        vec![Identity { blob: key.blob, comment: format!("YubiKey {} PIV", key.serial) }]
    }

    fn sign(&mut self, blob: &[u8], data: &[u8], flags: u32, ui: &Ui) -> Option<Result<Vec<u8>, String>> {
        let key = YubiKey::open().ok().and_then(|mut yubikey| read_key(&mut yubikey)).filter(|key| key.blob == blob)?;
        Some(self.sign_with(&key, data, flags, ui))
    }

    /// Asks for the PIN now and has the YubiKey check it.
    fn unlock(&mut self, ui: &Ui) -> usize {
        let Ok(mut yubikey) = YubiKey::open() else { return 0 };
        if read_key(&mut yubikey).is_none() {
            return 0;
        }
        match self.verify(&mut yubikey, ui) {
            Ok(()) => 1,
            Err(err) => {
                if !err.is_empty() {
                    ui.message("The YubiKey was not unlocked", &err);
                }
                0
            }
        }
    }

    fn lock(&mut self) {
        self.pin = None;
    }

    fn missing(&mut self) -> Option<Advice> {
        let mut yubikey = match YubiKey::open() {
            Ok(yubikey) => yubikey,
            Err(err) => {
                let detail = format!("No YubiKey was found ({err}). The agent will use it once it is plugged in.");
                return Some(Advice { detail, actions: Vec::new() });
            }
        };
        if read_key(&mut yubikey).is_some() {
            return None;
        }
        let directories: Vec<PathBuf> = std::env::var_os("PATH").map(|path| std::env::split_paths(&path).collect()).unwrap_or_default();
        Some(no_key_advice(find_ykman(&directories).as_deref()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rsa_input_is_padded_to_the_modulus() {
        let (padded, name) = to_sign(AlgorithmId::Rsa2048, b"abc", 2).unwrap();
        assert_eq!(name, "rsa-sha2-256");
        assert_eq!(padded.len(), 256);
        assert_eq!(&padded[..3], [0, 1, 0xff]);
        let digest = HashAlg::Sha256.digest(b"abc");
        assert_eq!(&padded[256 - 32..], &digest[..]);
        assert_eq!(padded[256 - 32 - SHA256_PREFIX.len() - 1], 0);
        assert_eq!(padded[256 - 32 - SHA256_PREFIX.len() - 2], 0xff);
        assert!(to_sign(AlgorithmId::Rsa2048, b"abc", 0).is_err());
        assert_eq!(to_sign(AlgorithmId::Rsa2048, b"abc", 4).unwrap().1, "rsa-sha2-512");
    }

    #[test]
    fn the_advice_depends_on_whether_ykman_is_there() {
        // An empty PATH and a name that is nowhere: the usual places may
        // have a ykman on the machine that runs the test.
        let dir = std::env::temp_dir().join(format!("rosh-ykman-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let name = if cfg!(windows) { "ykman.exe" } else { "ykman" };
        std::fs::write(dir.join(name), "").unwrap();
        assert_eq!(find_ykman(std::slice::from_ref(&dir)), Some(dir.join(name)));

        let there = no_key_advice(Some(&dir.join(name)));
        let [Action { does: Does::Copy(command), .. }, guide] = &there.actions[..] else { panic!("{:?}", there.actions) };
        assert_eq!(*guide, agent::guide("yubikey.md#make-the-key"));
        assert!(command.contains(&dir.join(name).display().to_string()) && command.ends_with(GENERATE), "{command}");
        assert!(there.detail.contains(command.as_str()));

        let missing = no_key_advice(None);
        assert!(missing.detail.contains(YKMAN_PAGE) && missing.detail.contains("not installed"));
        assert_eq!(missing.actions[0].does, Does::Open(YKMAN_PAGE.into()));
        let [.., key, guide] = &missing.actions[..] else { panic!("{:?}", missing.actions) };
        assert_eq!(key.does, Does::Copy(format!("ykman {GENERATE}")));
        assert_eq!(*guide, agent::guide("yubikey.md#make-the-key"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ecdsa_input_is_the_hash() {
        let (input, name) = to_sign(AlgorithmId::EccP256, b"abc", 0).unwrap();
        assert_eq!((input.len(), name), (32, "nistp256"));
        let (input, name) = to_sign(AlgorithmId::EccP384, b"abc", 0).unwrap();
        assert_eq!((input.len(), name), (48, "nistp384"));
    }
}
