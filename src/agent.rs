//! An ssh agent inside rosh.
//!
//! With `"agent": true` in `settings.json`, rosh listens on a socket of its
//! own (a named pipe on Windows) and gives every tab its name in
//! `SSH_AUTH_SOCK`, so that `ssh`, `git` and `wosh` in a tab sign with the
//! keys rosh holds:
//!
//! * key files ([`Files`]): those of `agent_keys`, or every private key in
//!   `~/.ssh` when that list is empty. An encrypted one is opened when it
//!   is first needed: only then is the passphrase asked for;
//! * the key in the PIV applet of a YubiKey (`piv`), with `agent_yubikey`;
//! * on a Mac, a key in the Secure Enclave (`enclave`).
//!
//! Only two requests of the agent protocol are answered: the list of keys
//! and a signature. Keys cannot be added or removed through the socket.
//!
//! Keys > ssh Agent switches the agent on and off while rosh runs. Tabs
//! opened while it is on know of it; a tab's program keeps the environment
//! it was started with.
//!
//! The keys live as long as rosh does. Keys > Lock Keys forgets what was
//! opened and every passphrase and PIN.

// Without the YubiKey and the Secure Enclave, what is here for hardware
// keys has no user.
#![cfg_attr(not(any(feature = "yubikey", target_os = "macos")), allow(dead_code))]

use ssh_key::encoding::Encode;
use ssh_key::{HashAlg, PrivateKey, PublicKey};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

/// A passphrase or a PIN. It is wiped when it is dropped.
pub type Secret = Zeroizing<String>;

const REQUEST_IDENTITIES: u8 = 11;
const SIGN_REQUEST: u8 = 13;
const FAILURE: u8 = 5;
const IDENTITIES_ANSWER: u8 = 12;
const SIGN_RESPONSE: u8 = 14;

/// `SSH_AGENT_RSA_SHA2_256` and `_512`: which hash an RSA signature uses.
const RSA_SHA2_256: u32 = 2;
const RSA_SHA2_512: u32 = 4;

/// No request of ours is nearly as long as this.
const LONGEST_MESSAGE: usize = 256 * 1024;

/// What to do about an agent without keys.
const NO_KEYS: &str = if cfg!(target_os = "macos") {
    "There is no private key in ~/.ssh (ssh-keygen -t ed25519 makes one). \
     Keys > Use YubiKey and Keys > Create Secure Enclave Key are the other ways to a key."
} else if cfg!(feature = "yubikey") {
    "There is no private key in ~/.ssh (ssh-keygen -t ed25519 makes one). \
     Keys > Use YubiKey is the other way to a key."
} else {
    "There is no private key in ~/.ssh (ssh-keygen -t ed25519 makes one)."
};

/// A key file is small. What is larger in `~/.ssh` is not read.
const LARGEST_KEY_FILE: u64 = 64 * 1024;

/// How often a passphrase or PIN is asked for before the signature fails.
const TRIES: usize = 3;

/// What the agent asks of the window.
pub enum Request {
    /// Ask the user for a passphrase or PIN. `None` is the answer when they
    /// decline.
    Secret { title: String, detail: String, reply: flume::Sender<Option<Secret>> },
    /// Show a line while the agent waits for the user (a touch of the
    /// YubiKey), or take it away again.
    Notice(Option<String>),
    /// Tell the user something. With `actions`, the message has a button
    /// for each besides the one that closes it.
    Message { title: String, detail: String, actions: Vec<Action> },
    /// Put text on the clipboard.
    Clipboard(String),
}

/// Something a message offers to do: the text of a message's dialog cannot
/// be selected, so a command in it gets a button that copies it.
#[derive(Clone, Debug, PartialEq)]
pub struct Action {
    pub label: String,
    pub does: Does,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Does {
    /// Put this text on the clipboard.
    Copy(String),
    /// Open this address in the browser.
    Open(String),
}

/// Where the guides of the repository's `docs` folder are read.
const GUIDES: &str = "https://github.com/caffeineaddiction/rosh/blob/master/docs/";

/// The button of a message that opens a guide: `page` is a file of `docs`,
/// with the section after a `#` if one is meant.
pub fn guide(page: &str) -> Action {
    Action { label: "Open Guide".into(), does: Does::Open(format!("{GUIDES}{page}")) }
}

/// What a source says when it has no key, and what can be done about it.
pub struct Advice {
    pub detail: String,
    pub actions: Vec<Action>,
}

/// The agent's way to the user.
#[derive(Clone)]
pub struct Ui(flume::Sender<Request>);

impl Ui {
    /// Asks for a secret and waits for it.
    pub fn secret(&self, title: &str, detail: &str) -> Option<Secret> {
        let (reply, answer) = flume::bounded(1);
        self.0.send(Request::Secret { title: title.into(), detail: detail.into(), reply }).ok()?;
        answer.recv().ok().flatten().filter(|secret| !secret.is_empty())
    }

    pub fn notice(&self, text: Option<&str>) {
        let _ = self.0.send(Request::Notice(text.map(str::to_string)));
    }

