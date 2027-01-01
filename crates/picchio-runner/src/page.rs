//! One page of a run, in a browser profile of its own.

use crate::browser::Browser;
use crate::cdp::{lock, Event, Fail, Result};
use crate::proxy::Proxy;
use base64::Engine;
use picchio::{FailureKind, Field, Find};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::{sleep, Instant};

const LOOK: Duration = Duration::from_millis(100);
/// How long a step waits for its element.
const PATIENCE: Duration = Duration::from_secs(15);
/// How long a page may load before we work with what is there.
const LOADING: Duration = Duration::from_secs(20);
/// Some pages never stop asking their server.
const REQUESTS: Duration = Duration::from_secs(3);
const QUIET: Duration = Duration::from_millis(250);
const MAX_HEIGHT: f64 = 16_000.0;
const LIBRARY: &str = include_str!("page.js");

#[derive(Default)]
struct State {
    loading: bool,
    requests: HashSet<String>,
    changed: Option<Instant>,
    /// The last address of the page itself, also if it couldn't be opened.
    address: String,
    status: Option<i64>,
    crashed: bool,
    frames: HashSet<String>,
    downloads: Vec<Download>,
}

#[derive(Clone)]
struct Download {
    id: String,
    name: String,
    received: u64,
    /// `None` while it is running.
    done: Option<bool>,
}

pub struct Tab {
    browser: Arc<Browser>,
    proxy: Arc<Proxy>,
    context: String,
    session: String,
    frame: String,
    state: Arc<Mutex<State>>,
}

impl Drop for Tab {
    fn drop(&mut self) {
        self.browser.cdp.tell(None, "Target.disposeBrowserContext", json!({ "browserContextId": self.context }));
    }
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

fn host_of(url: &str) -> String {
    url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default()
}

impl Tab {
    pub async fn new(browser: Arc<Browser>, proxy: Arc<Proxy>, user_agent: &str) -> Result<Tab> {
        let cdp = browser.cdp.clone();
        let context = text(&cdp.ask(None, "Target.createBrowserContext", json!({ "disposeOnDetach": true })).await?["browserContextId"]);
        // from here on, `drop` cleans up
        let mut tab = Tab { browser, proxy, context, session: String::new(), frame: String::new(), state: Arc::default() };
        tab.allow_downloads(false).await?;
        tab.frame = text(&cdp.ask(None, "Target.createTarget", json!({ "url": "about:blank", "browserContextId": tab.context, "width": 1280, "height": 800 })).await?["targetId"]);
        tab.session = text(&cdp.ask(None, "Target.attachToTarget", json!({ "targetId": tab.frame, "flatten": true })).await?["sessionId"]);
        lock(&tab.state).frames.insert(tab.frame.clone());

        let mut events = cdp.listen(&tab.session);
        let (state, session, frame, context) = (tab.state.clone(), tab.session.clone(), tab.frame.clone(), tab.context.clone());
        let c = cdp.clone();
        // ends when Chrome or the page is gone
        tokio::spawn(async move {
            while let Some(e) = events.recv().await {
                match e.method.as_str() {
                    // the click that leads to a question was asked for; there is no answer to a prompt
                    "Page.javascriptDialogOpening" => c.tell(Some(&session), "Page.handleJavaScriptDialog", json!({ "accept": e.params["type"] != "prompt" })),
                    "Target.targetCreated" => {
                        let t = &e.params["targetInfo"];
                        if t["browserContextId"] == context.as_str() && t["type"] == "page" && t["targetId"] != frame.as_str() {
                            c.tell(None, "Target.closeTarget", json!({ "targetId": t["targetId"] }));
                        }
                    }
                    "Target.targetDestroyed" if e.params["targetId"] == frame.as_str() => return,
                    _ => lock(&state).follow(&e, &frame),
                }
            }
        });
        for (method, params) in [
            ("Page.enable", json!({})),
            ("Network.enable", json!({ "maxTotalBufferSize": 0, "maxResourceBufferSize": 0 })),
            ("Inspector.enable", json!({})),
            ("Emulation.setFocusEmulationEnabled", json!({ "enabled": true })),
            ("Emulation.setUserAgentOverride", json!({ "userAgent": user_agent })),
        ] {
            tab.ask(method, params).await?;
        }
        Ok(tab)
    }

    async fn ask(&self, method: &str, params: Value) -> Result<Value> {
        self.browser.cdp.ask(Some(&self.session), method, params).await.map_err(|e| match lock(&self.state).crashed {
            true => Fail::crashed("the page crashed"),
            false => e,
        })
    }

