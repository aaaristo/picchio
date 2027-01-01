//! A whole run: several pages at once, but few of one website.

use crate::browser::{self, Browser};
use crate::cdp::{lock, Fail, Result};
use crate::page::Tab;
use crate::proxy::{belongs_to, Proxy, Rules};
use crate::robots::Robots;
use picchio::{FailureKind, FileKind, FileReport, Input, Page, PageReport, Plan, Report, Step, PAGE_TIMEOUT};
use serde_json::Value;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

const AT_ONCE: usize = 4;
const AT_ONCE_PER_WEBSITE: usize = 2;
/// Between two pages of one website.
const PAUSE: Duration = Duration::from_millis(500);
const MAX_FILE: u64 = 100 << 20;
/// Of one page of a list.
const MAX_ITEMS: usize = 10_000;
const HIDDEN: &str = "•••";

/// A value for a form that only its own website gets.
#[derive(Clone)]
pub struct Secret {
    value: String,
    only_on: String,
}
impl Secret {
    /// `only_on` includes everything below it: `example.com` also means `login.example.com`.
    pub fn new(value: impl Into<String>, only_on: impl Into<String>) -> Self {
        Secret { value: value.into(), only_on: only_on.into() }
    }
}
impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Secret(only on {})", self.only_on)
    }
}

pub struct Runner {
    chrome: PathBuf,
    rules: Rules,
    secrets: HashMap<String, Secret>,
    contact: Option<String>,
}

impl Runner {
    /// With the Chrome of this computer or container.
    pub fn new() -> std::result::Result<Self, String> {
        let chrome = browser::find().ok_or("there is no Chrome here")?;
        Ok(Runner { chrome, rules: Rules::default(), secrets: HashMap::new(), contact: None })
    }
    pub fn rules(mut self, rules: Rules) -> Self {
        self.rules = rules;
        self
    }
    pub fn secret(mut self, name: impl Into<String>, secret: Secret) -> Self {
        self.secrets.insert(name.into(), secret);
        self
    }
    /// Where a website can complain, as part of the browser's name.
    pub fn contact(mut self, address: impl Into<String>) -> Self {
        self.contact = Some(address.into());
        self
    }

    /// Writes files into `folder`, which has to exist. A page that fails is in the report; an error means that nothing could
    /// be done at all.
    pub async fn run(self, plan: &Plan, folder: &Path) -> std::result::Result<Report, String> {
        plan.check()?;
        for s in plan.pages.iter().flat_map(|p| &p.steps) {
            if let Step::Fill { value: Input::Secret(n), .. } = s {
                match self.secrets.get(n) {
                    None => return Err(format!("there is no secret `{n}`")),
                    Some(s) if s.value.is_empty() => return Err(format!("the secret `{n}` is empty")),
                    Some(_) => {}
                }
            }
        }
        let proxy = Arc::new(Proxy::start(self.rules.clone()).await.map_err(|e| format!("start the proxy: {e}"))?);
        let first = Arc::new(Browser::start(&self.chrome, proxy.address).await.map_err(|e| e.message)?);
        let run = Arc::new(Run {
            sandbox: first.sandbox,
            browser: tokio::sync::Mutex::new(first),
            proxy,
            robots: Robots::default(),
            websites: Mutex::default(),
            ignore_robots: plan.ignore_robots.clone(),
            folder: folder.to_owned(),
            runner: self,
        });
        let places = Arc::new(Semaphore::new(AT_ONCE));
        let mut tasks = JoinSet::new();
        for (i, page) in plan.pages.iter().cloned().enumerate() {
            let (run, places) = (run.clone(), places.clone());
            tasks.spawn(async move {
                // the website first, so that a page that waits for its turn doesn't take a place from others
                let website = run.website(&page.url);
                let _turn = website.acquire_owned().await;
                let _place = places.acquire_owned().await;
                let report = run.page(&page).await;
                tokio::time::sleep(PAUSE).await;
                (i, report)
            });
        }
        let mut reports: Vec<_> = plan.pages.iter().map(|p| PageReport { name: p.name.clone(), url: p.url.clone(), ..Default::default() }).collect();
        while let Some(done) = tasks.join_next().await {
            let (i, r) = done.map_err(|e| format!("a page ended with a bug in the runner: {e}"))?;
            reports[i] = r;
        }
        Ok(Report { pages: reports, sandbox: run.sandbox })
    }
}

struct Run {
    runner: Runner,
    /// The current one. A page that ends Chrome doesn't take the others with it.
    browser: tokio::sync::Mutex<Arc<Browser>>,
    proxy: Arc<Proxy>,
    robots: Robots,
    websites: Mutex<HashMap<String, Arc<Semaphore>>>,
    ignore_robots: Vec<String>,
    folder: PathBuf,
    sandbox: bool,
}

impl Run {
    fn website(&self, url: &str) -> Arc<Semaphore> {
        let host = url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default();
        lock(&self.websites).entry(host).or_insert_with(|| Arc::new(Semaphore::new(AT_ONCE_PER_WEBSITE))).clone()
    }

