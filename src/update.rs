//! Gets a newer Siphon from GitHub, only when asked to. Nothing in here runs by itself unless he turned that on.
//!
//! A release carries `update.json` (version, size, SHA-256 of `siphon.exe`) and `update.sig`, made with a key that is
//! not on GitHub. Without a good signature nothing is downloaded, so whoever gets into the account still can not
//! put a program on other people's PCs.
use crate::policy;
use serde::{Deserialize, Serialize};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Security::Cryptography::*;
use windows::core::{HSTRING, PCWSTR, w};

pub const HOME: &str = "https://github.com/Kanorin-chan/siphon-audio-mixer";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The public half of the key, X and Y. Changing it locks everybody out of updates who has an older version.
const KEY: [u8; 64] = [
    56, 227, 184, 159, 51, 18, 114, 27, 140, 223, 204, 19, 18, 213, 51, 18,
    158, 249, 138, 210, 241, 20, 251, 149, 26, 29, 191, 1, 74, 195, 36, 172,
    200, 191, 168, 215, 211, 173, 246, 60, 248, 32, 236, 228, 132, 156, 227, 32,
    124, 166, 184, 192, 84, 194, 86, 206, 0, 166, 187, 101, 135, 126, 144, 186,
];
/// No release is ever this big.
const MOST: u64 = 300_000_000;

/// Why it did not work, for him to read.
type Res<T> = Result<T, String>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct News {
    pub version: String,
    size: u64,
    sha256: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Step {
    #[default]
    Idle,
    Looking,
    Newest,
    Found(News),
    /// 0 to 1.
    Loading(f32),
    /// The new one is in place. Time to quit, the helper starts it.
    Swapped,
    Failed(String),
}

pub type Progress = Arc<Mutex<Step>>;

fn home() -> String {
    // So the whole way can be tried without publishing anything.
    #[cfg(debug_assertions)]
    if let Ok(h) = std::env::var("SIPHON_UPDATES") {
        return h;
    }
    HOME.into()
}

/// Three plain numbers and nothing else, because it ends up in an address.
pub fn numbers(v: &str) -> Option<[u32; 3]> {
    let n: Vec<u32> = v.split('.').map(|p| p.parse().ok().filter(|_| p.bytes().all(|b| b.is_ascii_digit()))).collect::<Option<_>>()?;
    n.try_into().ok()
}

// ---------------------------------------------------------------- signature

fn hash(data: &[u8]) -> [u8; 32] {
    let mut out = [0; 32];
    let _ = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out) };
    out
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim().as_bytes();
    (s.len() % 2 == 0).then(|| s.chunks(2).map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok()).collect())?
}

fn signed_by(key: &[u8; 64], data: &[u8], sig: &[u8]) -> bool {
    let mut blob = Vec::with_capacity(72);
    blob.extend(BCRYPT_ECDSA_PUBLIC_P256_MAGIC.to_le_bytes());
    blob.extend(32u32.to_le_bytes());
    blob.extend(key);
    let mut k = BCRYPT_KEY_HANDLE::default();
    unsafe {
        if BCryptImportKeyPair(BCRYPT_ECDSA_P256_ALG_HANDLE, None, BCRYPT_ECCPUBLIC_BLOB, &mut k, &blob, 0).is_err() {
            return false;
        }
        let good = BCryptVerifySignature(k, None, &hash(data), sig, BCRYPT_FLAGS(0)).is_ok();
        let _ = BCryptDestroyKey(k);
        good
    }
}

/// What a release says about itself, if it is really ours and newer than `have`.
fn read_news(key: &[u8; 64], json: &[u8], sig: &str, have: &str) -> Res<Option<News>> {
    if !unhex(sig).is_some_and(|s| signed_by(key, json, &s)) {
        return Err("The update is not signed by Siphon. Nothing was downloaded.".into());
    }
    let n: News = serde_json::from_slice(json).map_err(|_| "The update can't be read.")?;
    let (new, have) = (numbers(&n.version).ok_or("The update can't be read.")?, numbers(have).ok_or("This version has no number.")?);
    if n.size == 0 || n.size > MOST {
        return Err("The update can't be read.".into());
    }
    // Never back to an older one, or an old hole could be offered again.
    Ok((new > have).then_some(n))
}

// ---------------------------------------------------------------- download

struct Handle(*mut c_void);

