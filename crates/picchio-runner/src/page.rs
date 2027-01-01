//! One page of a run, in a browser profile of its own.

use crate::browser::Browser;
use crate::cdp::{lock, Cdp, Event, Fail, Result};
use crate::proxy::Proxy;
use base64::Engine;
use picchio::{FailureKind, Field, Find};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout, Instant};

const LOOK: Duration = Duration::from_millis(100);
/// How long a step waits for its element.
const PATIENCE: Duration = Duration::from_secs(15);
/// How long a page may load before we work with what is there.
const LOADING: Duration = Duration::from_secs(20);
/// Some pages never stop asking their server.
const REQUESTS: Duration = Duration::from_secs(3);
const QUIET: Duration = Duration::from_millis(250);
/// How many frames are searched. Pages with advertisements have many.
const MAX_FRAMES: usize = 20;
const PICTURE: Duration = Duration::from_secs(15);
const ANSWER: Duration = Duration::from_secs(10);
const INPUT: Duration = Duration::from_secs(5);
const MAX_HEIGHT: f64 = 16_000.0;
const LIBRARY: &str = include_str!("page.js");

#[derive(Default)]
struct State {
    loading: bool,
    /// With their session.
    requests: HashSet<(String, String)>,
    changed: Option<Instant>,
    /// The last address of the page itself, also if it couldn't be opened.
    address: String,
    status: Option<i64>,
    crashed: bool,
    frames: HashSet<String>,
    /// Frames of other websites run in processes of their own: the session of each, and the one around it.
    others: HashMap<String, (String, String)>,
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

/// The page itself, or a frame in it.
#[derive(Clone, PartialEq)]
struct Frame {
    id: String,
    session: String,
    url: String,
    /// The frame around it, and the session that knows the element there.
    around: Option<(Box<Frame>, String)>,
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

