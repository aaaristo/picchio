//! Step 0 of Picchio's plan (`DESIGN.md`, section 12): how long Chrome takes to start in a container, how much memory it
//! needs, whether its sandbox works, and whether it can run as another user than the program that controls it.
//!
//! `POST /checks/{id}` with `{"pages": ["https://example.com/"]}` starts a check, `GET /checks/{id}` shows the result.

mod chrome;

use chrome::{As, Chrome};
use rondine::prelude::*;
use rondine_jobs::prelude::*;
use rondine_jobs::State;

/// More pages than this don't fit the question "do four pages need less than 4 GB?".
const MAX_PAGES: usize = 8;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Input {
    /// Opened at the same time, in one browser.
    pub pages: Vec<String>,
}

/// One question to the container, and its answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Answer {
    pub question: String,
    pub yes: bool,
    pub detail: String,
    pub ms: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Report {
    /// When the job began to run in its container, in milliseconds since 1970.
    pub began: i64,
    pub chrome: String,
    /// The user of the job's own program. 0 is root.
    pub user: Option<u32>,
    pub processors: usize,
    pub answers: Vec<Answer>,
    /// The time until Chrome accepts commands.
    pub browser_ready_ms: Option<i64>,
    /// The time until all pages have a title.
    pub pages_ready_ms: Option<i64>,
    /// The most memory of all Chrome processes together. Memory that they share counts several times.
    pub chrome_peak_mb: Option<u64>,
    /// What the container used at most, as the system counts it, if it says so.
    pub container_peak_mb: Option<u64>,
}

#[job(size = "medium", base = "docker.io/chromedp/headless-shell:stable@sha256:4e0b5aa7371da0f37d5aec4287254ee074753ad220a25206332a11459ae2e0b0")]
pub async fn check(job: Job, input: Input) -> Result<Report> {
    let mut r = Report { began: job.now().as_millis(), user: chrome::own_user(), processors: std::thread::available_parallelism().map_or(0, |n| n.get()), ..Report::default() };
    let chrome = Chrome::find(&job)?;
    r.chrome = chrome.version().await?;

    // only root can start a program as somebody else
    let other = if r.user == Some(0) { As::Other } else { As::Same };
    if other == As::Other {
        r.answers.push(chrome.opens_a_page("Chrome runs as another user", As::Other, false).await);
        r.answers.push(chrome.reads_our_settings("a program of the same user can read the settings of the runner", As::Same));
        r.answers.push(chrome.reads_our_settings("a program of the other user can read the settings of the runner", As::Other));
    }
    r.answers.push(chrome.opens_a_page("Chrome's own sandbox works", other, true).await);

    let load = chrome.load(&input.pages, other).await?;
    (r.browser_ready_ms, r.pages_ready_ms, r.chrome_peak_mb) = (Some(load.browser_ms), load.pages_ms, load.peak_mb);
    r.container_peak_mb = chrome::container_peak_mb();
    Ok(r)
}

#[derive(Debug, Serialize, Deserialize)]
pub struct View {
    pub state: State,
    /// From the request to the first line of the job, container start included.
    pub start_ms: Option<i64>,
    pub report: Option<Report>,
    pub error: Option<String>,
}

/// The app can open any page and costs money, so nobody else may use it.
async fn allow(ctx: &Ctx, headers: &HeaderMap) -> ApiResult<()> {
    let expected = format!("Bearer {}", ctx.secret("TOKEN").await?);
    match headers.get("authorization").and_then(|v| v.to_str().ok()) {
        Some(given) if given == expected => Ok(()),
        _ => Err(ApiError::unauthorized("invalid token")),
    }
}

#[endpoint(POST "/checks/{id}")]
pub async fn start(ctx: Ctx, headers: HeaderMap, Path(id): Path<String>, Json(input): Json<Input>) -> ApiResult<StatusCode> {
    allow(&ctx, &headers).await?;
    if !(1..=MAX_PAGES).contains(&input.pages.len()) || !input.pages.iter().all(|p| p.starts_with("https://")) {
        return Err(Error::invalid(format!("1 to {MAX_PAGES} pages, all with https")).into());
    }
    ctx.job(check).start_plan(&id, check.input(&input).timeout(10.minutes())).await?;
    Ok(StatusCode::ACCEPTED)
}

#[endpoint(GET "/checks/{id}")]
pub async fn show(ctx: Ctx, headers: HeaderMap, Path(id): Path<String>) -> ApiResult<Json<View>> {
    allow(&ctx, &headers).await?;
    let run = ctx.job(check).get(&id).await?.or_not_found()?;
    let start_ms = run.output.as_ref().map(|r| r.began - run.started.as_millis());
    Ok(Json(View { state: run.state, start_ms, report: run.output, error: run.error.map(|e| e.message) }))
}

pub fn app() -> App {
    App::new("picchio-step0").secret("TOKEN").endpoints(endpoints![start, show]).jobs(jobs![check])
}