    pub fn message(&self, title: &str, detail: &str) {
        self.offer(title, detail, Vec::new());
    }

    /// A message with buttons.
    pub fn offer(&self, title: &str, detail: &str, actions: Vec<Action>) {
        let _ = self.0.send(Request::Message { title: title.into(), detail: detail.into(), actions });
    }

    fn clipboard(&self, text: String) {
        let _ = self.0.send(Request::Clipboard(text));
    }
}

/// One public key as the agent lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Identity {
    /// The key in the form of the ssh protocol.
    pub blob: Vec<u8>,
    pub comment: String,
}

impl Identity {
    /// The line for `authorized_keys`.
    pub fn line(&self) -> Option<String> {
        let mut key = PublicKey::from_bytes(&self.blob).ok()?;
        key.set_comment(self.comment.as_str());
        key.to_openssh().ok()
    }
}

/// A place keys come from.
pub trait Source: Send {
    /// The keys there are now.
    fn identities(&mut self) -> Vec<Identity>;
    /// Signs `data` with the key `blob`: the signature in the form of the
    /// ssh protocol. `None` if the key is not this source's.
    fn sign(&mut self, blob: &[u8], data: &[u8], flags: u32, ui: &Ui) -> Option<Result<Vec<u8>, String>>;
    /// Opens the keys now instead of at their first use, and returns how
    /// many are ready to sign without a passphrase or PIN.
    fn unlock(&mut self, _ui: &Ui) -> usize {
        self.identities().len()
    }
    /// Forgets everything secret.
    fn lock(&mut self) {}
    /// Why this source has no key although the user asked for it.
    fn missing(&mut self) -> Option<Advice> {
        None
    }
    /// Stores the keys' passphrases for the next time (macOS only), and
    /// returns how many were stored.
    fn remember(&mut self, _ui: &Ui) -> Result<usize, String> {
        Ok(0)
    }
}

/// The running agent.
pub struct Agent {
    /// What `SSH_AUTH_SOCK` is for the tabs.
    pub socket: String,
    sources: Arc<Vec<Mutex<Box<dyn Source>>>>,
    ui: Ui,
    /// Whether the agent answers with its keys. Switched off, it has none.
    on: Arc<AtomicBool>,
    /// Whether the YubiKey is one of the sources.
    yubikey: Arc<AtomicBool>,
    /// The directory of the socket, which goes when rosh does.
    #[cfg(unix)]
    dir: PathBuf,
}

/// What the settings say about the agent.
pub struct Options {
    pub keys: Vec<String>,
    pub yubikey: bool,
}

