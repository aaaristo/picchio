//! Starts Chrome in different ways and watches it.

use crate::Answer;
use rondine::fetch::{FetchRequest, FetchResponse};
use rondine::http::{Bytes, HeaderMap, Method};
use rondine::{Error, Result};
use rondine_jobs::Job;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// `nobody`. Any user without files of its own will do.
const OTHER: u32 = 65534;
const PLACES: [&str; 3] = ["/headless-shell/headless-shell", "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome", "/usr/bin/google-chrome"];
const PORT: u16 = 9333;
const PATIENCE: Duration = Duration::from_secs(30);
const LOOK: Duration = Duration::from_millis(50);
/// How long pages may go on loading after they have a title, before the memory counts.
const SETTLE: Duration = Duration::from_secs(5);
const WORD: &str = "picchio-was-here";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum As {
    Same,
    Other,
}

pub struct Load {
    pub browser_ms: i64,
    pub pages_ms: Option<i64>,
    pub peak_mb: Option<u64>,
}

pub struct Chrome<'a> {
    job: &'a Job,
    program: &'static str,
}

/// Ends Chrome when it is dropped, also after an error.
struct Running {
    child: Child,
    dir: PathBuf,
}
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn io(what: &str) -> impl Fn(std::io::Error) -> Error + '_ {
    move |e| Error::internal(format!("{what}: {e}"))
}

impl<'a> Chrome<'a> {
    pub fn find(job: &'a Job) -> Result<Self> {
        let program = PLACES.into_iter().find(|p| Path::new(p).exists()).ok_or_else(|| Error::not_found("there is no Chrome here"))?;
        Ok(Chrome { job, program })
    }