impl Handle {
    fn new(h: *mut c_void) -> Res<Self> {
        if h.is_null() { Err("No internet connection.".into()) } else { Ok(Self(h)) }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// `None` when there is no such file. Never takes more than `most` bytes.
fn get(url: &str, most: u64, tell: &dyn Fn(u64)) -> Res<Option<Vec<u8>>> {
    let (rest, safe) = match url.strip_prefix("https://") {
        Some(r) => (r, true),
        None if cfg!(debug_assertions) => (url.trim_start_matches("http://"), false),
        None => return Err("Only https is allowed.".into()),
    };
    let (host, path) = rest.split_once('/').ok_or("Bad address.")?;
    let (host, port) = host.split_once(':').map_or((host, if safe { 443 } else { 80 }), |(h, p)| (h, p.parse().unwrap_or(0)));
    let offline = |_| "GitHub can't be reached.".to_string();
    unsafe {
        let s = Handle::new(WinHttpOpen(w!("Siphon"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0))?;
        let _ = WinHttpSetTimeouts(s.0, 8000, 8000, 15000, 15000);
        let c = Handle::new(WinHttpConnect(s.0, &HSTRING::from(host), port, 0))?;
        let flags = if safe { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let r = Handle::new(WinHttpOpenRequest(c.0, w!("GET"), &HSTRING::from(format!("/{path}")), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags))?;
        WinHttpSendRequest(r.0, None, None, 0, 0, 0).map_err(offline)?;
        WinHttpReceiveResponse(r.0, std::ptr::null_mut()).map_err(offline)?;
        let (mut status, mut len) = (0u32, 4u32);
        WinHttpQueryHeaders(r.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut status as *mut _ as *mut c_void), &mut len, std::ptr::null_mut()).map_err(offline)?;
        match status {
            200 => {}
            404 => return Ok(None),
            n => return Err(format!("GitHub answered with error {n}.")),
        }
        let (mut all, mut buf) = (Vec::new(), vec![0u8; 1 << 16]);
        loop {
            let mut n = 0;
            WinHttpReadData(r.0, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut n).map_err(|_| "The download broke off.")?;
            if n == 0 {
                return Ok(Some(all));
            }
            all.extend(&buf[..n as usize]);
            if all.len() as u64 > most {
                return Err("The download is bigger than it should be.".into());
            }
            tell(all.len() as u64);
        }
    }
}

fn look() -> Res<Option<News>> {
    let at = |f: &str| get(&format!("{}/releases/latest/download/{f}", home()), 10_000, &|_| ());
    let (Some(json), Some(sig)) = (at("update.json")?, at("update.sig")?) else { return Ok(None) };
    read_news(&KEY, &json, &String::from_utf8_lossy(&sig), VERSION)
}

// ---------------------------------------------------------------- swap

fn old_of(exe: &Path) -> PathBuf {
    exe.with_extension("old.exe")
}

/// A virus scanner can hold a file for a moment, so this does not give up at once.
pub fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    let start = Instant::now();
    loop {
        match std::fs::rename(from, to) {
            // 5 = no access, 32 = in use.
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32)) && start.elapsed() < Duration::from_secs(10) => std::thread::sleep(Duration::from_millis(250)),
            done => return done,
        }
    }
}

/// The new one under the name of the one that runs, which stays next to it. A running exe can be renamed.
pub fn swap(exe: &Path, new: &Path) -> Res<()> {
    let old = old_of(exe);
    let _ = std::fs::remove_file(&old);
    rename(exe, &old).map_err(|e| format!("Siphon's file can't be replaced: {e}"))?;
    rename(new, exe).map_err(|e| {
        let _ = rename(&old, exe);
        format!("Siphon's file can't be replaced: {e}")
    })
}

fn load(n: &News, tell: &dyn Fn(f32)) -> Res<()> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let url = format!("{}/releases/download/v{}/siphon.exe", home(), n.version);
    let data = get(&url, n.size, &|got| tell(got as f32 / n.size as f32))?.ok_or("The new version is not there yet. Try again later.")?;
    if data.len() as u64 != n.size || hex(&hash(&data)) != n.sha256 {
        return Err("The download is damaged. Nothing was changed.".into());
    }
    let new = exe.with_extension("new.exe");
    std::fs::write(&new, data).map_err(|e| format!("Can't save next to Siphon: {e}"))?;
    swap(&exe, &new)?;
    // The old one waits until we are gone, starts the new one, and comes back if that fails.
    let helper = std::process::Command::new(old_of(&exe)).args(["after-update", &std::process::id().to_string()]).arg(&exe).spawn();
    helper.map(|_| ()).map_err(|e| {
        let _ = rename(&exe, &new).and_then(|_| rename(&old_of(&exe), &exe));
        format!("The new version can't be started: {e}")
    })
}

/// Lies there from the moment the new version is started until it says that it runs.
fn pending() -> PathBuf {
    policy::data_dir().join("update.pending")
}

