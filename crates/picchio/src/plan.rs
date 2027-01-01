//! What a run does: pages, and the steps on each.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use url::Url;

pub const MAX_PAGES: usize = 100;
pub const MAX_STEPS: usize = 200;
/// Seconds.
pub const PAGE_TIMEOUT: u32 = 60;
pub const MAX_PAGE_TIMEOUT: u32 = 600;
/// How often `next` may be followed.
pub const MAX_NEXT: u32 = 1000;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub pages: Vec<Page>,
    /// Websites whose `robots.txt` doesn't count, for example the app's own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignore_robots: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    /// Names the result and its files: 1 to 50 characters of `a-z 0-9 - _`.
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub steps: Vec<Step>,
    /// Seconds for the whole page, 60 by default and at most 600.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u32>,
}

/// How to find an element, as a person would name it. CSS is for the cases where that isn't enough.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Find {
    /// A form field by its label, or its placeholder.
    Label(String),
    Button(String),
    Link(String),
    /// The smallest element with this text.
    Text(String),
    Css(String),
}

pub fn label(name: impl Into<String>) -> Find {
    Find::Label(name.into())
}
pub fn button(name: impl Into<String>) -> Find {
    Find::Button(name.into())
}
pub fn link(name: impl Into<String>) -> Find {
    Find::Link(name.into())
}
pub fn text(text: impl Into<String>) -> Find {
    Find::Text(text.into())
}
pub fn css(selector: impl Into<String>) -> Find {
    Find::Css(selector.into())
}

impl std::fmt::Display for Find {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Find::Label(n) => write!(f, "the field \"{n}\""),
            Find::Button(n) => write!(f, "the button \"{n}\""),
            Find::Link(n) => write!(f, "the link \"{n}\""),
            Find::Text(n) => write!(f, "the text \"{n}\""),
            Find::Css(n) => write!(f, "the element `{n}`"),
        }
    }
}

/// What is typed into a field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Input {
    Text(String),
    /// The name of a secret that the runner has. Its value is never part of a plan.
    Secret(String),
}
impl From<&str> for Input {
    fn from(s: &str) -> Self {
        Input::Text(s.to_owned())
    }
}
impl From<&String> for Input {
    fn from(s: &String) -> Self {
        Input::Text(s.clone())
    }
}
impl From<String> for Input {
    fn from(s: String) -> Self {
        Input::Text(s)
    }
}
/// `login.value`, for example `shop.password`: a value of a stored login.
pub fn secret(name: impl Into<String>) -> Input {
    Input::Secret(name.into())
}

/// One value to take from a page, or from one element of a list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    pub name: String,
    pub from: Find,
    /// Take this attribute, such as `href`, instead of the text. Addresses are returned in full.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribute: Option<String>,
    /// Without this, an element that is missing is an error.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
}

