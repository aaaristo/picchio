//! Starts Chrome, as another user where that is possible, and ends it.

use crate::cdp::{Cdp, Fail, Result};
use command_fds::{CommandFdExt, FdMapping};
use picchio::FailureKind;
use serde_json::json;
use std::fs::File;
use std::io::Read;
use std::net::SocketAddr;
use std::os::fd::OwnedFd;
use std::os::unix::fs::{chown, MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

/// `nobody`. Any user without files of its own will do.
const OTHER: u32 = 65534;
const PLACES: [&str; 4] = ["/headless-shell/headless-shell", "/usr/bin/google-chrome", "/usr/bin/chromium", "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"];
const START: Duration = Duration::from_secs(30);

pub struct Browser {
    pub cdp: Cdp,
    /// How Chrome names itself to websites.
    pub user_agent: String,
    pub sandbox: bool,
    /// Chrome only draws the page in front for sure, so there is one picture at a time.
    pub in_front: tokio::sync::Mutex<()>,
    process: Process,
}

struct Process {
    child: Child,
    /// Belongs to us. Only the folders in it belong to Chrome's user, so it can't replace them by links.
    dir: PathBuf,
}
impl Drop for Process {
    fn drop(&mut self) {
        // the whole group, because Chrome has many processes
        if let Ok(group) = i32::try_from(self.child.id()) {
            // SAFETY: only sends a signal, to the group that `start` has made for this child, which nobody has waited for yet
            unsafe { libc::kill(-group, libc::SIGKILL) };
        }
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub fn find() -> Option<PathBuf> {
    PLACES.iter().map(PathBuf::from).find(|p| p.exists())
}

fn io(what: &'static str) -> impl Fn(std::io::Error) -> Fail {
    move |e| Fail::crashed(format!("{what}: {e}"))
}

/// The user for Chrome: another one than ours, if we may choose.
fn other_user() -> Option<u32> {
    // SAFETY: has no preconditions
    (unsafe { libc::geteuid() } == 0).then_some(OTHER)
}

impl Browser {
    /// With Chrome's own sandbox if this place allows it, otherwise without.
    pub async fn start(program: &Path, proxy: SocketAddr) -> Result<Browser> {
        match Self::try_start(program, proxy, true).await {
            Err(e) if e.message.to_lowercase().contains("sandbox") => Self::try_start(program, proxy, false).await,
            r => r,
        }
    }

    async fn try_start(program: &Path, proxy: SocketAddr, sandbox: bool) -> Result<Browser> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("picchio-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed)));
        // fails if it exists, so nobody can have prepared it
        std::fs::create_dir(&dir).map_err(io("create a folder"))?;
        let prepared = Self::spawn(program, proxy, sandbox, &dir);
        let (child, from, to) = match prepared {
            Ok(p) => p,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                return Err(e);
            }
        };
        let process = Process { child, dir };
        let cdp = Cdp::new(from, to).map_err(io("connect to Chrome"))?;
        let version = match tokio::time::timeout(START, cdp.ask(None, "Browser.getVersion", json!({}))).await {
            Ok(Ok(v)) => v,
            Ok(Err(_)) => return Err(Fail::crashed(format!("Chrome did not start: {}", process.reason()))),
            Err(_) => return Err(Fail::crashed("Chrome did not start in time")),
        };
        cdp.ask(None, "Target.setDiscoverTargets", json!({ "discover": true })).await?;
        Ok(Browser { cdp, user_agent: version["userAgent"].as_str().unwrap_or_default().to_owned(), sandbox, in_front: Default::default(), process })
    }

    fn spawn(program: &Path, proxy: SocketAddr, sandbox: bool, dir: &Path) -> Result<(Child, OwnedFd, OwnedFd)> {
        let user = other_user();
        for d in ["home", "downloads"] {
            std::fs::create_dir(dir.join(d)).map_err(io("create a folder"))?;
            chown(dir.join(d), user, user).map_err(io("give a folder to another user"))?;
        }
        let log = File::create(dir.join("log")).map_err(io("create a file"))?;
        let (chrome_reads, we_write) = std::io::pipe().map_err(io("create a pipe"))?;
        let (we_read, chrome_writes) = std::io::pipe().map_err(io("create a pipe"))?;

        let mut c = Command::new(program);
        // our environment has the link to the files of this run
        c.env_clear().env("HOME", dir.join("home")).current_dir(dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(log).process_group(0);
        c.args(["--headless", "--remote-debugging-pipe"]).arg(format!("--user-data-dir={}", dir.join("home/profile").display()));
        // everything goes through our proxy, also what looks like this computer; nothing looks up names itself
        c.arg(format!("--proxy-server=http://{proxy}")).arg("--proxy-bypass-list=<-loopback>");
        c.args(["--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1", "--disable-quic", "--force-webrtc-ip-handling-policy=disable_non_proxied_udp"]);
        // what Chrome does by itself
        c.args(["--disable-background-networking", "--disable-component-update", "--disable-sync", "--disable-extensions", "--disable-default-apps", "--disable-breakpad"]);
        c.args(["--no-first-run", "--no-default-browser-check", "--no-pings", "--password-store=basic", "--use-mock-keychain", "--disable-features=HttpsUpgrades"]);
        // /dev/shm is small in containers
        c.args(["--disable-gpu", "--disable-dev-shm-usage", "--hide-scrollbars", "--mute-audio", "--window-size=1280,800"]);
        // pages in the background work like the one in front
        c.args(["--disable-background-timer-throttling", "--disable-backgrounding-occluded-windows", "--disable-renderer-backgrounding"]);
        if !sandbox {
            c.arg("--no-sandbox");
        }
        if let Some(u) = user {
            c.uid(u).gid(u);
        }
        c.fd_mappings(vec![FdMapping { parent_fd: chrome_reads.into(), child_fd: 3 }, FdMapping { parent_fd: chrome_writes.into(), child_fd: 4 }])
            .map_err(|e| Fail::crashed(format!("prepare Chrome: {e}")))?;
        let child = c.spawn().map_err(io("start Chrome"))?;
        Ok((child, we_read.into(), we_write.into()))
    }

    pub fn downloads(&self) -> PathBuf {
        self.process.dir.join("downloads")
    }

    /// Copies a finished download. Chrome may have been taken over, so what is there may be anything, such as a link to our
    /// own secrets.
    pub fn take_download(&self, id: &str, to: &Path, max: u64) -> Result<u64> {
        let bad = || Fail::crashed("the download is not a file");
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            return Err(bad());
        }
        let path = self.downloads().join(id);
        let file = File::options().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&path).map_err(|_| bad())?;
        let m = file.metadata().map_err(|_| bad())?;
        // SAFETY: has no preconditions
        let owner = other_user().unwrap_or_else(|| unsafe { libc::geteuid() });
        if !m.is_file() || m.nlink() != 1 || m.uid() != owner {
            return Err(bad());
        }
        let mut out = File::create(to).map_err(io("save the download"))?;
        let size = std::io::copy(&mut file.take(max + 1), &mut out).map_err(io("save the download"))?;
        let _ = std::fs::remove_file(path);
        if size > max {
            let _ = std::fs::remove_file(to);
            return Err(Fail::new(FailureKind::TooLarge, format!("the download is larger than {} MB", max >> 20)));
        }
        Ok(size)
    }
}

impl Process {
    /// The line of Chrome's log that says what went wrong.
    fn reason(&self) -> String {
        let log = std::fs::read(self.dir.join("log")).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        let line = log.lines().find(|l| l.contains("FATAL") || l.contains("sandbox")).or(log.lines().last()).unwrap_or("it said nothing");
        line.chars().take(300).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn chrome_cannot_use_us() {
        let b = Browser::start(&find().unwrap(), "127.0.0.1:9".parse().unwrap()).await.unwrap();
        let (dir, out) = (b.downloads(), b.process.dir.join("out"));
        let (secret, own) = (b.process.dir.join("secret"), other_user());
        std::fs::write(&secret, "ours").unwrap();
        std::os::unix::fs::symlink(&secret, dir.join("a1")).unwrap();
        std::fs::hard_link(&secret, dir.join("a2")).unwrap();
        std::fs::create_dir(dir.join("a3")).unwrap();
        std::fs::write(dir.join("a4"), "fine").unwrap();
        chown(dir.join("a4"), own, own).unwrap();
        for bad in ["a1", "a2", "a3", "../secret", "", "a9"] {
            assert!(b.take_download(bad, &out, 100).is_err(), "{bad}");
        }
        assert!(!out.exists());
        assert_eq!(b.take_download("a4", &out, 100), Ok(4));

        // in a container
        if let (Some(u), Ok(status)) = (own, std::fs::read_to_string(format!("/proc/{}/status", b.process.child.id()))) {
            assert!(status.lines().any(|l| l == format!("Uid:\t{u}\t{u}\t{u}\t{u}")), "{status}");
            assert!(status.lines().any(|l| l.trim_end() == "Groups:"), "{status}");
        }
        let (dir, group) = (b.process.dir.clone(), b.process.child.id() as i32);
        drop(b);
        assert!(!dir.exists());
        // they are killed, but the system needs a moment to clear them away
        let end = std::time::Instant::now() + Duration::from_secs(2);
        // SAFETY: signal 0 only asks whether the group exists
        while unsafe { libc::kill(-group, 0) } == 0 {
            assert!(std::time::Instant::now() < end, "a process of Chrome is still running");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}