impl Agent {
    /// Starts the agent. The second value is what to tell the user: keys
    /// that cannot be used and why.
    pub fn start(options: Options) -> Result<(Self, flume::Receiver<Request>, Vec<String>), String> {
        let (requests, for_window) = flume::unbounded();
        let ui = Ui(requests);
        let (files, problems) = Files::load(&options.keys);
        let on = Arc::new(AtomicBool::new(true));
        let yubikey = Arc::new(AtomicBool::new(options.yubikey));
        #[allow(unused_mut)]
        let mut sources: Vec<Mutex<Box<dyn Source>>> = vec![Mutex::new(Box::new(files))];
        #[cfg(feature = "yubikey")]
        sources.push(Mutex::new(Box::new(Switched { on: yubikey.clone(), source: crate::piv::Piv::default() })));
        #[cfg(target_os = "macos")]
        sources.push(Mutex::new(Box::new(crate::enclave::Enclave::default())));
        let sources = Arc::new(sources);

        #[allow(unused_mut)]
        let mut problems = problems;
        #[cfg(not(feature = "yubikey"))]
        if options.yubikey {
            problems.push("agent_yubikey: this rosh was built without YubiKey support".into());
        }

        #[cfg(unix)]
        {
            let (dir, path) = unix::socket_path()?;
            let listener = unix::listen(&dir, &path)?;
            let (for_thread, ui_for_thread, on_for_thread) = (sources.clone(), ui.clone(), on.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let (sources, ui, on) = (for_thread.clone(), ui_for_thread.clone(), on_for_thread.clone());
                    std::thread::spawn(move || serve(stream, &sources, &ui, &on));
                }
            });
            let socket = path.to_string_lossy().into_owned();
            Ok((Self { socket, sources, ui, on, yubikey, dir }, for_window, problems))
        }
        #[cfg(windows)]
        {
            let socket = format!(r"\\.\pipe\rosh-agent-{}", std::process::id());
            let first = pipe::create(&socket, true)?;
            let (name, for_thread, ui_for_thread) = (socket.clone(), sources.clone(), ui.clone());
            let on_for_thread = on.clone();
            std::thread::spawn(move || {
                let mut next = Some(first);
                while let Some(instance) = next.take() {
                    let Ok(stream) = pipe::connect(instance) else { break };
                    // The next client's instance exists before this one is served.
                    next = pipe::create(&name, false).ok();
                    let (sources, ui, on) = (for_thread.clone(), ui_for_thread.clone(), on_for_thread.clone());
                    std::thread::spawn(move || serve(stream, &sources, &ui, &on));
                }
            });
            Ok((Self { socket, sources, ui, on, yubikey }, for_window, problems))
        }
    }

    /// Switches the agent on or off. Off, it stays where it is, for the
    /// tabs that know its socket, but has no keys and forgets what it had
    /// opened.
    pub fn set_on(&self, on: bool) {
        self.on.store(on, Ordering::Relaxed);
        if !on {
            self.lock();
        }
    }

    /// Whether the key of a YubiKey is among the agent's.
    pub fn set_yubikey(&self, yubikey: bool) {
        self.yubikey.store(yubikey, Ordering::Relaxed);
        if !yubikey {
            return;
        }
        // Say now if there is nothing to use, not at the first ssh.
        let (sources, ui) = (self.sources.clone(), self.ui.clone());
        std::thread::spawn(move || {
            if let Some(advice) = sources.iter().find_map(|source| source.lock().unwrap().missing()) {
                ui.offer("No key of a YubiKey", &advice.detail, advice.actions);
            }
        });
    }

    /// Opens every key now, and says how that went: without a word the
    /// user cannot tell an agent without keys from one that is ready.
    pub fn unlock(&self) {
        let (sources, ui) = (self.sources.clone(), self.ui.clone());
        std::thread::spawn(move || {
            let keys: usize = sources.iter().map(|source| source.lock().unwrap().identities().len()).sum();
            if keys == 0 {
                return ui.message("The agent has no keys", NO_KEYS);
            }
            let open: usize = sources.iter().map(|source| source.lock().unwrap().unlock(&ui)).sum();
            ui.notice(Some(&format!("{open} of {keys} key(s) ready")));
        });
    }

    /// Forgets every opened key, passphrase and PIN. A source that is in
    /// the middle of a signature is left alone.
    pub fn lock(&self) {
        for source in self.sources.iter() {
            if let Ok(mut source) = source.try_lock() {
                source.lock();
            }
        }
    }

    /// Puts the public keys on the clipboard, a line each.
    pub fn copy_public_keys(&self) {
        let (sources, ui) = (self.sources.clone(), self.ui.clone());
        std::thread::spawn(move || {
            let identities = sources.iter().flat_map(|source| source.lock().unwrap().identities());
            let lines: Vec<String> = identities.filter_map(|identity| identity.line()).collect();
            if lines.is_empty() {
                ui.message("The agent has no keys", NO_KEYS);
            } else {
                ui.clipboard(lines.join("\n") + "\n");
            }
        });
    }

    /// Stores the passphrases of the key files (macOS only).
    pub fn remember_passphrases(&self) {
        let (sources, ui) = (self.sources.clone(), self.ui.clone());
        std::thread::spawn(move || {
            let mut stored = 0;
            for source in sources.iter() {
                match source.lock().unwrap().remember(&ui) {
                    Ok(count) => stored += count,
                    Err(err) => return ui.message("Cannot store the passphrase", &err),
                }
            }
            let detail = match stored {
                0 => "No key file has a passphrase.".to_string(),
                count => format!("Stored for {count} key file(s). Touch ID or your password opens them from now on."),
            };
            ui.message("Passphrases", &detail);
        });
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        #[cfg(unix)]
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Answers the requests of one client until it goes away.
fn serve(mut stream: impl Read + Write, sources: &[Mutex<Box<dyn Source>>], ui: &Ui, on: &AtomicBool) {
    loop {
        let mut length = [0u8; 4];
        if stream.read_exact(&mut length).is_err() {
            return;
        }
        let length = u32::from_be_bytes(length) as usize;
        if length == 0 || length > LONGEST_MESSAGE {
            return;
        }
        let mut message = vec![0u8; length];
        if stream.read_exact(&mut message).is_err() {
            return;
        }
        // Switched off, the agent is one without keys.
        let sources = if on.load(Ordering::Relaxed) { sources } else { &[] };
        let answer = answer(&message, sources, ui);
        let mut framed = (answer.len() as u32).to_be_bytes().to_vec();
        framed.extend_from_slice(&answer);
        if stream.write_all(&framed).and_then(|()| stream.flush()).is_err() {
            return;
        }
    }
}

/// A source that can be switched off: then it has no keys.
#[cfg(feature = "yubikey")]
struct Switched<S> {
    on: Arc<AtomicBool>,
    source: S,
}

#[cfg(feature = "yubikey")]
impl<S: Source> Source for Switched<S> {
    fn identities(&mut self) -> Vec<Identity> {
        if self.on.load(Ordering::Relaxed) { self.source.identities() } else { Vec::new() }
    }
    fn sign(&mut self, blob: &[u8], data: &[u8], flags: u32, ui: &Ui) -> Option<Result<Vec<u8>, String>> {
        if self.on.load(Ordering::Relaxed) { self.source.sign(blob, data, flags, ui) } else { None }
    }
    fn unlock(&mut self, ui: &Ui) -> usize {
        if self.on.load(Ordering::Relaxed) { self.source.unlock(ui) } else { 0 }
    }
    fn lock(&mut self) {
        self.source.lock()
    }
    fn missing(&mut self) -> Option<Advice> {
        if self.on.load(Ordering::Relaxed) { self.source.missing() } else { None }
    }
}

/// The answer to one request.
fn answer(message: &[u8], sources: &[Mutex<Box<dyn Source>>], ui: &Ui) -> Vec<u8> {
    match message[0] {
        REQUEST_IDENTITIES => {
            let identities: Vec<Identity> =
                sources.iter().flat_map(|source| source.lock().unwrap().identities()).collect();
            let mut out = vec![IDENTITIES_ANSWER];
            out.extend_from_slice(&(identities.len() as u32).to_be_bytes());
            for identity in identities {
                put_string(&mut out, &identity.blob);
                put_string(&mut out, identity.comment.as_bytes());
            }
            out
        }
        SIGN_REQUEST => {
            let mut rest = &message[1..];
            let request = (|| {
                let blob = take_string(&mut rest)?;
                let data = take_string(&mut rest)?;
                let flags = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?);
                Some((blob, data, flags))
            })();
            let Some((blob, data, flags)) = request else {
                return vec![FAILURE];
            };
            for source in sources {
                match source.lock().unwrap().sign(blob, data, flags, ui) {
                    Some(Ok(signature)) => {
                        let mut out = vec![SIGN_RESPONSE];
                        put_string(&mut out, &signature);
                        return out;
                    }
                    Some(Err(err)) => {
                        // Declined by the user: they know. Anything else they
                        // would look for in vain in what ssh says.
                        if !err.is_empty() {
                            ui.message("The agent could not sign", &err);
                        }
                        return vec![FAILURE];
                    }
                    None => {}
                }
            }
            vec![FAILURE]
        }
        _ => vec![FAILURE],
    }
}