    async fn allow_downloads(&self, yes: bool) -> Result<()> {
        let mut p = json!({ "behavior": "deny", "browserContextId": self.context, "eventsEnabled": true });
        if yes {
            p["behavior"] = "allowAndName".into();
            p["downloadPath"] = self.browser.downloads().to_string_lossy().into();
        }
        self.browser.cdp.ask(None, "Browser.setDownloadBehavior", p).await.map(drop)
    }

    /// Calls a function of `page.js`. A navigation in between is no error: the next page is asked then.
    async fn call(&self, function: &str, args: Value) -> Result<Value> {
        self.call_on(function, args, None).await
    }

    async fn call_on(&self, function: &str, args: Value, only_on: Option<&str>) -> Result<Value> {
        for _ in 0..50 {
            if lock(&self.state).crashed {
                return Err(Fail::crashed("the page crashed"));
            }
            // returns the same world as long as the page is the same
            let world = match self.ask("Page.createIsolatedWorld", json!({ "frameId": self.frame, "worldName": "picchio" })).await {
                Ok(w) => w["executionContextId"].clone(),
                Err(e) if e.kind == FailureKind::Crashed && !self.browser.cdp.is_closed() => {
                    sleep(LOOK).await;
                    continue;
                }
                Err(e) => return Err(e),
            };
            if let Some(host) = only_on {
                if host_of(&self.url().await?) != host {
                    return Err(Fail::new(FailureKind::NotAllowed, "the page has changed to another website"));
                }
            }
            let mut answer = self.evaluate(&world, function, &args).await;
            if matches!(&answer, Ok(v) if v["result"]["value"] == "no library") {
                let _ = self.ask("Runtime.evaluate", json!({ "contextId": world, "expression": LIBRARY })).await;
                answer = self.evaluate(&world, function, &args).await;
            }
            let v = match answer {
                Ok(v) if v["result"]["value"] != "no library" => v,
                Err(e) if e.kind != FailureKind::Crashed || self.browser.cdp.is_closed() => return Err(e),
                _ => {
                    sleep(LOOK).await;
                    continue;
                }
            };
            if let Some(e) = v.get("exceptionDetails") {
                let m = e["exception"]["description"].as_str().or(e["text"].as_str()).unwrap_or("a step failed");
                return Err(Fail::new(FailureKind::Invalid, m.lines().next().unwrap_or_default().chars().take(300).collect::<String>()));
            }
            return Ok(v["result"]["value"].clone());
        }
        Err(Fail::crashed("the page can't be read"))
    }

    async fn evaluate(&self, world: &Value, function: &str, args: &Value) -> Result<Value> {
        self.ask(
            "Runtime.callFunctionOn",
            json!({
                "executionContextId": world,
                "functionDeclaration": "(f, args) => globalThis.P ? (P[f](...args) ?? null) : 'no library'",
                "arguments": [{ "value": function }, { "value": args }],
                "returnByValue": true,
                "userGesture": false,
            }),
        )
        .await
    }

    async fn tree(&self) -> Result<Value> {
        Ok(self.ask("Page.getFrameTree", json!({})).await?["frameTree"]["frame"].take())
    }

    pub async fn url(&self) -> Result<String> {
        let f = self.tree().await?;
        Ok(text(f.get("unreachableUrl").unwrap_or(&f["url"])))
    }

    pub async fn title(&self) -> Result<String> {
        let t = self.browser.cdp.ask(None, "Target.getTargetInfo", json!({ "targetId": self.frame })).await?;
        Ok(text(&t["targetInfo"]["title"]).chars().take(1000).collect())
    }

    /// Returns the status of the answer, which may be an error.
    pub async fn go(&self, url: &str) -> Result<i64> {
        {
            let mut s = lock(&self.state);
            (s.status, s.address) = (None, url.to_owned());
        }
        let answer = self.ask("Page.navigate", json!({ "url": url })).await?;
        if let Some(e) = answer["errorText"].as_str().filter(|e| !e.is_empty()) {
            self.refusal()?;
            if self.proxy.is_full() {
                return Err(Fail::new(FailureKind::TooLarge, "the run has received too much"));
            }
            return Err(match e {
                "net::ERR_ABORTED" => Fail::new(FailureKind::Invalid, "this address is a file or has no content; a file needs `download`"),
                e => Fail::new(FailureKind::Unreachable, format!("the website can't be reached: {}", e.trim_start_matches("net::"))),
            });
        }
        self.settle().await?;
        self.refusal()?;
        Ok(lock(&self.state).status.unwrap_or(200))
    }