        tokio::spawn(watch(cdp.clone(), tab.session.clone(), tab.frame.clone(), tab.context.clone(), user_agent.to_owned(), tab.state.clone()));
        for (method, params) in [
            ("Inspector.enable", json!({})),
            ("Emulation.setFocusEmulationEnabled", json!({ "enabled": true })),
        ]
        .into_iter()
        .chain(prepare(user_agent))
        {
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

    /// Calls a function of `page.js` on the page itself. A navigation in between is no error: the next page is asked then.
    async fn call(&self, function: &str, args: Value) -> Result<Value> {
        let page = self.page();
        for _ in 0..50 {
            if let Some(v) = self.call_in(&page, function, &args, false).await? {
                return Ok(v);
            }
            sleep(LOOK).await;
        }
        Err(Fail::crashed("the page can't be read"))
    }

    fn page(&self) -> Frame {
        Frame { id: self.frame.clone(), session: self.session.clone(), url: String::new(), around: None }
    }

    /// `None` if the frame is changing or gone. With `same`, it must still show the address it had.
    async fn call_in(&self, f: &Frame, function: &str, args: &Value, same: bool) -> Result<Option<Value>> {
        let Some(world) = self.world(f).await? else { return Ok(None) };
        if same && self.frames_of(&f.session, None).await?.iter().find(|g| g.id == f.id).is_none_or(|g| g.url != f.url) {
            return Ok(None);
        }
        self.run_in(f, &world, function, &[json!({ "value": args })], "(f, args) => globalThis.P ? (P[f](...args) ?? null) : 'no library'").await
    }

    /// Chrome's errors about a frame that is changing become `None`.
    async fn ask_frame(&self, session: &str, method: &str, params: Value) -> Result<Option<Value>> {
        if lock(&self.state).crashed {
            return Err(Fail::crashed("the page crashed"));
        }
        // Chrome may lose a question while a page changes. All of them can be asked again.
        let Ok(answer) = timeout(ANSWER, self.browser.cdp.ask(Some(session), method, params)).await else { return Ok(None) };
        match answer {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.kind == FailureKind::Crashed && !self.browser.cdp.is_closed() => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Where our functions live in a frame. It is the same one as long as the frame shows the same page.
    async fn world(&self, f: &Frame) -> Result<Option<Value>> {
        let w = self.ask_frame(&f.session, "Page.createIsolatedWorld", json!({ "frameId": f.id, "worldName": "picchio" })).await?;
        Ok(w.map(|w| w["executionContextId"].clone()))
    }

    async fn run_in(&self, f: &Frame, world: &Value, function: &str, args: &[Value], how: &str) -> Result<Option<Value>> {
        let all: Vec<_> = std::iter::once(json!({ "value": function })).chain(args.iter().cloned()).collect();
        let call = json!({ "executionContextId": world, "functionDeclaration": how, "arguments": all, "returnByValue": true, "awaitPromise": true, "userGesture": false });
        for _ in 0..2 {
            let Some(v) = self.ask_frame(&f.session, "Runtime.callFunctionOn", call.clone()).await? else { return Ok(None) };
            if let Some(e) = v.get("exceptionDetails") {
                let m = e["exception"]["description"].as_str().or(e["text"].as_str()).unwrap_or("a step failed");
                return Err(Fail::new(FailureKind::Invalid, m.lines().next().unwrap_or_default().chars().take(300).collect::<String>()));
            }
            if v["result"]["value"] != "no library" {
                return Ok(Some(v["result"]["value"].clone()));
            }
            self.ask_frame(&f.session, "Runtime.evaluate", json!({ "contextId": world, "expression": LIBRARY })).await?;
        }
        Ok(None)
    }

    /// All frames of a session. The first is its own; `around` is what lies around that.
    async fn frames_of(&self, session: &str, around: Option<(Box<Frame>, String)>) -> Result<Vec<Frame>> {
        let Some(mut t) = self.ask_frame(session, "Page.getFrameTree", json!({})).await? else { return Ok(Vec::new()) };
        let mut out: Vec<Frame> = Vec::new();
        let mut todo = vec![(t["frameTree"].take(), around)];
        while let Some((mut node, around)) = todo.pop() {
            let f = Frame { id: text(&node["frame"]["id"]), session: session.to_owned(), url: text(&node["frame"]["url"]), around };
            if let Some(children) = node["childFrames"].as_array_mut() {
                todo.extend(children.iter_mut().map(|c| (c.take(), Some((Box::new(f.clone()), session.to_owned())))));
            }
            out.push(f);
        }
        Ok(out)
    }

    /// The page and all frames in it, also those of other websites. The page is the first.
    async fn frames(&self) -> Result<Vec<Frame>> {
        let mut all = self.frames_of(&self.session, None).await?;
        let mut others = lock(&self.state).others.clone();
        loop {
            // a frame can only be placed once the one around it is known
            let mut found = None;
            for (id, (session, parent)) in &others {
                let Some(mut t) = self.ask_frame(session, "Page.getFrameTree", json!({})).await? else { continue };
                let around = text(&t["frameTree"]["frame"]["parentId"].take());
                if let Some(a) = all.iter().find(|f| f.id == around).or(all.iter().find(|f| around.is_empty() && f.session == *parent)) {
                    found = Some((id.clone(), session.clone(), (Box::new(a.clone()), parent.clone())));
                    break;
                }
            }
            let Some((id, session, around)) = found else { return Ok(all) };
            others.remove(&id);
            all.extend(self.frames_of(&session, Some(around)).await?);
        }
    }

    /// Where the content of a frame begins in the window; `None` if it can't be seen. With a point in the frame, also
    /// whether that point is really the frame's, and not covered by the page around it.
    async fn place(&self, f: &Frame, point: Option<(f64, f64)>) -> Result<Option<(f64, f64, bool)>> {
        let (mut x, mut y, mut free, mut f) = (0.0, 0.0, true, f.clone());
        while let Some((around, session)) = f.around.take() {
            let Some(owner) = self.ask_frame(&session, "DOM.getFrameOwner", json!({ "frameId": f.id })).await? else { return Ok(None) };
            let Some(world) = self.world(&around).await? else { return Ok(None) };
            let Some(e) = self.ask_frame(&session, "DOM.resolveNode", json!({ "backendNodeId": owner["backendNodeId"], "executionContextId": world })).await? else { return Ok(None) };
            let e = json!({ "objectId": e["object"]["objectId"] });
            let how = "(f, e, ...more) => globalThis.P ? P[f](e, ...more) : 'no library'";
            let at = self.run_in(&around, &world, "frame", std::slice::from_ref(&e), how).await?;
            let (Some(left), Some(top)) = at.as_ref().map_or((None, None), |a| (a["x"].as_f64(), a["y"].as_f64())) else { return Ok(None) };
            (x, y) = (x + left, y + top);
            if let Some((px, py)) = point {
                free &= self.run_in(&around, &world, "onTop", &[e, json!({ "value": x + px }), json!({ "value": y + py })], how).await? == Some(true.into());
            }
            f = *around;
        }
        Ok(Some((x, y, free)))
    }

    /// Asks the page, and if it has nothing, its visible frames. Returns each answer that counts.
    async fn search(&self, function: &str, args: Value, counts: impl Fn(&Value) -> bool) -> Result<Vec<(Frame, Value)>> {
        let v = self.call(function, args.clone()).await?;
        if counts(&v) {
            return Ok(vec![(self.page(), v)]);
        }
        let mut out = Vec::new();
        for f in self.frames().await?.into_iter().skip(1).take(MAX_FRAMES) {
            match self.call_in(&f, function, &args, false).await? {
                Some(v) if counts(&v) && self.place(&f, None).await?.is_some() => out.push((f, v)),
                _ => {}
            }
        }
        Ok(out)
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

    /// Repeats a function until it finds its element in a usable state, on the page or in one of its frames. `check` may
    /// refuse the address of the frame.
    async fn until_ok(&self, function: &str, find: &Find, more: &[Value], what: &(dyn std::fmt::Display + Sync), check: Option<Check<'_>>) -> Result<Value> {
        let end = Instant::now() + PATIENCE;
        let mut before = None;
        loop {
            let found = self.search("look", json!([find]), |v| v["state"] != "none").await?;
            let mut v = match found.as_slice() {
                [] => json!({ "state": "none" }),
                [(f, _)] => self.use_in(f, function, find, more, check, &mut before).await?,
                l => json!({ "state": "many", "count": l.iter().map(|(_, v)| v["count"].as_u64().unwrap_or(1)).sum::<u64>() }),
            };
            let state = v["state"].as_str().unwrap_or("none");
            if state == "ok" {
                return Ok(v.take());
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

    async fn use_in(&self, f: &Frame, function: &str, find: &Find, more: &[Value], check: Option<Check<'_>>, before: &mut Option<(f64, f64)>) -> Result<Value> {
        let mut f = f.clone();
        let mut args = vec![json!(find)];
        args.extend_from_slice(more);
        if let Some(check) = check {
            if f.around.is_none() {
                f.url = self.url().await?;
            }
            args.push(check(&f.url)?.into());
        }
        let Some(mut v) = self.call_in(&f, function, &json!(args), check.is_some()).await? else { return Ok(Value::Null) };
        if function != "point" || v["state"] != "ok" || f.around.is_none() {
            return Ok(v);
        }
        // from the frame's own coordinates to those of the window
        let (x, y) = (v["x"].as_f64().unwrap_or_default(), v["y"].as_f64().unwrap_or_default());
        let Some((left, top, free)) = self.place(&f, Some((x, y))).await? else { return Ok(Value::Null) };
        let now = (left + x, top + y);
        if before.replace(now) != Some(now) {
            return Ok(json!({ "state": "moving" }));
        }
        if !free {
            return Ok(json!({ "state": "covered" }));
        }
        (v["x"], v["y"]) = (now.0.into(), now.1.into());
        Ok(v)
    }

    pub async fn wait_for(&self, what: &Find) -> Result<()> {
        let end = Instant::now() + PATIENCE;
        while self.search("has", json!([what]), |v| v == true).await?.is_empty() {
            if Instant::now() > end {
                return Err(Fail::new(FailureKind::NotFound, format!("{what} isn't there")));
            }
            sleep(LOOK).await;
        }
        Ok(())
    }

    async fn press_mouse(&self, what: &Find) -> Result<()> {
        let p = self.until_ok("point", what, &[], what, None).await?;
        for (kind, buttons) in [("mouseMoved", 0), ("mousePressed", 1), ("mouseReleased", 0)] {
            let button = if kind == "mouseMoved" { "none" } else { "left" };
            self.input("Input.dispatchMouseEvent", json!({ "type": kind, "x": p["x"], "y": p["y"], "button": button, "buttons": buttons, "clickCount": 1 })).await?;
        }
        Ok(())
    }

    pub async fn click(&self, what: &Find) -> Result<()> {
        self.press_mouse(what).await?;
        self.arrive().await
    }

    /// With `check`, the value is a secret: it returns the host of the address if the secret may be typed there.
    pub async fn fill(&self, into: &Find, value: &str, check: Option<Check<'_>>) -> Result<()> {
        self.until_ok("fill", into, &[value.into(), check.is_some().into()], into, check).await.map(drop)
    }

    pub async fn select(&self, from: &Find, option: &str) -> Result<()> {
        self.until_ok("choose", from, &[option.into()], &format!("the option \"{option}\" of {from}"), None).await?;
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
            self.input("Input.dispatchKeyEvent", p).await?;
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
            let v = self.search("extract", json!([f]), |v| !v.is_null()).await?.into_iter().next().map_or(Value::Null, |(_, v)| v);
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
            let found = self.search("items", json!([of, fields, max]), |v| v.as_array().is_some_and(|a| !a.is_empty())).await?;
            let v = found.into_iter().next().map_or(Value::Null, |(_, v)| v);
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
        Ok(self.search("look", json!([next]), |v| v["state"] != "none").await?.iter().any(|(_, v)| v["state"] != "disabled"))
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
        // no picture if the passwords can't be hidden, in every frame
        let end = Instant::now() + PATIENCE;
        let mut hidden: Vec<Frame> = Vec::new();
        loop {
            let waiting: Vec<_> = self.frames().await?.into_iter().filter(|f| !hidden.iter().any(|h| (&h.id, &h.session, &h.url) == (&f.id, &f.session, &f.url))).collect();
            if waiting.is_empty() && !hidden.is_empty() {
                break;
            }
            if Instant::now() > end {
                return Err(Fail::new(FailureKind::TimedOut, "the page doesn't stop changing, so passwords can't be hidden for a picture"));
            }
            for f in waiting {
                if self.call_in(&f, "hide", &json!([]), false).await?.is_some() {
                    hidden.push(f);
                }
            }
        }
        let taken = self.take(method, params, &hidden).await;
        for f in &hidden {
            let _ = self.call_in(f, "show", &json!([]), false).await;
        }
        base64::engine::general_purpose::STANDARD.decode(taken?["data"].as_str().unwrap_or_default()).map_err(|_| Fail::crashed("the picture can't be read"))
    }

    async fn take(&self, method: &str, params: Value, frames: &[Frame]) -> Result<Value> {
        if method == "Page.printToPDF" {
            return self.ask(method, params).await;
        }
        // now and then Chrome never answers, mostly if other pages are opened at the same moment
        for _ in 0..2 {
            let _front = self.browser.in_front.lock().await;
            if let Ok(r) = timeout(PICTURE, async {
                self.ask("Page.bringToFront", json!({})).await?;
                for f in frames {
                    self.call_in(f, "drawn", &json!([]), false).await?;
                }
                self.ask(method, params.clone()).await
            })
            .await
            {
                return r;
            }
        }
        Err(Fail::new(FailureKind::TimedOut, "Chrome doesn't draw the page"))
    }

    /// Mouse and keyboard. Chrome's answer only says that the page has dealt with it. If that takes long we go on, but never
    /// send it again: it may have had its effect.
    async fn input(&self, method: &str, params: Value) -> Result<()> {
        timeout(INPUT, self.ask(method, params)).await.unwrap_or(Ok(Value::Null)).map(drop)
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

/// Decides about an address, and returns its host.
pub type Check<'a> = &'a (dyn Fn(&str) -> Result<String> + Sync);

/// What every frame with a process of its own needs, like the page itself.
fn prepare(user_agent: &str) -> [(&'static str, Value); 5] {
    [
        ("Page.enable", json!({})),
        ("DOM.enable", json!({})),
        ("Network.enable", json!({ "maxTotalBufferSize": 0, "maxResourceBufferSize": 0 })),
        ("Emulation.setUserAgentOverride", json!({ "userAgent": user_agent })),
        ("Target.setAutoAttach", json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true, "filter": [{ "type": "iframe" }] })),
    ]
}

/// Follows what happens on a page, and in its frames of other websites. Ends when Chrome or the page is gone.
async fn watch(cdp: Cdp, main_session: String, main: String, context: String, user_agent: String, state: Arc<Mutex<State>>) {
    let (to, mut events) = mpsc::unbounded_channel();
    let listen = |session: &str| {
        let (mut from, to, session) = (cdp.listen(session, session == main_session), to.clone(), session.to_owned());
        tokio::spawn(async move {
            while let Some(e) = from.recv().await {
                if to.send((session.clone(), e)).is_err() {
                    return;
                }
            }
        });
    };
    listen(&main_session);
    while let Some((session, e)) = events.recv().await {
        let p = &e.params;
        match e.method.as_str() {
            // the click that leads to a question was asked for; there is no answer to a prompt
            "Page.javascriptDialogOpening" => cdp.tell(Some(&session), "Page.handleJavaScriptDialog", json!({ "accept": p["type"] != "prompt" })),
            "Target.targetCreated" => {
                let t = &p["targetInfo"];
                if t["browserContextId"] == context.as_str() && t["type"] == "page" && t["targetId"] != main.as_str() {
                    cdp.tell(None, "Target.closeTarget", json!({ "targetId": t["targetId"] }));
                }
            }
            // Chrome also tells every page about the tabs of the others, but not in its session
            "Target.attachedToTarget" if e.session.is_some() && p["targetInfo"]["type"] == "iframe" => {
                let child = text(&p["sessionId"]);
                listen(&child);
                lock(&state).others.insert(text(&p["targetInfo"]["targetId"]), (child.clone(), session));
                for (method, params) in prepare(&user_agent) {
                    cdp.tell(Some(&child), method, params);
                }
                cdp.tell(Some(&child), "Runtime.runIfWaitingForDebugger", json!({}));
            }
            "Target.detachedFromTarget" => {
                let (mut s, gone) = (lock(&state), text(&p["sessionId"]));
                s.others.retain(|_, (child, _)| *child != gone);
                s.requests.retain(|(session, _)| *session != gone);
            }
            "Target.targetDestroyed" if p["targetId"] == main.as_str() => return,
            _ => lock(&state).follow(&e, &session, &main, session == main_session),
        }
    }
}

fn missing(f: &Field) -> Fail {
    Fail::new(FailureKind::NotFound, format!("`{}` is missing: {} isn't there or is empty", f.name, f.from))
}

impl State {
    fn follow(&mut self, e: &Event, session: &str, main: &str, is_page: bool) {
        let p = &e.params;
        let is_main = is_page && p["frameId"] == main;
        match e.method.as_str() {
            "Page.frameStartedLoading" | "Page.frameStartedNavigating" if is_main => self.loading = true,
            "Page.frameStoppedLoading" if is_main => self.loading = false,
            "Page.frameAttached" => drop(self.frames.insert(text(&p["frameId"]))),
            "Page.frameNavigated" if p["frame"]["id"] == main => self.requests.retain(|(s, _)| s != session),
            "Network.requestWillBeSent" => {
                // such as the icon of the page, or what it loads for later: nothing that changes what it shows
                if !matches!(p["type"].as_str(), Some("Other" | "Ping" | "Prefetch" | "Media" | "EventSource" | "Manifest")) {
                    self.requests.insert((session.to_owned(), text(&p["requestId"])));
                    self.changed = Some(Instant::now());
                }
                if is_main && p["type"] == "Document" {
                    (self.address, self.status) = (text(&p["request"]["url"]), None);
                }
            }
            "Network.responseReceived" if is_main && p["type"] == "Document" => self.status = p["response"]["status"].as_i64(),
            "Network.loadingFinished" | "Network.loadingFailed" => {
                if self.requests.remove(&(session.to_owned(), text(&p["requestId"]))) {
                    self.changed = Some(Instant::now());
                }
            }
            "Inspector.targetCrashed" if is_page => self.crashed = true,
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