pub fn field(name: impl Into<String>, from: Find) -> Field {
    Field { name: name.into(), from, attribute: None, optional: false }
}
impl Field {
    pub fn attribute(mut self, name: impl Into<String>) -> Self {
        self.attribute = Some(name.into());
        self
    }
    pub fn optional(mut self) -> Self {
        self.optional = true;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Next {
    pub click: Find,
    /// How often at most.
    pub times: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Open(String),
    Back,
    /// To the end of the page, this many times, for lists that grow.
    Scroll(u32),
    WaitFor(Find),

    Click(Find),
    Fill { into: Find, value: Input },
    /// An option of a select box, by its text.
    Select { from: Find, option: String },
    /// `Enter`, `Tab`, `Escape`, `ArrowDown` and the like.
    Press(String),

    /// The text of the whole page, as `text` in the data.
    Text,
    Extract(Field),
    /// One JSON object for each element, in the file `<page>.jsonl`.
    Each {
        of: Find,
        fields: Vec<Field>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next: Option<Next>,
    },
    /// All links, as `links` in the data.
    Links,
    /// The main text as Markdown, as `markdown` in the data, with at most this many characters.
    Read(u32),
    /// `true`: the whole page instead of what a window shows.
    Screenshot(bool),
    Pdf,
    /// Clicks this and keeps the file that arrives.
    Download(Find),
}

impl Step {
    /// Whether it can change something on the website, so that it must not happen twice.
    pub fn acts(&self) -> bool {
        // a download is a click, and nobody knows what else the website does then
        matches!(self, Step::Click(_) | Step::Fill { .. } | Step::Select { .. } | Step::Press(_) | Step::Download(_))
    }
}

pub fn page(name: impl Into<String>, url: impl Into<String>) -> Page {
    Page { name: name.into(), url: url.into(), steps: Vec::new(), timeout: None }
}

impl Page {
    pub fn step(mut self, step: Step) -> Self {
        self.steps.push(step);
        self
    }
    pub fn open(self, url: impl Into<String>) -> Self {
        self.step(Step::Open(url.into()))
    }
    pub fn back(self) -> Self {
        self.step(Step::Back)
    }
    pub fn scroll(self, times: u32) -> Self {
        self.step(Step::Scroll(times))
    }
    pub fn wait_for(self, what: Find) -> Self {
        self.step(Step::WaitFor(what))
    }
    pub fn click(self, what: Find) -> Self {
        self.step(Step::Click(what))
    }
    pub fn fill(self, into: Find, value: impl Into<Input>) -> Self {
        self.step(Step::Fill { into, value: value.into() })
    }
    pub fn select(self, from: Find, option: impl Into<String>) -> Self {
        self.step(Step::Select { from, option: option.into() })
    }
    pub fn press(self, key: impl Into<String>) -> Self {
        self.step(Step::Press(key.into()))
    }
    pub fn text(self) -> Self {
        self.step(Step::Text)
    }
    pub fn extract(self, name: impl Into<String>, from: Find) -> Self {
        self.step(Step::Extract(field(name, from)))
    }
    pub fn field(self, field: Field) -> Self {
        self.step(Step::Extract(field))
    }
    pub fn each(self, of: Find, fields: impl IntoIterator<Item = Field>) -> Self {
        self.step(Step::Each { of, fields: fields.into_iter().collect(), next: None })
    }
    /// Like [`Page::each`], and then the same on the next pages, by clicking `next` up to `times` times.
    pub fn each_with_next(self, of: Find, fields: impl IntoIterator<Item = Field>, next: Find, times: u32) -> Self {
        self.step(Step::Each { of, fields: fields.into_iter().collect(), next: Some(Next { click: next, times }) })
    }
    pub fn links(self) -> Self {
        self.step(Step::Links)
    }
    pub fn read(self, max_chars: u32) -> Self {
        self.step(Step::Read(max_chars))
    }
    pub fn screenshot(self) -> Self {
        self.step(Step::Screenshot(false))
    }
    pub fn full_screenshot(self) -> Self {
        self.step(Step::Screenshot(true))
    }
    pub fn pdf(self) -> Self {
        self.step(Step::Pdf)
    }
    pub fn download(self, what: Find) -> Self {
        self.step(Step::Download(what))
    }
    pub fn timeout(mut self, seconds: u32) -> Self {
        self.timeout = Some(seconds);
        self
    }
}

impl Plan {
    pub fn new(pages: impl IntoIterator<Item = Page>) -> Self {
        Plan { pages: pages.into_iter().collect(), ignore_robots: Vec::new() }
    }
    pub fn ignore_robots(mut self, host: impl Into<String>) -> Self {
        self.ignore_robots.push(host.into());
        self
    }
    /// The logins whose values the steps type, with the names of these values.
    pub fn logins(&self) -> Result<BTreeMap<String, BTreeSet<String>>, String> {
        let mut all: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for s in self.pages.iter().flat_map(|p| &p.steps) {
            if let Step::Fill { value: Input::Secret(name), .. } = s {
                match name.split_once('.') {
                    Some((login, value)) if valid_name(login) && valid_name(value) => drop(all.entry(login.into()).or_default().insert(value.into())),
                    _ => return Err(format!("the secret {name:?} must be `login.value`, such as `shop.password`")),
                }
            }
        }
        Ok(all)
    }

    /// Whether a run must not happen twice.
    pub fn acts(&self) -> bool {
        self.pages.iter().flat_map(|p| &p.steps).any(Step::acts)
    }

    /// Everything that can be known to be wrong before a browser starts.
    pub fn check(&self) -> Result<(), String> {
        if !(1..=MAX_PAGES).contains(&self.pages.len()) {
            return Err(format!("a run has 1 to {MAX_PAGES} pages, this one has {}", self.pages.len()));
        }
        let mut names = BTreeSet::new();
        for p in &self.pages {
            if !valid_name(&p.name) {
                return Err(format!("the page name {:?} must be 1 to 50 characters of a-z 0-9 - _", p.name));
            }
            if !names.insert(&p.name) {
                return Err(format!("two pages are named `{}`", p.name));
            }
            p.check().map_err(|e| format!("page `{}`: {e}", p.name))?;
        }
        Ok(())
    }
}

/// 1 to 50 characters of `a-z 0-9 - _`.
pub fn valid_name(n: &str) -> bool {
    (1..=50).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Only ordinary websites, and no user name or password in the address, where they would end up in results.
pub fn check_url(url: &str) -> Result<Url, String> {
    let u = Url::parse(url).map_err(|e| format!("{url:?} is not an address: {e}"))?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str().is_none() {
        return Err(format!("{url:?} is not a website; only http and https are possible"));
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err("an address must not have a user name or password".into());
    }
    Ok(u)
}

impl Page {
    fn check(&self) -> Result<(), String> {
        check_url(&self.url)?;
        if self.steps.len() > MAX_STEPS {
            return Err(format!("at most {MAX_STEPS} steps"));
        }
        if self.timeout.is_some_and(|t| !(1..=MAX_PAGE_TIMEOUT).contains(&t)) {
            return Err(format!("the timeout is 1 to {MAX_PAGE_TIMEOUT} seconds"));
        }
        let mut data = BTreeSet::new();
        let mut lists = 0;
        for s in &self.steps {
            let name = match s {
                Step::Open(u) => {
                    check_url(u)?;
                    continue;
                }
                Step::Text => "text",
                Step::Links => "links",
                Step::Read(_) => "markdown",
                Step::Extract(f) => &f.name,
                Step::Each { fields, next, .. } => {
                    lists += 1;
                    let names: BTreeSet<_> = fields.iter().map(|f| &f.name).collect();
                    if fields.is_empty() || names.len() != fields.len() {
                        return Err("`each` needs at least one field, each with a name of its own".into());
                    }
                    if next.as_ref().is_some_and(|n| n.times > MAX_NEXT) {
                        return Err(format!("`next` can be followed at most {MAX_NEXT} times"));
                    }
                    continue;
                }
                _ => continue,
            };
            if !data.insert(name) {
                return Err(format!("two steps return `{name}`"));
            }
        }
        if lists > 1 {
            return Err("only one `each` for a page".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn as_json() {
        let p = page("shop", "https://shop.example.com/login").fill(label("Password"), secret("SHOP")).click(button("Sign in")).field(field("price", css(".price")).optional()).screenshot();
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(
            v["steps"],
            json!([
                { "fill": { "into": { "label": "Password" }, "value": { "secret": "SHOP" } } },
                { "click": { "button": "Sign in" } },
                { "extract": { "name": "price", "from": { "css": ".price" }, "optional": true } },
                { "screenshot": false },
            ])
        );
        assert_eq!(serde_json::from_value::<Page>(v).unwrap(), p);
        assert!(serde_json::from_value::<Page>(json!({ "name": "a", "url": "https://a.b", "stpes": [] })).is_err(), "a typing mistake");
    }

    #[test]
    fn mistakes_are_found_early() {
        let bad = |p: Page| Plan::new([p]).check().unwrap_err();
        assert!(bad(page("A b", "https://a.example")).contains("page name"));
        for url in ["file:///etc/passwd", "chrome://version", "javascript:alert(1)", "data:text/html,x", "nonsense"] {
            assert!(!bad(page("a", url)).is_empty(), "{url}");
            assert!(!bad(page("a", "https://a.example").open(url)).is_empty(), "{url}");
        }
        assert!(bad(page("a", "https://me:pw@a.example")).contains("password"));
        assert!(bad(page("a", "https://a.example").extract("x", css("a")).extract("x", css("b"))).contains("two steps"));
        assert!(Plan::new([page("a", "https://a.example"), page("a", "https://b.example")]).check().is_err());
        assert!(Plan::default().check().is_err());
        assert_eq!(Plan::new([page("a", "https://a.example").text().links()]).check(), Ok(()));
    }

    #[test]
    fn logins() {
        let p = |n: &str| Plan::new([page("a", "https://a.example").fill(label("x"), secret(n)).fill(label("y"), secret("shop.user"))]).logins();
        assert_eq!(p("shop.password").unwrap(), BTreeMap::from([("shop".into(), BTreeSet::from(["password".into(), "user".into()]))]));
        assert!(p("password").is_err() && p("a/b.c").is_err());
    }

    #[test]
    fn what_acts() {
        assert!(!Plan::new([page("a", "https://a.example").text().scroll(2).screenshot()]).acts());
        assert!(Plan::new([page("a", "https://a.example").click(link("x"))]).acts());
    }
}