    /// An error if the proxy didn't let the page through.
    fn refusal(&self) -> Result<()> {
        let s = lock(&self.state);
        match self.proxy.refusal(&host_of(&s.address)) {
            // a website may also answer 403 itself, but then there is no refusal
            Some(why) if s.status.is_none_or(|c| c == 403) => Err(Fail::new(FailureKind::NotAllowed, why)),
            _ => Ok(()),
        }
    }

    /// Waits until the page has loaded and is quiet, but not forever.
    pub async fn settle(&self) -> Result<()> {
        let begun = Instant::now();
        let mut loaded = None;
        sleep(QUIET / 2).await;
        loop {
            {
                let s = lock(&self.state);
                if s.crashed {
                    return Err(Fail::crashed("the page crashed"));
                }
                match s.loading {
                    true => loaded = None,
                    false => loaded = loaded.or(Some(Instant::now())),
                }
                let quiet = s.requests.is_empty() && s.changed.is_none_or(|c| c.elapsed() >= QUIET);
                if loaded.is_some_and(|l| quiet || l.elapsed() > REQUESTS) || begun.elapsed() > LOADING {
                    return Ok(());
                }
            }
            if self.browser.cdp.is_closed() {
                return Err(Fail::crashed("Chrome has ended"));
            }
            sleep(LOOK / 2).await;
        }
    }

    /// After a step that may have led to another page.
    async fn arrive(&self) -> Result<()> {
        self.settle().await?;
        self.refusal()?;
        match self.tree().await?.get("unreachableUrl") {
            Some(u) => Err(Fail::new(FailureKind::Unreachable, format!("{} can't be reached", host_of(&text(u))))),
            None => Ok(()),
        }
    }

    pub async fn back(&self) -> Result<()> {
        let h = self.ask("Page.getNavigationHistory", json!({})).await?;
        // the first entry is the empty page we began with
        let before = h["currentIndex"].as_u64().filter(|i| *i > 1).map(|i| &h["entries"][i as usize - 1]["id"]);
        let id = before.ok_or_else(|| Fail::new(FailureKind::Invalid, "there is no page before this one"))?;
        self.ask("Page.navigateToHistoryEntry", json!({ "entryId": id })).await?;
        self.arrive().await
    }

    pub async fn scroll(&self, times: u32) -> Result<()> {
        for _ in 0..times {
            let before = self.call("height", json!([])).await?;
            self.call("down", json!([])).await?;
            self.settle().await?;
            // the page may first show that it is loading
            let until = Instant::now() + Duration::from_secs(1);
            while self.call("height", json!([])).await? == before {
                if Instant::now() > until {
                    return Ok(());
                }
                sleep(LOOK).await;
            }
        }
        Ok(())
    }

    /// Repeats a function until it finds its element in a usable state.
    async fn until_ok(&self, function: &str, args: Value, what: &(dyn std::fmt::Display + Sync), only_on: Option<&str>) -> Result<Value> {
        let end = Instant::now() + PATIENCE;
        loop {
            let v = self.call_on(function, args.clone(), only_on).await?;
            let state = v["state"].as_str().unwrap_or("none");
            if state == "ok" {
                return Ok(v);
            }
            if Instant::now() > end {
                return Err(match state {
                    "none" => Fail::new(FailureKind::NotFound, format!("{what} isn't there")),
                    "many" => Fail::new(FailureKind::Ambiguous, format!("{} elements fit {what}", v["count"])),
                    "disabled" => Fail::new(FailureKind::TimedOut, format!("{what} can't be used")),
                    "covered" => Fail::new(FailureKind::TimedOut, format!("something lies on top of {what}")),
                    _ => Fail::new(FailureKind::TimedOut, format!("{what} doesn't stop moving")),
                });
            }
            sleep(LOOK).await;
        }
    }

    pub async fn wait_for(&self, what: &Find) -> Result<()> {
        let end = Instant::now() + PATIENCE;
        while self.call("has", json!([what])).await? != true {
            if Instant::now() > end {
                return Err(Fail::new(FailureKind::NotFound, format!("{what} isn't there")));
            }
            sleep(LOOK).await;
        }
        Ok(())
    }

    async fn press_mouse(&self, what: &Find) -> Result<()> {
        let p = self.until_ok("point", json!([what]), what, None).await?;
        for (kind, buttons) in [("mouseMoved", 0), ("mousePressed", 1), ("mouseReleased", 0)] {
            let button = if kind == "mouseMoved" { "none" } else { "left" };
            self.ask("Input.dispatchMouseEvent", json!({ "type": kind, "x": p["x"], "y": p["y"], "button": button, "buttons": buttons, "clickCount": 1 })).await?;
        }
        Ok(())
    }

