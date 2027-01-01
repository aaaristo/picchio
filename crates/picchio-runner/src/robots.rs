//! `robots.txt`: what a website doesn't want programs to open.

use crate::browser::Browser;
use crate::cdp::{Fail, Result};
use crate::page::Tab;
use crate::proxy::Proxy;
use picchio::FailureKind;
use robotstxt::DefaultMatcher;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, OnceCell};

const NAME: &str = "Picchio";
const PATIENCE: Duration = Duration::from_secs(20);

/// The rules of each website of a run, loaded once.
#[derive(Default)]
pub struct Robots(Mutex<HashMap<String, Arc<OnceCell<Rules>>>>);

enum Rules {
    Text(String),
    /// The website has problems, and then the standard says to stay away.
    Unknown,
}

impl Robots {
    pub async fn allow(&self, browser: &Arc<Browser>, proxy: &Arc<Proxy>, user_agent: &str, url: &str) -> Result<bool> {
        let Ok(u) = url::Url::parse(url) else { return Ok(true) };
        if !matches!(u.scheme(), "http" | "https") {
            return Ok(true);
        }
        let origin = u.origin().ascii_serialization();
        let cell = self.0.lock().await.entry(origin.clone()).or_default().clone();
        let rules = cell
            .get_or_try_init(|| async {
                match tokio::time::timeout(PATIENCE, load(browser, proxy, user_agent, &origin)).await {
                    Ok(r) => r,
                    Err(_) => Ok(Rules::Unknown),
                }
            })
            .await?;
        match rules {
            Rules::Text(t) => Ok(DefaultMatcher::default().one_agent_allowed_by_robots(t, NAME, url)),
            Rules::Unknown => Err(Fail::new(FailureKind::Unreachable, "the website doesn't say in `robots.txt` what is allowed, because it doesn't answer or has an error")),
        }
    }
}

/// Chrome loads it like a page, so it goes the same way through the proxy.
async fn load(browser: &Arc<Browser>, proxy: &Arc<Proxy>, user_agent: &str, origin: &str) -> Result<Rules> {
    let tab = Tab::new(browser.clone(), proxy.clone(), user_agent).await?;
    match tab.go(&format!("{origin}/robots.txt")).await {
        Ok(200..=299) => Ok(Rules::Text(tab.text().await?.as_str().unwrap_or_default().to_owned())),
        Ok(500..) => Ok(Rules::Unknown),
        // there is none, or it isn't text
        Ok(_) => Ok(Rules::Text(String::new())),
        Err(e) if e.kind == FailureKind::Invalid => Ok(Rules::Text(String::new())),
        Err(e) => Err(e),
    }
}
