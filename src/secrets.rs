//! Secrets Brisk keeps between runs: OpenStreetMap sign-in tokens, and
//! whatever sign-ins a plugin keeps (it defines its own [`Secret`]s).
//!
//! On macOS they live in your login Keychain (service "Brisk"). Brisk, as
//! signed by scripts/bundle_macos.sh, reads them without asking; any other
//! program, or a Brisk built with another signature, makes macOS ask you
//! first. On Windows each is a file in the settings folder, encrypted with
//! DPAPI so only your Windows account can read it. Elsewhere (and in
//! tests) each is a file in ~/.config/brisk that only you can read.
//!
//! Each secret is one JSON document. Brisk used to keep them in files; the
//! first read moves a file into the Keychain and deletes it once the
//! Keychain gives the same text back.

use anyhow::Result;
use std::path::Path;

/// One stored secret: its Keychain account and its file name.
pub struct Secret {
    pub account: &'static str,
    pub file: &'static str,
    /// What it is, for error messages.
    pub what: &'static str,
}

pub const OSM_TOKENS: Secret = Secret { account: "osm-tokens", file: "tokens.json", what: "OpenStreetMap sign-ins" };

/// The secret's text, or `None` if nothing is stored. An error means it
/// couldn't be read (say, Keychain access was refused): never write over a
/// secret you couldn't read, or the others in it are lost.
///
/// `file` is where the secret lives without a Keychain, and where an older
/// Brisk kept it.
pub fn read(s: &Secret, file: Option<&Path>) -> Result<Option<String>> {
    #[cfg(all(target_os = "macos", not(any(test, feature = "test-support"))))]
    {
        keychain::read(s, file, false)
    }
    #[cfg(not(all(target_os = "macos", not(any(test, feature = "test-support")))))]
    {
        let _ = s;
        file.map_or(Ok(None), read_secret_file)
    }
}

/// Like [`read`], but always from the store itself, never this run's
/// cache: use it before changing a secret and writing it back, so what
/// another Brisk (say `brisk sign-in`) saved meanwhile is kept.
pub fn read_for_update(s: &Secret, file: Option<&Path>) -> Result<Option<String>> {
    #[cfg(all(target_os = "macos", not(any(test, feature = "test-support"))))]
    {
        keychain::read(s, file, true)
    }
    #[cfg(not(all(target_os = "macos", not(any(test, feature = "test-support")))))]
    {
        let _ = s;
        file.map_or(Ok(None), read_secret_file)
    }
}

/// Stores the secret's text (replacing what was there).
pub fn write(s: &Secret, file: Option<&Path>, text: &str) -> Result<()> {
    #[cfg(all(target_os = "macos", not(any(test, feature = "test-support"))))]
    {
        keychain::write(s, file, text)
    }
    #[cfg(not(all(target_os = "macos", not(any(test, feature = "test-support")))))]
    {
        let path = file.ok_or_else(|| anyhow::anyhow!("no home folder for the {}", s.what))?;
        write_secret_file(path, text)
    }
}

/// A secret file's text. On Windows the file is encrypted, but a plaintext
/// one an older Brisk wrote is read as it is (the next write encrypts it).
#[cfg(not(all(target_os = "macos", not(any(test, feature = "test-support")))))]
fn read_secret_file(path: &Path) -> Result<Option<String>> {
    #[cfg(all(windows, not(any(test, feature = "test-support"))))]
    {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(anyhow::Error::new(e).context(format!("could not read {}", path.display()))),
        };
        // Every secret is a JSON object, which starts with `{`; DPAPI's
        // encrypted blobs never do.
        if bytes.trim_ascii_start().first() == Some(&b'{') {
            return String::from_utf8(bytes).map(Some).map_err(|_| anyhow::anyhow!("{} is damaged", path.display()));
        }
        let plain = dpapi::unprotect(&bytes).map_err(|e| anyhow::anyhow!("could not decrypt {}: {e}", path.display()))?;
        String::from_utf8(plain).map(Some).map_err(|_| anyhow::anyhow!("{} is damaged", path.display()))
    }
    #[cfg(not(all(windows, not(any(test, feature = "test-support")))))]
    {
        read_file(path)
    }
}