    pub async fn click(&self, what: &Find) -> Result<()> {
        self.press_mouse(what).await?;
        self.arrive().await
    }

    /// `only_on` is the website that the page must be on, for a secret.
    pub async fn fill(&self, into: &Find, value: &str, only_on: Option<&str>) -> Result<()> {
        self.until_ok("fill", json!([into, value, only_on.is_some(), only_on]), into, only_on).await.map(drop)
    }

    pub async fn select(&self, from: &Find, option: &str) -> Result<()> {
        self.until_ok("choose", json!([from, option]), &format!("the option \"{option}\" of {from}"), None).await?;
        self.arrive().await
    }

    pub async fn press(&self, key: &str) -> Result<()> {
        let (code, number, typed) = match key {
            "Enter" => ("Enter", 13, "\r"),
            "Tab" => ("Tab", 9, ""),
            "Escape" => ("Escape", 27, ""),
            "Backspace" => ("Backspace", 8, ""),
            "Delete" => ("Delete", 46, ""),
            "Space" => ("Space", 32, " "),
            "ArrowLeft" => ("ArrowLeft", 37, ""),
            "ArrowUp" => ("ArrowUp", 38, ""),
            "ArrowRight" => ("ArrowRight", 39, ""),
            "ArrowDown" => ("ArrowDown", 40, ""),
            "PageUp" => ("PageUp", 33, ""),
            "PageDown" => ("PageDown", 34, ""),
            "Home" => ("Home", 36, ""),
            "End" => ("End", 35, ""),
            _ => return Err(Fail::new(FailureKind::Invalid, format!("there is no key `{key}`"))),
        };
        let name = if key == "Space" { " " } else { key };
        let down = if typed.is_empty() { "rawKeyDown" } else { "keyDown" };
        for kind in [down, "keyUp"] {
            let mut p = json!({ "type": kind, "key": name, "code": code, "windowsVirtualKeyCode": number });
            if kind == "keyDown" {
                p["text"] = typed.into();
            }
            self.ask("Input.dispatchKeyEvent", p).await?;
        }
        self.arrive().await
    }

    pub async fn text(&self) -> Result<Value> {
        self.call("text", json!([])).await
    }
    pub async fn links(&self) -> Result<Value> {
        self.call("links", json!([])).await
    }
    pub async fn markdown(&self, max: u32) -> Result<Value> {
        self.call("markdown", json!([max])).await
    }

    pub async fn extract(&self, f: &Field) -> Result<Value> {
        let end = Instant::now() + PATIENCE;
        loop {
            let v = self.call("extract", json!([f])).await?;
            if !v.is_null() || f.optional {
                return Ok(v);
            }
            if Instant::now() > end {
                return Err(missing(f));
            }
            sleep(LOOK).await;
        }
    }

    /// The objects of a list, which has at least one, and is not `before`, the list of the page before.
    pub async fn items(&self, of: &Find, fields: &[Field], before: Option<&Value>, max: usize) -> Result<Value> {
        let end = Instant::now() + PATIENCE;
        loop {
            let v = self.call("items", json!([of, fields, max])).await?;
            let rows = v.as_array().map(Vec::as_slice).unwrap_or_default();
            let gap = fields.iter().find(|f| !f.optional && rows.iter().any(|r| r[&f.name].is_null()));
            let same = before == Some(&v);
            if !rows.is_empty() && gap.is_none() && !same {
                return Ok(v);
            }
            if Instant::now() > end {
                return Err(match gap {
                    _ if rows.is_empty() => Fail::new(FailureKind::NotFound, format!("{of} isn't there")),
                    _ if same => Fail::new(FailureKind::TimedOut, "the next page of the list didn't come"),
                    Some(f) => missing(f),
                    None => Fail::crashed("the list can't be read"),
                });
            }
            sleep(LOOK).await;
        }
    }

    /// Whether there is a next page that can be clicked, without waiting for it.
    pub async fn has_next(&self, next: &Find) -> Result<bool> {
        let mut v = self.call("point", json!([next])).await?;
        if v["state"] == "moving" {
            v = self.call("point", json!([next])).await?;
        }
        Ok(!matches!(v["state"].as_str(), Some("none" | "disabled")))
    }

