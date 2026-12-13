//! What services share for signing in with a cookie helper: the cached
//! cookie with its back-off after a failure, running the helper command, and
//! writing the saved-session file only you can read. What differs (the
//! environment variable, how the helper's output is read, when a cookie
//! expires, the saved file's layout) stays with each service.

use anyhow::{bail, Context, Result};
use std::path::Path;
use std::time::{Duration, Instant};

/// How long a helper failure is reported again instead of running the
/// helper (and so Chromium) again.
const BACKOFF: Duration = Duration::from_secs(60);

/// The cookie in use and the last helper failure. `V` is the cookie as the
/// service holds it (with an expiry time, say).
pub struct CookieState<V> {
    pub value: Option<V>,
    failed: Option<(Instant, String)>,
}

impl<V> Default for CookieState<V> {
    fn default() -> Self {
        Self { value: None, failed: None }
    }
}

impl<V> CookieState<V> {
    /// Errs with the last failure's text if it was under a minute ago.
    pub fn check_backoff(&self) -> Result<()> {
        if let Some((at, why)) = &self.failed {
            if at.elapsed() < BACKOFF {
                bail!("{why}");
            }
        }
        Ok(())
    }

    /// Remembers a failure, so `check_backoff` holds the helper off.
    pub fn record_failure(&mut self, why: String) {
        self.failed = Some((Instant::now(), why));
    }

    /// Clears a recorded failure (after a sign-in worked).
    pub fn clear_failure(&mut self) {
        self.failed = None;
    }

    /// Drops the cookie and the failure.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Runs a sign-in helper through `/bin/sh -c` (Windows: `cmd /C`), in `dir` and with `envs`
/// added, and collects its output. `what` completes "could not run ...".
pub fn run_helper(cmd: &str, dir: Option<&str>, envs: &[(&str, &str)], limit: Duration, what: &str) -> Result<std::process::Output> {
    #[cfg(windows)]
    let mut c = {
        use std::os::windows::process::CommandExt;
        let mut c = std::process::Command::new("cmd");
        // The command goes through as typed: cmd has its own quoting rules,
        // which Rust's argument quoting would break. CREATE_NO_WINDOW keeps
        // a console from flashing up.
        c.raw_arg("/C").raw_arg(cmd).creation_flags(0x0800_0000);
        c
    };
    #[cfg(not(windows))]
    let mut c = {
        let mut c = std::process::Command::new("/bin/sh");
        c.arg("-c").arg(cmd);
        c
    };
    if let Some(d) = dir {
        c.current_dir(d);
    }
    for (k, v) in envs {
        c.env(k, v);
    }
    run_with_timeout(c, limit).context(format!("could not run {what}"))
}

/// Runs a command and collects its output, killing it after `limit`.
pub(crate) fn run_with_timeout(mut c: std::process::Command, limit: Duration) -> Result<std::process::Output> {
    use std::process::Stdio;
    let mut child = c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    // Read both pipes on threads so a chatty helper can't block on a full pipe.
    let mut so = child.stdout.take().unwrap();
    let mut se = child.stderr.take().unwrap();
    let t_out = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = std::io::Read::read_to_end(&mut so, &mut b);
        b
    });
    let t_err = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = std::io::Read::read_to_end(&mut se, &mut b);
        b
    });
    let start = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            bail!("it took longer than {} s", limit.as_secs());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    Ok(std::process::Output { status, stdout: t_out.join().unwrap_or_default(), stderr: t_err.join().unwrap_or_default() })
}

/// Writes `bytes` to `path`, readable only by you: the folder is created
/// (readable only by you, if Brisk makes it), the bytes go to a fresh
/// mode-0600 temporary file (`path` with its extension replaced by
/// `tmp_ext`, plus a name of its own so two writers never share one) which
/// is then renamed over `path`. The temporary file is always new, so a
/// link planted at its name is never written through.
pub fn write_private(path: &Path, bytes: &[u8], tmp_ext: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        create_private_dir(dir)?;
    }
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("{tmp_ext}.{}.{n}", std::process::id()));
    let written = (|| -> Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        // create_new: never opens (or follows a link to) an existing file.
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        std::io::Write::write_all(&mut f, bytes)?;
        drop(f);
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// Creates `dir` and any missing parents; the folders Brisk makes are
/// readable only by you. An existing folder is left as it is.
pub fn create_private_dir(dir: &Path) -> Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir)?;
    Ok(())
}