    async fn browser(&self) -> Result<Arc<Browser>> {
        let mut b = self.browser.lock().await;
        if b.cdp.is_closed() {
            *b = Arc::new(Browser::start(&self.runner.chrome, self.proxy.address).await?);
        }
        Ok(b.clone())
    }

    async fn page(&self, page: &Page) -> PageReport {
        let mut w = Work { run: self, page, report: PageReport { name: page.name.clone(), url: page.url.clone(), ..Default::default() }, step: None, files: 0, user_agent: String::new() };
        let limit = Duration::from_secs(page.timeout.unwrap_or(PAGE_TIMEOUT).into());
        let mut tab = None;
        let done = match tokio::time::timeout(limit, w.steps(&mut tab)).await {
            Ok(r) => r,
            Err(_) => Err(Fail::new(FailureKind::TimedOut, format!("the page took longer than {} seconds", limit.as_secs()))),
        };
        if let Some(tab) = &tab {
            // a page that hangs doesn't answer to this either
            let _ = tokio::time::timeout(Duration::from_secs(5), w.finish(tab, done.is_err())).await;
        }
        w.report.error = done.err().map(|e| e.at(w.step));
        self.clean(w.report)
    }

    /// A page may show what was typed into it.
    fn clean(&self, mut r: PageReport) -> PageReport {
        self.hide(&mut r.url);
        self.hide(&mut r.title);
        r.data.values_mut().for_each(|v| self.hide_in(v));
        for f in &mut r.files {
            f.original.iter_mut().for_each(|n| self.hide(n));
        }
        if let Some(e) = &mut r.error {
            self.hide(&mut e.message);
        }
        r
    }

    fn hide_in(&self, v: &mut Value) {
        match v {
            Value::String(s) => self.hide(s),
            Value::Array(a) => a.iter_mut().for_each(|v| self.hide_in(v)),
            Value::Object(o) => o.values_mut().for_each(|v| self.hide_in(v)),
            _ => {}
        }
    }

    fn hide(&self, s: &mut String) {
        for secret in self.runner.secrets.values().filter(|s| !s.value.is_empty()) {
            let in_address: String = url::form_urlencoded::byte_serialize(secret.value.as_bytes()).collect();
            for v in [&secret.value, &in_address] {
                if s.contains(v.as_str()) {
                    *s = s.replace(v.as_str(), HIDDEN);
                }
            }
        }
    }
}

struct Work<'a> {
    run: &'a Run,
    page: &'a Page,
    report: PageReport,
    step: Option<usize>,
    files: usize,
    user_agent: String,
}