    pub async fn screenshot(&self, full: bool) -> Result<Vec<u8>> {
        let mut p = json!({ "format": "png" });
        if full {
            let m = self.ask("Page.getLayoutMetrics", json!({})).await?;
            let size = |k: &str| m["cssContentSize"][k].as_f64().unwrap_or(1.0).max(1.0);
            p["captureBeyondViewport"] = true.into();
            p["clip"] = json!({ "x": 0, "y": 0, "width": size("width").min(4000.0), "height": size("height").min(MAX_HEIGHT), "scale": 1 });
        }
        self.picture("Page.captureScreenshot", p).await
    }

    pub async fn pdf(&self) -> Result<Vec<u8>> {
        self.picture("Page.printToPDF", json!({ "printBackground": true, "preferCSSPageSize": true })).await
    }

    async fn picture(&self, method: &str, params: Value) -> Result<Vec<u8>> {
        // no picture if the passwords can't be hidden
        self.call("hide", json!([])).await?;
        let taken = self.ask(method, params).await;
        let _ = self.call("show", json!([])).await;
        base64::engine::general_purpose::STANDARD.decode(taken?["data"].as_str().unwrap_or_default()).map_err(|_| Fail::crashed("the picture can't be read"))
    }

    /// Returns the name that the website gave the file, and its size.
    pub async fn download(&self, what: &Find, to: &Path, max: u64) -> Result<(String, u64)> {
        self.allow_downloads(true).await?;
        let r = self.wait_for_download(what, max).await;
        self.allow_downloads(false).await?;
        let d = r?;
        Ok((d.name.chars().filter(|c| !c.is_control()).take(200).collect(), self.browser.take_download(&d.id, to, max)?))
    }

    async fn wait_for_download(&self, what: &Find, max: u64) -> Result<Download> {
        let known = lock(&self.state).downloads.len();
        self.press_mouse(what).await?;
        let begin = Instant::now() + PATIENCE;
        loop {
            let d = lock(&self.state).downloads.get(known).cloned();
            match d {
                Some(d) if d.received > max => {
                    self.browser.cdp.tell(None, "Browser.cancelDownload", json!({ "guid": d.id, "browserContextId": self.context }));
                    return Err(Fail::new(FailureKind::TooLarge, format!("the download is larger than {} MB", max >> 20)));
                }
                Some(d) if d.done == Some(true) => return Ok(d),
                Some(d) if d.done == Some(false) => return Err(Fail::new(FailureKind::Unreachable, "the download was interrupted")),
                None if Instant::now() > begin => {
                    self.refusal()?;
                    return Err(Fail::new(FailureKind::NotFound, format!("{what} didn't start a download")));
                }
                _ if self.browser.cdp.is_closed() => return Err(Fail::crashed("Chrome has ended")),
                _ => sleep(LOOK).await,
            }
        }
    }
}

fn missing(f: &Field) -> Fail {
    Fail::new(FailureKind::NotFound, format!("`{}` is missing: {} isn't there or is empty", f.name, f.from))
}

impl State {
    fn follow(&mut self, e: &Event, main: &str) {
        let p = &e.params;
        let is_main = p["frameId"] == main;
        match e.method.as_str() {
            "Page.frameStartedLoading" | "Page.frameStartedNavigating" if is_main => self.loading = true,
            "Page.frameStoppedLoading" if is_main => self.loading = false,
            "Page.frameAttached" => drop(self.frames.insert(text(&p["frameId"]))),
            "Page.frameNavigated" if p["frame"]["id"] == main => self.requests.clear(),
            "Network.requestWillBeSent" => {
                self.requests.insert(text(&p["requestId"]));
                self.changed = Some(Instant::now());
                if is_main && p["type"] == "Document" {
                    (self.address, self.status) = (text(&p["request"]["url"]), None);
                }
            }
            "Network.responseReceived" if is_main && p["type"] == "Document" => self.status = p["response"]["status"].as_i64(),
            "Network.loadingFinished" | "Network.loadingFailed" => {
                self.requests.remove(p["requestId"].as_str().unwrap_or_default());
                self.changed = Some(Instant::now());
            }
            "Inspector.targetCrashed" => self.crashed = true,
            "Browser.downloadWillBegin" if self.frames.contains(p["frameId"].as_str().unwrap_or_default()) => {
                self.downloads.push(Download { id: text(&p["guid"]), name: text(&p["suggestedFilename"]), received: 0, done: None });
            }
            "Browser.downloadProgress" => {
                if let Some(d) = self.downloads.iter_mut().find(|d| p["guid"] == d.id.as_str()) {
                    d.received = p["receivedBytes"].as_f64().unwrap_or(0.0) as u64;
                    d.done = match p["state"].as_str() {
                        Some("completed") => Some(true),
                        Some("canceled") => Some(false),
                        _ => None,
                    };
                }
            }
            _ => {}
        }
    }
}