    /// With an empty environment, because ours has the link to the files of this run.
    fn start(&self, name: &str, user: As, sandbox: bool, args: &[&str]) -> Result<Running> {
        let dir = std::env::temp_dir().join(format!("picchio-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(io("create a folder"))?;
        let out = File::create(dir.join("out")).map_err(io("create a file"))?;
        let err = File::create(dir.join("err")).map_err(io("create a file"))?;
        let mut c = Command::new(self.program);
        c.env_clear().env("HOME", &dir).stdin(Stdio::null()).stdout(out).stderr(err);
        c.arg("--headless").arg(format!("--user-data-dir={}", dir.join("profile").display()));
        // /dev/shm is small in containers
        c.args(["--disable-gpu", "--disable-dev-shm-usage", "--no-first-run", "--hide-scrollbars", "--mute-audio"]);
        if !sandbox {
            c.arg("--no-sandbox");
        }
        c.args(args);
        #[cfg(unix)]
        if user == As::Other {
            std::os::unix::fs::chown(&dir, Some(OTHER), Some(OTHER)).map_err(io("give a folder to another user"))?;
        }
        become_user(&mut c, user);
        match c.spawn() {
            Ok(child) => Ok(Running { child, dir }),
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                Err(Error::internal(format!("start Chrome: {e}")))
            }
        }
    }

    /// Runs Chrome until it ends by itself. Returns what it printed.
    async fn run(&self, name: &str, user: As, sandbox: bool, args: &[&str]) -> Result<String> {
        let mut r = self.start(name, user, sandbox, args)?;
        let begun = self.job.now();
        let status = loop {
            if let Some(s) = r.child.try_wait().map_err(io("wait for Chrome"))? {
                break s;
            }
            if self.job.now().millis_since(begun) > PATIENCE.as_millis() as i64 {
                return Err(Error::unavailable("Chrome did not end in time"));
            }
            self.job.sleep(LOOK).await;
        };
        let text = |f: &str| std::fs::read(r.dir.join(f)).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        if !status.success() {
            return Err(Error::internal(format!("Chrome ended with {status}: {}", reason(&text("err")))));
        }
        Ok(text("out"))
    }

    pub async fn version(&self) -> Result<String> {
        Ok(self.run("version", As::Same, false, &["--version"]).await?.trim().to_owned())
    }

    /// Over DevTools, as the runner will do it: Chrome's own `--dump-dom` never ends in the image we use.
    pub async fn opens_a_page(&self, question: &str, user: As, sandbox: bool) -> Answer {
        let begun = self.job.now();
        let (yes, detail) = match self.title_of_a_page(user, sandbox).await {
            Ok(()) => (true, "the page's script ran".to_owned()),
            Err(e) => (false, e.message().to_owned()),
        };
        Answer { question: question.to_owned(), yes, detail, ms: self.job.now().millis_since(begun) }
    }

    async fn title_of_a_page(&self, user: As, sandbox: bool) -> Result<()> {
        let (_running, _) = self.start_ready("page", user, sandbox).await?;
        // the word is only there once the script has run
        self.command(Method::PUT, "/json/new?data:text/html,<script>document.title=['picchio','was','here'].join('-')</script>").await?;
        let begun = self.job.now();
        while self.job.now().millis_since(begun) < PATIENCE.as_millis() as i64 {
            if self.tabs().await?.iter().any(|t| t["title"] == WORD) {
                return Ok(());
            }
            self.job.sleep(LOOK).await;
        }
        Err(Error::unavailable("the page's script did not run"))
    }

    /// Our environment has the link to the files of this run. Whoever takes over Chrome can run any program as its user, so
    /// this doesn't ask Chrome, but `cat`. Never puts what it finds into the answer.
    pub fn reads_our_settings(&self, question: &str, user: As) -> Answer {
        let begun = self.job.now();
        let mut c = Command::new("/bin/cat");
        c.env_clear().arg(format!("/proc/{}/environ", std::process::id()));
        become_user(&mut c, user);
        let (yes, detail) = match c.output() {
            Ok(o) if String::from_utf8_lossy(&o.stdout).contains("RONDINE_JOB") => (true, "the link of the run is visible".to_owned()),
            Ok(o) if o.status.success() => (false, "readable, but without the link".to_owned()),
            Ok(o) => (false, reason(&String::from_utf8_lossy(&o.stderr))),
            Err(e) => (false, format!("not tested: {e}")),
        };
        Answer { question: question.to_owned(), yes, detail, ms: self.job.now().millis_since(begun) }
    }

    async fn command(&self, method: Method, path: &str) -> Result<FetchResponse> {
        let url = format!("http://127.0.0.1:{PORT}{path}");
        self.job.fetch(FetchRequest { public_only: false, confidential: false, method, url, headers: HeaderMap::new(), body: Bytes::new(), timeout: Duration::from_secs(5), follow_redirects: false, service: None }).await?.error_for_status()
    }

    async fn tabs(&self) -> Result<Vec<serde_json::Value>> {
        self.command(Method::GET, "/json/list").await?.json()
    }

    /// Starts Chrome and waits until it accepts commands. Returns how long that took.
    async fn start_ready(&self, name: &str, user: As, sandbox: bool) -> Result<(Running, i64)> {
        let begun = self.job.now();
        let port = format!("--remote-debugging-port={PORT}");
        let mut r = self.start(name, user, sandbox, &[&port, "--window-size=1280,800", "about:blank"])?;
        let since = || self.job.now().millis_since(begun);
        while self.command(Method::GET, "/json/version").await.is_err() {
            if let Some(s) = r.child.try_wait().map_err(io("wait for Chrome"))? {
                return Err(Error::internal(format!("Chrome ended with {s}: {}", reason(&std::fs::read_to_string(r.dir.join("err")).unwrap_or_default()))));
            }
            if since() > PATIENCE.as_millis() as i64 {
                return Err(Error::unavailable("Chrome does not accept commands"));
            }
            self.job.sleep(LOOK).await;
        }
        Ok((r, since()))
    }

    /// Opens all pages at once in one browser, as a run of Picchio would, and watches the memory.
    pub async fn load(&self, pages: &[String], user: As) -> Result<Load> {
        let begun = self.job.now();
        let since = || self.job.now().millis_since(begun);
        let (r, browser_ms) = self.start_ready("load", user, false).await?;

        for p in pages {
            self.command(Method::PUT, &format!("/json/new?{p}")).await?;
        }
        let (mut peak, mut pages_ms, opened) = (None, None, since());
        let mut end = opened + PATIENCE.as_millis() as i64;
        while since() < end {
            peak = peak.max(memory_mb(r.child.id()));
            if pages_ms.is_none() && self.tabs().await?.iter().filter(|t| titled(t)).count() >= pages.len() {
                pages_ms = Some(since() - browser_ms);
                end = since() + SETTLE.as_millis() as i64;
            }
            self.job.sleep(LOOK * 4).await;
        }
        Ok(Load { browser_ms, pages_ms, peak_mb: peak })
    }
}

#[cfg(unix)]
fn become_user(c: &mut Command, user: As) {
    use std::os::unix::process::CommandExt;
    if user == As::Other {
        c.uid(OTHER).gid(OTHER);
    }
}
#[cfg(not(unix))]
fn become_user(_: &mut Command, _: As) {
    let _ = OTHER;
}

/// Until a page has a title, Chrome shows its address, with or without `https://`.
fn titled(tab: &serde_json::Value) -> bool {
    let (title, url) = (tab["title"].as_str().unwrap_or_default(), tab["url"].as_str().unwrap_or_default());
    url.starts_with("https://") && !title.is_empty() && !url.trim_end_matches('/').ends_with(title.trim_end_matches('/'))
}

/// The line of Chrome's log that says what went wrong.
fn reason(log: &str) -> String {
    let line = log.lines().find(|l| l.contains("FATAL") || l.contains("sandbox")).or(log.lines().last()).unwrap_or("it said nothing");
    line.chars().take(300).collect()
}

pub fn own_user() -> Option<u32> {
    status("self", "Uid:")
}

/// A number from `/proc/<process>/status`; `None` where there is no such file.
fn status(process: &str, field: &str) -> Option<u32> {
    let text = std::fs::read_to_string(format!("/proc/{process}/status")).ok()?;
    text.lines().find_map(|l| l.strip_prefix(field))?.split_whitespace().next()?.parse().ok()
}

/// The memory of a process and all its descendants.
fn memory_mb(root: u32) -> Option<u64> {
    let all: Vec<(u32, u32, u32)> = std::fs::read_dir("/proc")
        .ok()?
        .filter_map(|e| {
            let name = e.ok()?.file_name().into_string().ok()?;
            Some((name.parse().ok()?, status(&name, "PPid:")?, status(&name, "VmRSS:").unwrap_or(0)))
        })
        .collect();
    let mut family = vec![root];
    let mut next = 0;
    while next < family.len() {
        let parent = family[next];
        family.extend(all.iter().filter(|p| p.1 == parent).map(|p| p.0));
        next += 1;
    }
    Some(all.iter().filter(|p| family.contains(&p.0)).map(|p| u64::from(p.2)).sum::<u64>() / 1024)
}

/// Includes files that the system keeps in memory.
pub fn container_peak_mb() -> Option<u64> {
    let places = ["/sys/fs/cgroup/memory.peak", "/sys/fs/cgroup/memory/memory.max_usage_in_bytes"];
    places.iter().find_map(|p| std::fs::read_to_string(p).ok()?.trim().parse::<u64>().ok()).map(|b| b / 1024 / 1024)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_title_is_not_the_address() {
        assert!(titled(&json!({ "url": "https://example.com/", "title": "Example Domain" })));
        assert!(!titled(&json!({ "url": "https://example.com/", "title": "example.com" })));
        assert!(!titled(&json!({ "url": "https://example.com/", "title": "https://example.com/" })));
        assert!(!titled(&json!({ "url": "https://example.com/", "title": "" })));
        assert!(!titled(&json!({ "url": "about:blank", "title": "about:blank" })));
    }

    #[test]
    fn the_reason_is_the_important_line() {
        assert_eq!(reason("noise\n[1:1:FATAL:x.cc] No usable sandbox!\nmore"), "[1:1:FATAL:x.cc] No usable sandbox!");
        assert_eq!(reason(""), "it said nothing");
    }
}