/// Appends `bytes` as a string of the ssh protocol: the length, then the bytes.
pub fn put_string(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

/// Appends a number, given as big-endian bytes, as an `mpint`.
pub fn put_mpint(out: &mut Vec<u8>, number: &[u8]) {
    let start = number.iter().position(|byte| *byte != 0).unwrap_or(number.len());
    let number = &number[start..];
    let pad = number.first().is_some_and(|byte| byte & 0x80 != 0);
    out.extend_from_slice(&((number.len() + usize::from(pad)) as u32).to_be_bytes());
    if pad {
        out.push(0);
    }
    out.extend_from_slice(number);
}

fn take_string<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
    let length = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
    let bytes = rest.get(4..4usize.checked_add(length)?)?;
    *rest = &rest[4 + length..];
    Some(bytes)
}

/// One element of DER: its tag and its content. `rest` moves past it.
pub fn take_der<'a>(rest: &mut &'a [u8]) -> Option<(u8, &'a [u8])> {
    let (tag, first) = (*rest.first()?, *rest.get(1)?);
    let (length, header): (usize, usize) = match first {
        short if short < 0x80 => (short as usize, 2),
        0x81 => (*rest.get(2)? as usize, 3),
        0x82 => (u16::from_be_bytes([*rest.get(2)?, *rest.get(3)?]) as usize, 4),
        _ => return None,
    };
    let content = rest.get(header..header.checked_add(length)?)?;
    *rest = &rest[header + length..];
    Some((tag, content))
}

/// The two numbers of a DER sequence: `r` and `s` of an ECDSA signature,
/// or the modulus and the exponent of an RSA public key.
pub fn der_pair(der: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut rest = der;
    let (0x30, mut inner) = take_der(&mut rest)? else { return None };
    let (0x02, first) = take_der(&mut inner)? else { return None };
    let (0x02, second) = take_der(&mut inner)? else { return None };
    Some((first, second))
}

/// The key of an ECDSA public point in the form of the ssh protocol.
/// `curve` is `nistp256` or `nistp384`.
pub fn ecdsa_blob(curve: &str, point: &[u8]) -> Vec<u8> {
    let mut blob = Vec::new();
    put_string(&mut blob, format!("ecdsa-sha2-{curve}").as_bytes());
    put_string(&mut blob, curve.as_bytes());
    put_string(&mut blob, point);
    blob
}

/// An ECDSA signature in DER, as hardware gives it, in the form of the ssh
/// protocol.
pub fn ecdsa_signature(curve: &str, der: &[u8]) -> Result<Vec<u8>, String> {
    let (r, s) = der_pair(der).ok_or("the key gave a signature that cannot be read")?;
    let mut numbers = Vec::new();
    put_mpint(&mut numbers, r);
    put_mpint(&mut numbers, s);
    let mut signature = Vec::new();
    put_string(&mut signature, format!("ecdsa-sha2-{curve}").as_bytes());
    put_string(&mut signature, &numbers);
    Ok(signature)
}