/// Writes a secret file: private, and on Windows encrypted.
#[cfg(not(all(target_os = "macos", not(any(test, feature = "test-support")))))]
fn write_secret_file(path: &Path, text: &str) -> Result<()> {
    #[cfg(all(windows, not(any(test, feature = "test-support"))))]
    {
        let blob = dpapi::protect(text.as_bytes()).map_err(|e| anyhow::anyhow!("could not encrypt the secret: {e}"))?;
        crate::cookie_session::write_private(path, &blob, "json.tmp")
    }
    #[cfg(not(all(windows, not(any(test, feature = "test-support")))))]
    {
        crate::cookie_session::write_private(path, text.as_bytes(), "json.tmp")
    }
}

/// Windows' Data Protection API: encrypts for the current Windows user.
// Unused in test builds, which keep secrets in plain files (its own test
// calls it directly).
#[cfg(windows)]
#[cfg_attr(any(test, feature = "test-support"), allow(dead_code))]
mod dpapi {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB};

    /// Runs one of the two DPAPI calls and copies out what it returns.
    fn run(
        data: &[u8],
        call: unsafe extern "system" fn(*const CRYPT_INTEGER_BLOB, *mut CRYPT_INTEGER_BLOB) -> i32,
    ) -> Result<Vec<u8>, std::io::Error> {
        let len = u32::try_from(data.len()).map_err(|_| std::io::Error::other("too large"))?;
        let input = CRYPT_INTEGER_BLOB { cbData: len, pbData: data.as_ptr() as *mut u8 };
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
        // SAFETY: `input` points at `data`, which outlives the call. On
        // success DPAPI allocates `out` with LocalAlloc: it is copied, then
        // freed once.
        unsafe {
            if call(&input, &mut out) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            LocalFree(out.pbData as _);
            Ok(bytes)
        }
    }

    /// Encrypts `data` for this Windows user.
    pub fn protect(data: &[u8]) -> Result<Vec<u8>, std::io::Error> {
        unsafe extern "system" fn call(i: *const CRYPT_INTEGER_BLOB, o: *mut CRYPT_INTEGER_BLOB) -> i32 {
            // Current-user scope (flags 0), no description, entropy or prompt.
            CryptProtectData(i, null(), null(), null(), null(), 0, o)
        }
        run(data, call)
    }

    /// Decrypts what `protect` made, for the same Windows user.
    pub fn unprotect(data: &[u8]) -> Result<Vec<u8>, std::io::Error> {
        unsafe extern "system" fn call(i: *const CRYPT_INTEGER_BLOB, o: *mut CRYPT_INTEGER_BLOB) -> i32 {
            CryptUnprotectData(i, null_mut(), null(), null(), null(), 0, o)
        }
        run(data, call)
    }
}

/// A file's text, `None` if it isn't there.
// Windows reads its encrypted files itself.
#[cfg_attr(all(windows, not(any(test, feature = "test-support"))), allow(dead_code))]
fn read_file(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow::Error::new(e).context(format!("could not read {}", path.display()))),
    }
}

#[cfg(target_os = "macos")]
// Unused in test builds, which keep sign-ins in files.
#[cfg_attr(any(test, feature = "test-support"), allow(dead_code))]
mod keychain {
    use super::{read_file, Secret};
    use anyhow::{anyhow, Result};
    #[cfg(any(test, feature = "test-support"))]
    use security_framework::passwords::delete_generic_password_options;
    use security_framework::passwords::{generic_password, set_generic_password_options, PasswordOptions};
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::Mutex;

    #[cfg(not(any(test, feature = "test-support")))]
    const SERVICE: &str = "Brisk";
    /// Tests never touch your real sign-ins.
    #[cfg(any(test, feature = "test-support"))]
    const SERVICE: &str = "Brisk test";
    /// errSecItemNotFound.
    const NOT_FOUND: i32 = -25300;

    /// What this run has read or written, by account: the Keychain is asked
    /// once per run (some reads happen on the UI thread).
    static CACHE: Mutex<Option<HashMap<&'static str, Option<String>>>> = Mutex::new(None);

    fn options(s: &Secret) -> PasswordOptions {
        PasswordOptions::new_generic_password(SERVICE, s.account)
    }

    fn get(s: &Secret) -> Result<Option<String>> {
        match generic_password(options(s)) {
            Ok(bytes) => String::from_utf8(bytes).map(Some).map_err(|_| anyhow!("the {} in the Keychain are damaged", s.what)),
            Err(e) if e.code() == NOT_FOUND => Ok(None),
            Err(e) => Err(anyhow!("could not read the {} from the Keychain: {e}", s.what)),
        }
    }

    fn set(s: &Secret, text: &str) -> Result<()> {
        let mut o = options(s);
        o.set_label(&format!("Brisk: {}", s.what));
        set_generic_password_options(text.as_bytes(), o).map_err(|e| anyhow!("could not save the {} in the Keychain: {e}", s.what))
    }