/// Runs as the old version. Once `pid` is gone it starts the new one and keeps an eye on it.
pub fn after(pid: u32, exe: &Path) {
    policy::wait_exit(pid);
    let _ = std::fs::write(pending(), "");
    if !starts_well(exe, &pending(), Duration::from_secs(40)) {
        let _ = std::fs::remove_file(pending());
        if go_back(exe) {
            let _ = std::process::Command::new(exe).spawn();
        }
    }
}

fn starts_well(exe: &Path, pending: &Path, most: Duration) -> bool {
    let Ok(mut app) = std::process::Command::new(exe).spawn() else { return false };
    let start = Instant::now();
    while start.elapsed() < most {
        if !pending.exists() {
            return true;
        }
        if let Ok(Some(end)) = app.try_wait() {
            // Closed by him right away is no failure.
            return end.success();
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = app.kill();
    let _ = app.wait();
    false
}

fn go_back(exe: &Path) -> bool {
    let bad = exe.with_extension("bad.exe");
    let _ = std::fs::remove_file(&bad);
    let _ = rename(exe, &bad);
    let back = rename(&old_of(exe), exe).is_ok();
    let _ = std::fs::remove_file(&bad);
    back
}

/// The window is up and has been for a while.
pub fn runs_well() {
    let _ = std::fs::remove_file(pending());
}

// ---------------------------------------------------------------- for the window

fn work(p: &Progress, repaint: impl Fn() + Send + 'static, first: Step, job: impl FnOnce(&dyn Fn(Step)) -> Step + Send + 'static) {
    *p.lock().unwrap() = first;
    let p = p.clone();
    std::thread::spawn(move || {
        let say = |s: Step| {
            *p.lock().unwrap() = s;
            repaint();
        };
        let end = job(&say);
        say(end);
    });
}

pub fn start_look(p: &Progress, repaint: impl Fn() + Send + 'static) {
    work(p, repaint, Step::Looking, |_| match look() {
        Ok(Some(n)) => Step::Found(n),
        Ok(None) => Step::Newest,
        Err(e) => Step::Failed(e),
    });
}

pub fn start_load(p: &Progress, n: News, repaint: impl Fn() + Send + 'static) {
    work(p, repaint, Step::Loading(0.0), move |say| match load(&n, &|x| say(Step::Loading(x))) {
        Ok(()) => Step::Swapped,
        Err(e) => Step::Failed(e),
    });
}

// ---------------------------------------------------------------- for making a release, never in the version people get

/// A new key pair: the secret blob, and X and Y.
#[cfg(debug_assertions)]
fn make_key() -> Res<(Vec<u8>, [u8; 64])> {
    let (mut k, mut n, mut blob) = (BCRYPT_KEY_HANDLE::default(), 0, vec![0u8; 104]);
    unsafe {
        BCryptGenerateKeyPair(BCRYPT_ECDSA_P256_ALG_HANDLE, &mut k, 256, 0).ok().map_err(|e| e.to_string())?;
        BCryptFinalizeKeyPair(k, 0).ok().map_err(|e| e.to_string())?;
        BCryptExportKey(k, None, BCRYPT_ECCPRIVATE_BLOB, Some(&mut blob), &mut n, 0).ok().map_err(|e| e.to_string())?;
        let _ = BCryptDestroyKey(k);
    }
    let public = blob[8..72].try_into().map_err(|_| "odd key")?;
    Ok((blob, public))
}

#[cfg(debug_assertions)]
fn sign_with(secret: &[u8], data: &[u8]) -> Res<Vec<u8>> {
    let (mut k, mut n, mut sig) = (BCRYPT_KEY_HANDLE::default(), 0, vec![0u8; 64]);
    unsafe {
        BCryptImportKeyPair(BCRYPT_ECDSA_P256_ALG_HANDLE, None, BCRYPT_ECCPRIVATE_BLOB, &mut k, secret, 0).ok().map_err(|e| e.to_string())?;
        let r = BCryptSignHash(k, None, &hash(data), Some(&mut sig), &mut n, BCRYPT_FLAGS(0)).ok();
        let _ = BCryptDestroyKey(k);
        r.map_err(|e| e.to_string())?;
    }
    Ok(sig)
}

/// `siphon update-try`: the whole way without a window, against SIPHON_UPDATES. With an address: only downloads that.
#[cfg(debug_assertions)]
pub fn try_out(url: &str) -> Result<(), Box<dyn std::error::Error>> {
    if !url.is_empty() {
        let got = get(url, MOST, &|_| ())?.ok_or("no such file")?;
        println!("{} bytes, {}", got.len(), hex(&hash(&got)));
        return Ok(());
    }
    match look()? {
        Some(n) => {
            println!("found {}", n.version);
            load(&n, &|_| ())?;
            println!("swapped");
        }
        None => println!("nothing newer"),
    }
    Ok(())
}

/// `siphon newkey <file>`: once in a lifetime. Keeps the secret in the file and prints the public half for `KEY`.
#[cfg(debug_assertions)]
pub fn new_key(file: &str) -> Result<(), Box<dyn std::error::Error>> {
    if Path::new(file).exists() {
        return Err("there is a key already, and it is never replaced".into());
    }
    let (secret, public) = make_key()?;
    std::fs::write(file, hex(&secret))?;
    println!("{public:?}");
    Ok(())
}

/// `siphon sign <exe> <version> <key file> <folder>`: writes `update.json` and `update.sig` for a release.
#[cfg(debug_assertions)]
pub fn sign(exe: &str, version: &str, key: &str, to: &str) -> Result<(), Box<dyn std::error::Error>> {
    numbers(version).ok_or("the version must be three numbers")?;
    let data = std::fs::read(exe)?;
    let json = serde_json::to_vec(&News { version: version.into(), size: data.len() as u64, sha256: hex(&hash(&data)) })?;
    let sig = sign_with(&unhex(&std::fs::read_to_string(key)?).ok_or("bad key file")?, &json)?;
    println!("fits the key built in: {}", signed_by(&KEY, &json, &sig));
    std::fs::write(Path::new(to).join("update.json"), json)?;
    std::fs::write(Path::new(to).join("update.sig"), hex(&sig))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(secret: &[u8], version: &str) -> (Vec<u8>, String) {
        let json = serde_json::to_vec(&News { version: version.into(), size: 5, sha256: hex(&hash(b"hello")) }).unwrap();
        let sig = hex(&sign_with(secret, &json).unwrap());
        (json, sig)
    }

    #[test]
    fn takes_only_what_is_signed_and_newer() {
        let ((secret, public), (other, _)) = (make_key().unwrap(), make_key().unwrap());
        let (json, sig) = release(&secret, "0.10.0");
        assert_eq!(read_news(&public, &json, &sig, "0.9.9").unwrap().unwrap().version, "0.10.0");
        assert_eq!(read_news(&public, &json, &sig, "0.10.0"), Ok(None));
        assert_eq!(read_news(&public, &json, &sig, "1.0.0"), Ok(None));
        // One letter changed, somebody else's key, no signature, no key built in.
        let mut bent = json.clone();
        bent[13] ^= 1;
        assert!(read_news(&public, &bent, &sig, "0.1.0").is_err());
        assert!(read_news(&public, &json, &release(&other, "0.10.0").1, "0.1.0").is_err());
        assert!(read_news(&public, &json, "", "0.1.0").is_err());
        assert!(read_news(&[0; 64], &json, &sig, "0.1.0").is_err());
        // Signed, but the version would change the address.
        let (json, sig) = release(&secret, "1.0.0/../../evil");
        assert!(read_news(&public, &json, &sig, "0.1.0").is_err());
    }

    #[test]
    fn waits_for_a_file_that_is_held_for_a_moment() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("siphon-held-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::write(&a, "x").unwrap();
        // Nobody else may touch it, like a scanner.
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&a).unwrap();
        assert_eq!(std::fs::rename(&a, &b).unwrap_err().raw_os_error(), Some(32));
        let t = std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(700)); drop(held) });
        assert!(rename(&a, &b).is_ok() && b.exists());
        t.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hashes_like_everybody_else() {
        assert_eq!(hex(&hash(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn comes_back_when_the_new_one_does_not_start() {
        let dir = std::env::temp_dir().join(format!("siphon-update-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (exe, new, flag) = (dir.join("siphon.exe"), dir.join("siphon.new.exe"), dir.join("pending"));
        std::fs::write(&exe, "the old one").unwrap();
        std::fs::write(&new, "no program at all").unwrap();
        std::fs::write(&flag, "").unwrap();
        swap(&exe, &new).unwrap();
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "no program at all");
        assert!(!starts_well(&exe, &flag, Duration::from_secs(5)));
        assert!(go_back(&exe));
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "the old one");
        // One that starts but never says that it runs. `waitfor` just sits there.
        std::fs::copy(r"C:\Windows\System32\waitfor.exe", &new).unwrap();
        swap(&exe, &new).unwrap();
        let start = Instant::now();
        let well = starts_well(&exe, &flag, Duration::from_secs(1));
        assert!(!well && start.elapsed() < Duration::from_secs(5));
        assert!(go_back(&exe));
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "the old one");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