/// `~/x` with the home directory in it.
fn expand(path: &str) -> PathBuf {
    match path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        Some(rest) => crate::home_dir().map(PathBuf::from).unwrap_or_default().join(rest),
        None => PathBuf::from(path),
    }
}

/// A key file of `agent_keys`.
struct FileKey {
    path: PathBuf,
    /// As it is in the file: perhaps encrypted. Its public half is readable
    /// either way.
    stored: PrivateKey,
    /// The key once it has been opened.
    open: Option<PrivateKey>,
    /// When the file was last changed, as far as it was known when the
    /// key was read.
    modified: Option<std::time::SystemTime>,
}

impl FileKey {
    fn identity(&self) -> Identity {
        let public = self.stored.public_key();
        let comment = public.comment().as_str_lossy().to_string();
        let comment = if comment.is_empty() { self.path.display().to_string() } else { comment };
        Identity { blob: public.to_bytes().unwrap_or_default(), comment }
    }

    /// What names the stored passphrase of this key.
    #[cfg(target_os = "macos")]
    fn fingerprint(&self) -> String {
        self.stored.fingerprint(HashAlg::Sha256).to_string()
    }

    /// Opens the key if it is not open: with the stored passphrase if
    /// there is one, else by asking. The passphrase the user typed is
    /// returned, for `remember`. An empty error means the user declined.
    fn open(&mut self, ui: &Ui) -> Result<Option<Secret>, String> {
        if self.open.is_some() {
            return Ok(None);
        }
        if !self.stored.is_encrypted() {
            self.open = Some(self.stored.clone());
            return Ok(None);
        }
        #[cfg(target_os = "macos")]
        if let Some(passphrase) = crate::enclave::stored_passphrase(&self.fingerprint())
            && let Ok(key) = self.stored.decrypt(passphrase.as_bytes())
        {
            self.open = Some(key);
            return Ok(None);
        }
        let title = format!("Passphrase for {}", self.path.display());
        let mut detail = "ssh asks for a signature with this key.".to_string();
        for _ in 0..TRIES {
            let passphrase = ui.secret(&title, &detail).ok_or_else(String::new)?;
            if let Ok(key) = self.stored.decrypt(passphrase.as_bytes()) {
                self.open = Some(key);
                return Ok(Some(passphrase));
            }
            detail = "That was not the passphrase. Try again.".to_string();
        }
        Err(format!("{}: the passphrase was wrong {TRIES} times", self.path.display()))
    }

    fn sign(&mut self, data: &[u8], flags: u32, ui: &Ui) -> Result<Vec<u8>, String> {
        use signature::Signer;
        self.open(ui)?;
        let key = self.open.as_ref().expect("opened above").key_data();
        let signature = match key.rsa() {
            Some(rsa) => {
                let hash = match flags {
                    flags if flags & RSA_SHA2_512 != 0 => HashAlg::Sha512,
                    flags if flags & RSA_SHA2_256 != 0 => HashAlg::Sha256,
                    _ => return Err("the server wants an ssh-rsa (SHA-1) signature, which rosh does not make".into()),
                };
                (rsa, Some(hash)).try_sign(data)
            }
            None => key.try_sign(data),
        };
        let signature = signature.map_err(|err| format!("{}: {err}", self.path.display()))?;
        let mut blob = Vec::new();
        signature.encode(&mut blob).map_err(|err| err.to_string())?;
        Ok(blob)
    }
}

/// The key files: those of `agent_keys`, or all there are in `~/.ssh`.
pub struct Files {
    keys: Vec<FileKey>,
    /// The directory to look for keys in, when `agent_keys` names none.
    /// It is looked through again at every request, so that a key made
    /// while rosh runs is there at once.
    directory: Option<PathBuf>,
}

impl Files {
    /// Reads the files. Nothing is asked: the public half of an encrypted
    /// key is in the clear. The second value names the files of
    /// `agent_keys` that cannot be used.
    fn load(paths: &[String]) -> (Self, Vec<String>) {
        if paths.is_empty() {
            let mut files = Self { keys: Vec::new(), directory: Some(expand("~/.ssh")) };
            files.look();
            return (files, Vec::new());
        }
        let (mut keys, mut problems) = (Vec::new(), Vec::new());
        for path in paths.iter().map(|path| expand(path)) {
            match read_key(&path) {
                Ok(stored) => keys.push(FileKey { path, stored, open: None, modified: None }),
                Err(err) => problems.push(format!("{}: {err}", path.display())),
            }
        }
        (Self { keys, directory: None }, problems)
    }