impl Work<'_> {
    async fn steps(&mut self, place: &mut Option<Tab>) -> Result<()> {
        let browser = self.run.browser().await?;
        let contact = self.run.runner.contact.as_ref().map(|c| format!(" (+{c})")).unwrap_or_default();
        self.user_agent = format!("{} Picchio/{}{contact}", browser.user_agent, env!("CARGO_PKG_VERSION"));
        let tab = &*place.insert(Tab::new(browser.clone(), self.run.proxy.clone(), &self.user_agent).await?);
        self.open(&browser, tab, &self.page.url).await?;
        for (i, step) in self.page.steps.iter().enumerate() {
            self.step = Some(i);
            self.one(&browser, tab, step).await?;
        }
        Ok(())
    }

    async fn may_open(&mut self, browser: &Arc<Browser>, url: &str) -> Result<()> {
        let host = url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default();
        let ignore = self.run.ignore_robots.iter().any(|w| belongs_to(&host, w));
        match self.run.robots.allow(browser, &self.run.proxy, &self.user_agent, url).await {
            Ok(true) => Ok(()),
            Err(e) if !ignore || e.kind == FailureKind::NotAllowed => Err(e),
            _ if ignore => {
                self.report.ignored_robots = true;
                Ok(())
            }
            _ => Err(Fail::new(FailureKind::NotAllowed, "the website's `robots.txt` forbids this page")),
        }
    }

    async fn open(&mut self, browser: &Arc<Browser>, tab: &Tab, url: &str) -> Result<()> {
        self.may_open(browser, url).await?;
        let status = tab.go(url).await?;
        if status >= 400 {
            return Err(Fail::new(FailureKind::Unreachable, format!("the website answered with error {status}")));
        }
        let arrived = tab.url().await?;
        if arrived != url {
            self.may_open(browser, &arrived).await?;
        }
        Ok(())
    }

    async fn one(&mut self, browser: &Arc<Browser>, tab: &Tab, step: &Step) -> Result<()> {
        match step {
            Step::Open(url) => self.open(browser, tab, url).await?,
            Step::Back => tab.back().await?,
            Step::Scroll(times) => tab.scroll(*times).await?,
            Step::WaitFor(what) => tab.wait_for(what).await?,
            Step::Click(what) => tab.click(what).await?,
            Step::Fill { into, value: Input::Text(t) } => tab.fill(into, t, None).await?,
            Step::Fill { into, value: Input::Secret(name) } => self.fill_secret(tab, into, name).await?,
            Step::Select { from, option } => tab.select(from, option).await?,
            Step::Press(key) => tab.press(key).await?,
            Step::Text => self.keep("text", tab.text().await?),
            Step::Links => self.keep("links", tab.links().await?),
            Step::Read(max) => self.keep("markdown", tab.markdown(*max).await?),
            Step::Extract(f) => self.keep(&f.name, tab.extract(f).await?),
            Step::Each { of, fields, next } => self.each(browser, tab, of, fields, next.as_ref()).await?,
            Step::Screenshot(full) => {
                let b = tab.screenshot(*full).await?;
                self.save(FileKind::Screenshot, "png", &b)?;
            }
            Step::Pdf => {
                let b = tab.pdf().await?;
                self.save(FileKind::Pdf, "pdf", &b)?;
            }
            Step::Download(what) => {
                let name = self.file_name("bin");
                let (original, size) = tab.download(what, &self.run.folder.join(&name), MAX_FILE).await?;
                self.report.files.push(FileReport { name, kind: FileKind::Download, original: Some(original), size });
            }
        }
        Ok(())
    }

    fn keep(&mut self, name: &str, v: Value) {
        self.report.data.insert(name.to_owned(), v);
    }

    async fn fill_secret(&self, tab: &Tab, into: &picchio::Find, name: &str) -> Result<()> {
        let no = |why: String| Fail::new(FailureKind::NotAllowed, why);
        let secret = self.run.runner.secrets.get(name).ok_or_else(|| no(format!("there is no secret `{name}`")))?;
        // of the page, or of the frame that has the field
        let check = |address: &str| {
            let url = url::Url::parse(address).map_err(|_| no("the page has no address".into()))?;
            let host = url.host_str().unwrap_or_default();
            if !belongs_to(host, &secret.only_on) {
                return Err(no(format!("the secret `{name}` is only for {}, but the field is on {host}", secret.only_on)));
            }
            if url.scheme() != "https" && !self.run.runner.rules.is_test_website(host) {
                return Err(no(format!("the secret `{name}` is only typed into pages with https")));
            }
            Ok(host.to_owned())
        };
        tab.fill(into, &secret.value, Some(&check)).await
    }

    async fn each(&mut self, browser: &Arc<Browser>, tab: &Tab, of: &picchio::Find, fields: &[picchio::Field], next: Option<&picchio::Next>) -> Result<()> {
        let io = |e: std::io::Error| Fail::crashed(format!("write the list: {e}"));
        let name = format!("{}.jsonl", self.page.name);
        let mut file = std::fs::File::create(self.run.folder.join(&name)).map_err(io)?;
        let place = self.report.files.len();
        self.report.files.push(FileReport { name, kind: FileKind::Items, original: None, size: 0 });
        let mut before: Option<Value> = None;
        for turn in 0..=next.map_or(0, |n| n.times) {
            if let (Some(n), true) = (next, turn > 0) {
                if !tab.has_next(&n.click).await? {
                    break;
                }
                let from = tab.url().await?;
                tab.click(&n.click).await?;
                let to = tab.url().await?;
                if to != from {
                    self.may_open(browser, &to).await?;
                    before = None;
                }
            }
            let mut items = tab.items(of, fields, before.as_ref(), MAX_ITEMS).await?;
            before = Some(items.clone());
            self.run.hide_in(&mut items);
            let mut lines = Vec::new();
            let rows = items.as_array().map(Vec::as_slice).unwrap_or_default();
            for r in rows {
                lines.extend_from_slice(r.to_string().as_bytes());
                lines.push(b'\n');
            }
            file.write_all(&lines).map_err(io)?;
            // after each page, so that an error later keeps what is there
            self.report.files[place].size += lines.len() as u64;
            *self.report.items.get_or_insert(0) += rows.len() as u64;
            if self.report.files[place].size > MAX_FILE {
                return Err(Fail::new(FailureKind::TooLarge, "the list is larger than 100 MB"));
            }
        }
        Ok(())
    }

    /// Page names have no dots, so the files of two pages never have the same name.
    fn file_name(&mut self, ending: &str) -> String {
        self.files += 1;
        format!("{}.{}.{ending}", self.page.name, self.files)
    }

    fn save(&mut self, kind: FileKind, ending: &str, bytes: &[u8]) -> Result<()> {
        let name = self.file_name(ending);
        std::fs::write(self.run.folder.join(&name), bytes).map_err(|e| Fail::crashed(format!("save a file: {e}")))?;
        self.report.files.push(FileReport { name, kind, original: None, size: bytes.len() as u64 });
        Ok(())
    }

    async fn finish(&mut self, tab: &Tab, failed: bool) -> Result<()> {
        let url = tab.url().await?;
        if url != "about:blank" {
            self.report.url = url;
            self.report.title = tab.title().await?;
            if failed {
                let b = tab.screenshot(false).await?;
                self.save(FileKind::ErrorScreenshot, "png", &b)?;
            }
        }
        Ok(())
    }
}
