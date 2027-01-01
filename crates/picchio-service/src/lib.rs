//! Picchio as a private service for several apps. All requests need `Authorization: Bearer <TOKEN>`.
//!
//! | | |
//! |---|---|
//! | `PUT /runs/{id}` | starts a run; the same request again changes nothing |
//! | `GET /runs/{id}` | how it is doing, and its results |
//! | `DELETE /runs/{id}` | stops it, or deletes its files |
//! | `PUT /owners/{owner}/logins/{name}` | stores a login; no request ever returns it |
//! | `DELETE /owners/{owner}/logins/{name}` | |

use picchio::{valid_name, Plan, Report};
use picchio_job::{browse, Done, Login, Work, RESULT};
use rondine::prelude::*;
use rondine::ErrorKind;
use rondine_jobs::prelude::*;
use rondine_jobs::{Files, State};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Files of a run are deleted after this time.
const KEEP_DAYS: i64 = 7;
/// Longer than Rondine remembers the job, so that an ID always means the same run.
const REMEMBER_DAYS: i64 = 31;
/// A larger report is only linked.
const MAX_INLINE: u64 = 2 << 20;

#[derive(Debug, Clone, Serialize, Deserialize, Entity)]
#[entity(table = "runs", partition_key = id, index(name = by_kept, partition_key = kept, sort_key = clean_at), ttl = expires)]
pub struct Run {
    pub id: String,
    pub owner: String,
    /// Of the request, to notice another one with the same ID.
    pub hash: String,
    pub kept: bool,
    pub clean_at: Timestamp,
    pub expires: Timestamp,
}

#[derive(Debug, Clone, Serialize, Deserialize, Entity)]
#[entity(table = "logins", partition_key = owner, sort_key = name)]
pub struct StoredLogin {
    pub owner: String,
    pub name: String,
    pub login: Encrypted<Login>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewRun {
    pub owner: String,
    pub pages: Vec<picchio::Page>,
    #[serde(default)]
    pub ignore_robots: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct View {
    pub id: String,
    pub owner: String,
    pub state: State,
    pub error: Option<String>,
    pub done: Option<Done>,
    /// Missing if it is large, or if the files have been deleted.
    pub report: Option<Report>,
    /// Links that are valid for an hour.
    pub files: BTreeMap<String, String>,
}

fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Whoever may use the service can open any page and use every stored login.
async fn allow(ctx: &Ctx, headers: &HeaderMap) -> ApiResult<()> {
    let token = ctx.secret("TOKEN").await?;
    let given = headers.get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
    // the time to compare hashes says nothing about the token
    match given {
        Some(g) if !token.is_empty() && hash(g.as_bytes()) == hash(token.as_bytes()) => Ok(()),
        _ => Err(ApiError::unauthorized("invalid token")),
    }
}

fn valid_id(id: &str) -> ApiResult<()> {
    match (1..=200).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b)) {
        true => Ok(()),
        false => Err(ApiError::bad_request("an ID has 1 to 200 characters of a-z A-Z 0-9 - . _")),
    }
}

/// Without the list of websites every one would be allowed, so a missing one is an error.
fn var(ctx: &Ctx, name: &str) -> Result<String> {
    ctx.var(name).ok_or_else(|| Error::internal(format!("the variable {name} is missing")))
}

fn names(list: &str) -> Vec<String> {
    list.split(',').map(str::trim).filter(|w| !w.is_empty()).map(str::to_owned).collect()
}

#[endpoint(PUT "/runs/{id}")]
pub async fn start(ctx: Ctx, headers: HeaderMap, Path(id): Path<String>, Json(new): Json<NewRun>) -> ApiResult<StatusCode> {
    allow(&ctx, &headers).await?;
    valid_id(&id)?;
    if !valid_name(&new.owner) {
        return Err(ApiError::bad_request("the owner has 1 to 50 characters of a-z 0-9 - _"));
    }
    let hash = hash(&serde_json::to_vec(&new).map_err(|e| Error::internal(e.to_string()))?);
    let contact = Some(var(&ctx, "CONTACT")?).filter(|c| !c.is_empty());
    let work = Work { owner: new.owner.clone(), plan: Plan { pages: new.pages, ignore_robots: new.ignore_robots }, websites: names(&var(&ctx, "WEBSITES")?), contact };
    let mut plan = work.plan()?;
    for (name, values) in work.plan.logins().map_err(Error::invalid)? {
        let stored = ctx.table::<StoredLogin>().get(&StoredLogin::key(&work.owner, &name)).await?;
        let Some(stored) = stored else { return Err(ApiError::bad_request(format!("{} has no login `{name}`", work.owner))) };
        if let Some(v) = values.iter().find(|v| !stored.login.expose().values.contains_key(*v)) {
            return Err(ApiError::bad_request(format!("the login `{name}` has no `{v}`")));
        }
        let owner = work.owner.clone();
        let key = name.clone();
        // read again when the container starts, so it is the current one
        plan = plan.secret_from(&name, move |ctx: Ctx| {
            let (owner, key) = (owner.clone(), key.clone());
            async move { ctx.table::<StoredLogin>().get(&StoredLogin::key(&owner, &key)).await?.or_not_found()?.login.expose().to_secret() }
        });
    }
    let now = ctx.now();
    let run = Run { id: id.clone(), owner: new.owner, hash, kept: true, clean_at: now + KEEP_DAYS.days(), expires: now + REMEMBER_DAYS.days() };
    match ctx.table::<Run>().insert(&run).await {
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::Conflict => {
            let old = ctx.table::<Run>().get(&Run::key(&id)).await?;
            if old.is_none_or(|o| o.hash != run.hash) {
                return Err(ApiError::from(Error::conflict("another run has this ID")));
            }
        }
        Err(e) => return Err(e.into()),
    }
    // also if the request before this one was interrupted here
    ctx.job(browse).start_once(&id, plan).await?;
    Ok(StatusCode::ACCEPTED)
}

