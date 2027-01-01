//! Picchio as a job of a Rondine app.
//!
//! ```ignore
//! App::new("shop").jobs(jobs![picchio_job::browse])
//!
//! let work = Work::new("acme", Plan::new([page("pricing", "https://example.com/pricing").extract("price", css(".price"))]));
//! let done = wf.job("look", work.plan()?).await?;      // files: `result.json` with a `Report`, and what the steps made
//! ```

use picchio::{FailureKind, Plan};
use rondine_jobs::prelude::*;
use std::collections::BTreeMap;
use std::time::Duration;

/// The file with the [`picchio::Report`].
pub const RESULT: &str = "result.json";
const MAX_TIME: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Work {
    /// Whom the run is for. One container only ever works for one owner.
    pub owner: String,
    pub plan: Plan,
    /// If not empty, the browser only reaches these websites and everything below them.
    #[serde(default)]
    pub websites: Vec<String>,
    /// Where a website can complain.
    #[serde(default)]
    pub contact: Option<String>,
}

/// What a login is made of, for example `email` and `password`. Only its website gets them.
#[derive(Clone, Serialize, Deserialize)]
pub struct Login {
    pub website: String,
    pub values: BTreeMap<String, String>,
}
impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Login(only on {})", self.website)
    }
}
impl Login {
    /// As a job gets it: `.secret_from("shop", |ctx| async move { Ok(login.to_secret()?) })`.
    pub fn to_secret(&self) -> Result<String> {
        serde_json::to_string(self).map_err(|e| Error::internal(format!("the login can't be written: {e}")))
    }
}

/// The result of the job itself. Rondine keeps it for 30 days, so it has nothing that a website said.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Done {
    pub sandbox: bool,
    pub pages: Vec<PageDone>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageDone {
    pub name: String,
    pub items: Option<u64>,
    pub error: Option<FailureKind>,
}

impl Work {
    pub fn new(owner: impl Into<String>, plan: Plan) -> Self {
        Work { owner: owner.into(), plan, websites: Vec::new(), contact: None }
    }

    /// For `ctx.job(browse).start_plan(..)` and `wf.job(..)`. Every login of the plan has to be added, with `secret_from(name, ..)`.
    pub fn plan(&self) -> Result<rondine_jobs::Plan<browse>> {
        if self.owner.is_empty() {
            return Err(Error::invalid("a run needs an owner"));
        }
        self.plan.check().map_err(Error::invalid)?;
        self.plan.logins().map_err(Error::invalid)?;
        // what acts on a website must not happen twice
        let attempts = if self.plan.acts() { 1 } else { 3 };
        Ok(browse.input(self).timeout(MAX_TIME).attempts(attempts))
    }
}

/// Opens the pages of a plan in Chrome.
#[job(size = "medium", secrets, base = "docker.io/chromedp/headless-shell:stable@sha256:4e0b5aa7371da0f37d5aec4287254ee074753ad220a25206332a11459ae2e0b0")]
pub async fn browse(job: Job, work: Work) -> Result<Done> {
    #[cfg(not(target_arch = "wasm32"))]
    return inside::browse(job, work).await;
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (job, work);
        Err(Error::internal("there is no browser here"))
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod inside {
    use super::*;
    use picchio_runner::{proxy::Rules, Runner, Secret};
    use std::io::Read;
    use std::path::{Path, PathBuf};

    /// For the results, until they are uploaded.
    struct Folder(PathBuf);
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn io(e: std::io::Error) -> Error {
        Error::internal(format!("the results can't be saved: {e}"))
    }

    pub async fn browse(job: Job, work: Work) -> Result<Done> {
        let mut runner = Runner::new().map_err(Error::internal)?.rules(Rules::only(work.websites.clone()));
        if let Some(c) = &work.contact {
            runner = runner.contact(c);
        }
        for (name, values) in work.plan.logins().map_err(Error::invalid)? {
            let login: Login = serde_json::from_str(&job.secret(&name).await?).map_err(|_| Error::invalid(format!("the login `{name}` can't be read")))?;
            for v in values {
                let value = login.values.get(&v).ok_or_else(|| Error::invalid(format!("the login `{name}` has no `{v}`")))?;
                runner = runner.secret(format!("{name}.{v}"), Secret::new(value, &login.website));
            }
        }
        if work.plan.acts() {
            if job.checkpoint::<bool>()?.is_some() {
                return Err(Error::conflict("the run was interrupted, and nobody knows what it has done on the websites"));
            }
            // Two containers can exist for a moment. Only one of them can save this, and the other one stops here.
            job.save_checkpoint(&true).await?;
        }
        let folder = Folder(std::env::temp_dir().join(format!("picchio-results-{}-{}-{}", std::process::id(), job.id(), job.attempt())));
        std::fs::create_dir(&folder.0).map_err(io)?;
        let report = runner.run(&work.plan, &folder.0).await.map_err(Error::unavailable)?;

        for f in report.pages.iter().flat_map(|p| &p.files) {
            upload(&job, &folder.0, &f.name).await?;
        }
        // last, so that whoever sees it finds all the others
        let mut out = job.create(RESULT).await?;
        out.write(serde_json::to_vec(&report).map_err(|e| Error::internal(e.to_string()))?).await?;
        out.finish().await?;
        let pages = report.pages.into_iter().map(|p| PageDone { name: p.name, items: p.items, error: p.error.map(|e| e.kind) }).collect();
        Ok(Done { sandbox: report.sandbox, pages })
    }

    async fn upload(job: &Job, folder: &Path, name: &str) -> Result<()> {
        let mut from = std::fs::File::open(folder.join(name)).map_err(io)?;
        let mut out = job.create(name).await?;
        let mut b = vec![0; 1 << 20];
        loop {
            let n = from.read(&mut b).map_err(io)?;
            if n == 0 {
                return out.finish().await;
            }
            out.write(&b[..n]).await?;
        }
    }
}