    fn remember(s: &Secret, v: Option<String>) {
        CACHE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(s.account, v);
    }

    /// `fresh` skips this run's cache and asks the Keychain.
    pub fn read(s: &Secret, file: Option<&Path>, fresh: bool) -> Result<Option<String>> {
        if !fresh {
            if let Some(v) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|c| c.get(s.account)) {
                return Ok(v.clone());
            }
        }
        let found = match get(s)? {
            Some(t) => Some(t),
            None => match file {
                Some(f) => migrate(s, f)?,
                None => None,
            },
        };
        remember(s, found.clone());
        Ok(found)
    }

    /// Moves an older Brisk's file into the Keychain. The file goes only
    /// once the Keychain holds the same text, so a failure loses nothing.
    fn migrate(s: &Secret, f: &Path) -> Result<Option<String>> {
        let Some(text) = read_file(f)? else { return Ok(None) };
        if set(s, &text).is_ok() && get(s).ok().flatten().as_deref() == Some(text.as_str()) {
            let _ = std::fs::remove_file(f);
        }
        Ok(Some(text))
    }

    /// Removes the secret from the Keychain (tests clean up with this).
    #[cfg(any(test, feature = "test-support"))]
    pub fn delete(s: &Secret) {
        let _ = delete_generic_password_options(options(s));
        forget_cache();
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn forget_cache() {
        CACHE.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    pub fn write(s: &Secret, file: Option<&Path>, text: &str) -> Result<()> {
        set(s, text)?;
        remember(s, Some(text.to_string()));
        // An older file would be read again by a Brisk without this change.
        if let Some(f) = file {
            let _ = std::fs::remove_file(f);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_use_private_files() {
        let dir = std::env::temp_dir().join(format!("brisk-secrets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let f = dir.join("s.json");
        assert_eq!(read(&OSM_TOKENS, Some(&f)).unwrap(), None);
        write(&OSM_TOKENS, Some(&f), "{\"a\":\"b\"}").unwrap();
        assert_eq!(read(&OSM_TOKENS, Some(&f)).unwrap().as_deref(), Some("{\"a\":\"b\"}"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(write(&OSM_TOKENS, None, "x").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Windows' encryption round trip, and what DPAPI makes is not the text.
    #[cfg(windows)]
    #[test]
    fn dpapi_round_trip() {
        let text = b"{\"token\":\"secret value\"}";
        let blob = dpapi::protect(text).unwrap();
        assert!(!blob.windows(text.len()).any(|w| w == text));
        assert_eq!(dpapi::unprotect(&blob).unwrap(), text);
        assert!(dpapi::unprotect(b"not a blob").is_err());
    }

    /// Uses the real login Keychain, under the service "Brisk test".
    /// `cargo test --lib keychain -- --ignored`
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn keychain_round_trip_and_file_migration() {
        const T: Secret = Secret { account: "round-trip", file: "x.json", what: "test secret" };
        keychain::delete(&T);
        let dir = std::env::temp_dir().join(format!("brisk-keychain-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("old.json");
        std::fs::write(&f, "{\"old\":\"file\"}").unwrap();
        // The old file moves into the Keychain and goes.
        assert_eq!(keychain::read(&T, Some(&f), false).unwrap().as_deref(), Some("{\"old\":\"file\"}"));
        assert!(!f.exists());
        keychain::delete(&T);
        assert_eq!(keychain::read(&T, Some(&f), false).unwrap(), None);
        keychain::write(&T, Some(&f), "{\"new\":1}").unwrap();
        // Another process changes it: a cached read still says 1, a read
        // for an update sees 3.
        security_framework::passwords::set_generic_password_options(
            b"{\"new\":3}",
            security_framework::passwords::PasswordOptions::new_generic_password("Brisk test", T.account),
        )
        .unwrap();
        assert_eq!(keychain::read(&T, None, false).unwrap().as_deref(), Some("{\"new\":1}"));
        assert_eq!(keychain::read(&T, None, true).unwrap().as_deref(), Some("{\"new\":3}"));
        keychain::delete(&T);
        // Not the cache: the Keychain itself.
        assert_eq!(keychain::read(&T, None, false).unwrap(), None);
        keychain::write(&T, None, "{\"new\":2}").unwrap();
        keychain::forget_cache();
        assert_eq!(keychain::read(&T, None, false).unwrap().as_deref(), Some("{\"new\":2}"));
        keychain::delete(&T);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