    /// Looks through the directory for private keys. A key that is known
    /// and whose file has not changed stays as it is, opened or not. What
    /// is no key (`config`, `known_hosts`, the public halves) is passed
    /// over without a word.
    fn look(&mut self) {
        let Some(directory) = &self.directory else {
            return;
        };
        let mut files: Vec<(PathBuf, Option<std::time::SystemTime>)> = std::fs::read_dir(directory)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let (path, meta) = (entry.path(), entry.metadata().ok()?);
                let public = path.extension().is_some_and(|extension| extension == "pub");
                (meta.is_file() && !public && meta.len() <= LARGEST_KEY_FILE).then(|| (path, meta.modified().ok()))
            })
            .collect();
        files.sort();
        let mut known = std::mem::take(&mut self.keys);
        for (path, modified) in files {
            let key = match known.iter().position(|key| key.path == path && key.modified == modified) {
                Some(index) => known.swap_remove(index),
                None => match read_key(&path) {
                    Ok(stored) => FileKey { path, stored, open: None, modified },
                    Err(_) => continue,
                },
            };
            // The same key in two files is one key.
            if !self.keys.iter().any(|other| other.stored.public_key().key_data() == key.stored.public_key().key_data()) {
                self.keys.push(key);
            }
        }
    }
}

fn read_key(path: &Path) -> Result<PrivateKey, String> {
    let text = std::fs::read_to_string(path).map_err(|err| err.to_string())?;
    let text = Zeroizing::new(text);
    if !text.contains("BEGIN OPENSSH PRIVATE KEY") {
        return Err("not a private key in the OpenSSH format (ssh-keygen -p -f FILE rewrites an old one)".into());
    }
    let key = PrivateKey::from_openssh(text.as_bytes()).map_err(|err| err.to_string())?;
    let algorithm = key.algorithm();
    if algorithm.as_str().starts_with("sk-") {
        return Err(fido::UNSUPPORTED.into());
    }
    Ok(key)
}

impl Source for Files {
    fn identities(&mut self) -> Vec<Identity> {
        self.look();
        self.keys.iter().map(FileKey::identity).collect()
    }

    fn sign(&mut self, blob: &[u8], data: &[u8], flags: u32, ui: &Ui) -> Option<Result<Vec<u8>, String>> {
        self.look();
        let key = self.keys.iter_mut().find(|key| key.identity().blob == blob)?;
        Some(key.sign(data, flags, ui))
    }

    fn unlock(&mut self, ui: &Ui) -> usize {
        self.look();
        for key in &mut self.keys {
            match key.open(ui) {
                Ok(_) => {}
                // Declined: do not ask for the others either.
                Err(err) if err.is_empty() => break,
                Err(err) => ui.message("The key was not opened", &err),
            }
        }
        self.keys.iter().filter(|key| key.open.is_some()).count()
    }

    fn lock(&mut self) {
        for key in &mut self.keys {
            key.open = None;
        }
    }

    #[cfg(target_os = "macos")]
    fn remember(&mut self, ui: &Ui) -> Result<usize, String> {
        let mut stored = 0;
        self.look();
        for key in self.keys.iter_mut().filter(|key| key.stored.is_encrypted()) {
            // The passphrase is needed itself, not the open key: ask even
            // when the key is open.
            key.open = None;
            crate::enclave::forget_passphrase(&key.fingerprint());
            match key.open(ui) {
                Ok(Some(passphrase)) => {
                    crate::enclave::store_passphrase(&key.fingerprint(), &passphrase)?;
                    stored += 1;
                }
                Ok(None) => {}
                Err(err) if err.is_empty() => break,
                Err(err) => return Err(err),
            }
        }
        Ok(stored)
    }
}

/// Keys of FIDO2 authenticators (`sk-ssh-ed25519@openssh.com` and
/// `sk-ecdsa-sha2-nistp256@openssh.com`). They are recognised and refused:
/// signing with one means talking CTAP2 to the authenticator, which rosh
/// does not do yet. That would be a `Source` here, next to `Files`.
mod fido {
    pub const UNSUPPORTED: &str = "a FIDO2 key (sk-...), which rosh's agent does not support yet";
}

#[cfg(unix)]
mod unix {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    use std::os::unix::net::UnixListener;
    use std::path::{Path, PathBuf};

    /// A directory for this rosh alone, and the socket in it. The runtime
    /// directory is the user's own; so is the temporary one of macOS.
    pub fn socket_path() -> Result<(PathBuf, PathBuf), String> {
        let base = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let dir = base.join(format!("rosh-agent-{}", std::process::id()));
        let socket = dir.join("agent.sock");
        Ok((dir, socket))
    }

    /// Listens on `socket` in the new directory `dir`, which only the user
    /// can enter.
    pub fn listen(dir: &Path, socket: &Path) -> Result<UnixListener, String> {
        let say = |err: std::io::Error| format!("{}: {err}", dir.display());
        // Left by a rosh that had this process id before and was killed.
        if let Ok(meta) = std::fs::symlink_metadata(dir) {
            let mine = std::fs::metadata("/proc/self").map(|me| me.uid() == meta.uid()).unwrap_or(true);
            if !meta.is_dir() || !mine {
                return Err(format!("{}: is in the way and not ours", dir.display()));
            }
            std::fs::remove_dir_all(dir).map_err(say)?;
        }
        // Created, never reused: a directory somebody else made first
        // makes this fail.
        std::fs::DirBuilder::new().mode(0o700).create(dir).map_err(say)?;
        let listener = UnixListener::bind(socket).map_err(say)?;
        std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600)).map_err(say)?;
        Ok(listener)
    }
}