#[endpoint(GET "/runs/{id}")]
pub async fn show(ctx: Ctx, headers: HeaderMap, Path(id): Path<String>) -> ApiResult<Json<View>> {
    allow(&ctx, &headers).await?;
    let run = ctx.table::<Run>().get(&Run::key(&id)).await?.or_not_found()?;
    let info = ctx.job(browse).get(&id).await?.or_not_found()?;
    let files = ctx.bucket::<Files>();
    let (mut links, mut report) = (BTreeMap::new(), None);
    if run.kept {
        for (name, file) in &info.files {
            links.insert(name.clone(), files.presign_get(&file.key, 1.hours()).await?);
        }
        if let Some(f) = info.files.get(RESULT) {
            if files.head(&f.key).await?.is_some_and(|h| h.size <= MAX_INLINE) {
                let bytes = files.get(&f.key).await?;
                report = Some(serde_json::from_slice(&bytes.bytes).map_err(|e| Error::internal(format!("the report can't be read: {e}")))?);
            }
        }
    }
    Ok(Json(View { id, owner: run.owner.clone(), state: info.state, error: info.error.map(|e| e.message), done: info.output, report, files: links }))
}

/// Deletes the files of a run that has ended.
async fn clean(ctx: &Ctx, id: &str) -> Result<()> {
    ctx.job(browse).clean_up(id).await?;
    ctx.table::<Run>().update(&Run::key(&id.to_owned()), |r| r.kept = false).await?;
    Ok(())
}

#[endpoint(DELETE "/runs/{id}")]
pub async fn remove(ctx: Ctx, headers: HeaderMap, Path(id): Path<String>) -> ApiResult<StatusCode> {
    allow(&ctx, &headers).await?;
    ctx.table::<Run>().get(&Run::key(&id)).await?.or_not_found()?;
    if ctx.job(browse).get(&id).await?.is_some_and(|i| !i.state.is_ended()) {
        // its files go once it has stopped
        ctx.table::<Run>().update(&Run::key(&id), |r| r.clean_at = ctx.now()).await?;
        ctx.job(browse).cancel(&id, "deleted").await?;
        return Ok(StatusCode::ACCEPTED);
    }
    clean(&ctx, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[schedule(cron = "17 * * * *")]
pub async fn clean_old(ctx: Ctx, tick: Tick) -> Result<()> {
    let runs = ctx.table::<Run>();
    let mut due = runs.query(Run::by_kept(&true)).sort_key(SortKey::lt(&tick.scheduled_at)).stream();
    while let Some(r) = due.try_next().await? {
        match clean(&ctx, &r.id).await {
            // still running; the next time
            Err(e) if e.kind() == ErrorKind::Conflict => {}
            r => r?,
        }
    }
    Ok(())
}

#[endpoint(PUT "/owners/{owner}/logins/{name}")]
pub async fn save_login(ctx: Ctx, headers: HeaderMap, Path((owner, name)): Path<(String, String)>, Json(login): Json<Login>) -> ApiResult<NoContent> {
    allow(&ctx, &headers).await?;
    if !valid_name(&owner) || !valid_name(&name) || login.values.is_empty() || !login.values.keys().all(|v| valid_name(v)) {
        return Err(ApiError::bad_request("names have 1 to 50 characters of a-z 0-9 - _, and a login needs a value"));
    }
    if login.values.values().any(String::is_empty) {
        return Err(ApiError::bad_request("a value is empty"));
    }
    // `com` would be half the internet
    if !login.website.contains('.') || picchio::check_url(&format!("https://{}/", login.website)).ok().and_then(|u| u.host_str().map(|h| h == login.website)) != Some(true) {
        return Err(ApiError::bad_request("the website is a name such as `shop.example.com`"));
    }
    ctx.table::<StoredLogin>().put(&StoredLogin { owner, name, login: login.into() }).await?;
    Ok(NoContent)
}

#[endpoint(DELETE "/owners/{owner}/logins/{name}")]
pub async fn delete_login(ctx: Ctx, headers: HeaderMap, Path((owner, name)): Path<(String, String)>) -> ApiResult<NoContent> {
    allow(&ctx, &headers).await?;
    ctx.table::<StoredLogin>().delete(&StoredLogin::key(&owner, &name)).await?;
    Ok(NoContent)
}

pub fn app() -> App {
    App::new("picchio")
        .secret("TOKEN")
        // separated by commas; without any, every public website is allowed
        .var_or("WEBSITES", "")
        // an address where a website can complain
        .var_or("CONTACT", "")
        .endpoints(endpoints![start, show, remove, save_login, delete_login])
        .tables(tables![Run, StoredLogin])
        .schedule(clean_old)
        .jobs(jobs![browse])
}
