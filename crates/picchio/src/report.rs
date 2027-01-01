//! What a run returns.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    /// In the order of the plan.
    pub pages: Vec<PageReport>,
    /// Whether Chrome's own sandbox was on. Not every cloud allows it.
    pub sandbox: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PageReport {
    pub name: String,
    /// Where the page ended up.
    pub url: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub data: Map<String, Value>,
    /// How many objects `each` found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileReport>,
    /// If this is set, the steps before it have worked, and their results are here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Failure>,
    /// `robots.txt` forbids the page, but the plan says that this doesn't count.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ignored_robots: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileReport {
    pub name: String,
    pub kind: FileKind,
    /// The name the website gave a download.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<String>,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    Items,
    Screenshot,
    /// What the page looked like when a step failed.
    ErrorScreenshot,
    Pdf,
    Download,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    /// The position in `steps`, from 0; `None` if the page couldn't be opened.
    pub step: Option<usize>,
    pub kind: FailureKind,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// `robots.txt` forbids it, the address isn't public, or a secret isn't for this website.
    NotAllowed,
    /// The website can't be reached or answers with an error.
    Unreachable,
    NotFound,
    /// Several elements fit, and a click must not be a guess.
    Ambiguous,
    TimedOut,
    TooLarge,
    /// Chrome or the page crashed.
    Crashed,
    /// The plan asks for something that isn't possible.
    Invalid,
}