/// The named pipe that is the agent's socket on Windows, as OpenSSH for
/// Windows expects it.
#[cfg(windows)]
mod pipe {
    use std::fs::File;
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{ERROR_PIPE_CONNECTED, GetLastError, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
        PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };

    /// One more instance of the pipe, for one client. The first must be the
    /// first of that name: nobody else may have made the pipe before us.
    /// With no security attributes given, only the user (and the system and
    /// administrators) can open it for writing, and so talk to the agent.
    pub fn create(name: &str, first: bool) -> Result<OwnedHandle, String> {
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let open_mode = PIPE_ACCESS_DUPLEX | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
        let pipe_mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
        // SAFETY: `wide` is a string that ends in 0 and lives through the call.
        let handle = unsafe {
            CreateNamedPipeW(wide.as_ptr(), open_mode, pipe_mode, PIPE_UNLIMITED_INSTANCES, 8192, 8192, 0, std::ptr::null())
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(format!("{name}: {}", std::io::Error::last_os_error()));
        }
        // SAFETY: the handle is new and nobody else's.
        Ok(unsafe { OwnedHandle::from_raw_handle(handle as _) })
    }

    /// Waits for a client on this instance.
    pub fn connect(instance: OwnedHandle) -> std::io::Result<File> {
        use std::os::windows::io::AsRawHandle;
        // SAFETY: the handle is a pipe of ours, opened without overlapped I/O.
        let connected = unsafe { ConnectNamedPipe(instance.as_raw_handle() as _, std::ptr::null_mut()) };
        // A client that was quicker than this call is connected as well.
        if connected == 0 && unsafe { GetLastError() } != ERROR_PIPE_CONNECTED {
            return Err(std::io::Error::last_os_error());
        }
        Ok(File::from(instance))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A source with one key, which signs with the data turned around.
    struct Fake;
    impl Source for Fake {
        fn identities(&mut self) -> Vec<Identity> {
            vec![Identity { blob: b"key".to_vec(), comment: "fake".into() }]
        }
        fn sign(&mut self, blob: &[u8], data: &[u8], _flags: u32, _ui: &Ui) -> Option<Result<Vec<u8>, String>> {
            (blob == b"key").then(|| Ok(data.iter().rev().copied().collect()))
        }
    }

    fn ask(message: &[u8]) -> Vec<u8> {
        let sources: Vec<Mutex<Box<dyn Source>>> = vec![Mutex::new(Box::new(Fake))];
        let (requests, _kept) = flume::unbounded();
        answer(message, &sources, &Ui(requests))
    }

    #[test]
    fn the_keys_are_listed() {
        let answer = ask(&[REQUEST_IDENTITIES]);
        assert_eq!(answer, b"\x0c\0\0\0\x01\0\0\0\x03key\0\0\0\x04fake");
    }

    #[test]
    fn a_known_key_signs_and_an_unknown_one_fails() {
        let mut request = vec![SIGN_REQUEST];
        put_string(&mut request, b"key");
        put_string(&mut request, b"abc");
        request.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(ask(&request), b"\x0e\0\0\0\x03cba");

        let mut request = vec![SIGN_REQUEST];
        put_string(&mut request, b"other");
        put_string(&mut request, b"abc");
        request.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(ask(&request), [FAILURE]);
    }

    #[cfg(unix)]
    #[test]
    fn switched_off_the_agent_has_no_keys() {
        use std::os::unix::net::UnixStream;
        let (mut client, server) = UnixStream::pair().unwrap();
        let on = Arc::new(AtomicBool::new(false));
        let on_for_thread = on.clone();
        std::thread::spawn(move || {
            let sources: Vec<Mutex<Box<dyn Source>>> = vec![Mutex::new(Box::new(Fake))];
            let (requests, _kept) = flume::unbounded();
            serve(server, &sources, &Ui(requests), &on_for_thread);
        });
        let mut list = |client: &mut UnixStream| {
            client.write_all(&[0, 0, 0, 1, REQUEST_IDENTITIES]).unwrap();
            let mut answer = [0u8; 9];
            client.read_exact(&mut answer).unwrap();
            // The length, the kind of answer, and the number of keys.
            answer[8]
        };
        assert_eq!(list(&mut client), 0);
        on.store(true, Ordering::Relaxed);
        assert_eq!(list(&mut client), 1);
    }

    #[test]
    fn what_is_not_understood_fails() {
        // Adding a key, an extension, and requests that are cut short.
        assert_eq!(ask(&[17, 1, 2, 3]), [FAILURE]);
        assert_eq!(ask(&[27]), [FAILURE]);
        assert_eq!(ask(&[SIGN_REQUEST, 0, 0, 0, 9, 1]), [FAILURE]);
        assert_eq!(ask(&[SIGN_REQUEST, 0xff, 0xff, 0xff, 0xff]), [FAILURE]);
    }

    #[test]
    fn numbers_are_written_as_mpints() {
        let mpint = |number: &[u8]| {
            let mut out = Vec::new();
            put_mpint(&mut out, number);
            out
        };
        assert_eq!(mpint(&[0, 0, 0x7f]), [0, 0, 0, 1, 0x7f]);
        assert_eq!(mpint(&[0x80, 1]), [0, 0, 0, 3, 0, 0x80, 1]);
        assert_eq!(mpint(&[0, 0]), [0, 0, 0, 0]);
    }

    #[test]
    fn a_der_signature_becomes_an_ssh_one() {
        // r = 0x00ff (padded in DER), s = 0x01.
        let der = [0x30, 0x07, 0x02, 0x02, 0x00, 0xff, 0x02, 0x01, 0x01];
        let signature = ecdsa_signature("nistp256", &der).unwrap();
        let mut expected = Vec::new();
        put_string(&mut expected, b"ecdsa-sha2-nistp256");
        put_string(&mut expected, &[0, 0, 0, 2, 0, 0xff, 0, 0, 0, 1, 1]);
        assert_eq!(signature, expected);
        assert!(ecdsa_signature("nistp256", &[0x30, 0x02, 0x02, 0x05]).is_err());
        // A long length, as P-384 and RSA have.
        let mut long = vec![0x30, 0x81, 0x86, 0x02, 0x81, 0x80];
        long.extend_from_slice(&[1; 128]);
        long.extend_from_slice(&[0x02, 0x01, 0x03]);
        assert_eq!(der_pair(&long), Some((&[1u8; 128][..], &[3u8][..])));
    }

    #[test]
    fn a_key_file_signs_what_ssh_verifies() {
        use signature::Verifier;
        let dir = std::env::temp_dir().join(format!("rosh-agent-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (requests, asked) = flume::unbounded();
        let ui = Ui(requests);
        // The window: answers every question with the passphrase.
        std::thread::spawn(move || {
            while let Ok(request) = asked.recv() {
                if let Request::Secret { reply, .. } = request {
                    let _ = reply.send(Some(Secret::new("open sesame".into())));
                }
            }
        });

        for (name, algorithm) in [
            ("ed25519", ssh_key::Algorithm::Ed25519),
            ("ecdsa", ssh_key::Algorithm::Ecdsa { curve: ssh_key::EcdsaCurve::NistP256 }),
        ] {
            let mut rng = ssh_key::rand_core::UnwrapErr(ssh_key::getrandom::SysRng);
            let key = PrivateKey::random(&mut rng, algorithm).unwrap();
            let encrypted = key.encrypt(&mut ssh_key::getrandom::SysRng, "open sesame").unwrap();
            let path = dir.join(name);
            std::fs::write(&path, encrypted.to_openssh(Default::default()).unwrap().as_bytes()).unwrap();

            let (mut files, problems) = Files::load(&[path.to_string_lossy().into_owned()]);
            assert!(problems.is_empty(), "{problems:?}");
            // The key is listed before anything was asked.
            let identity = files.identities().remove(0);
            assert_eq!(identity.blob, key.public_key().to_bytes().unwrap());
            assert!(files.keys[0].open.is_none());

            let blob = files.sign(&identity.blob, b"to be signed", 0, &ui).unwrap().unwrap();
            let signature = ssh_key::Signature::try_from(&blob[..]).unwrap();
            key.public_key().key_data().verify(b"to be signed", &signature).unwrap();

            files.lock();
            assert!(files.keys[0].open.is_none());
        }

        // Without a list, every key of the directory is the agent's: the
        // two above, but not their copies, public halves or other files.
        std::fs::write(dir.join("ed25519.pub"), "ssh-ed25519 AAAA").unwrap();
        std::fs::write(dir.join("config"), "Host *\n").unwrap();
        std::fs::copy(dir.join("ed25519"), dir.join("copy")).unwrap();
        let mut files = Files { keys: Vec::new(), directory: Some(dir.clone()) };
        let names = |files: &mut Files| -> Vec<String> {
            files.identities();
            files.keys.iter().map(|key| key.path.file_name().unwrap().to_string_lossy().into_owned()).collect()
        };
        assert_eq!(names(&mut files), ["copy", "ecdsa"]);
        // An opened key stays open while its file is as it was, and a key
        // that is made later is found.
        files.unlock(&ui);
        assert!(files.keys.iter().all(|key| key.open.is_some()));
        let later = PrivateKey::random(&mut ssh_key::rand_core::UnwrapErr(ssh_key::getrandom::SysRng), ssh_key::Algorithm::Ed25519).unwrap();
        std::fs::write(dir.join("later"), later.to_openssh(Default::default()).unwrap().as_bytes()).unwrap();
        assert_eq!(names(&mut files), ["copy", "ecdsa", "later"]);
        assert!(files.keys[0].open.is_some() && files.keys[2].open.is_none());
        std::fs::remove_file(dir.join("ecdsa")).unwrap();
        assert_eq!(names(&mut files), ["copy", "later"]);
        let (_, problems) = Files::load(&[dir.join("missing").to_string_lossy().into_owned()]);
        assert_eq!(problems.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
