//! The service on the local runtime, with the installed Chrome and the website of the tests.

#[path = "../../picchio-runner/tests/website/mod.rs"]
mod website;

use picchio::*;
use picchio_job::{browse, Login, Work, RESULT};
use picchio_service::{StoredLogin, View};
use rondine::prelude::*;
use rondine_jobs::prelude::*;
use rondine_jobs::{Files, State};
use rondine_local::LocalRuntime;
use rondine_workflows::prelude::*;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use website::{Website, PASSWORD};

/// All tests share one website, because its name is known to the whole process.
fn website() -> &'static Website {
    static SITE: std::sync::OnceLock<Website> = std::sync::OnceLock::new();
    SITE.get_or_init(|| {
        // on a runtime of its own, which lives longer than that of one test
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                let s = Website::start().await;
                let at = s.address;
                picchio_runner::proxy::set_test_websites(["shop.test", "one.test", "two.test", "a.test"].map(|h| (h.to_owned(), at)).into());
                tx.send(s).unwrap();
                std::future::pending::<()>().await
            })
        });
        rx.recv().unwrap()
    })
}

fn runtime(app: App) -> LocalRuntime {
    website();
    LocalRuntime::builder(app).in_memory().on_log(|l| assert!(!format!("{l:?}").contains(PASSWORD))).build().unwrap()
}

async fn send(rt: &LocalRuntime, r: RawRequest) -> RawResponse {
    rt.call(r).await
}
async fn view(rt: &LocalRuntime, id: &str) -> View {
    let r = send(rt, RawRequest::get(&format!("/runs/{id}"))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body_text());
    r.body_json().unwrap()
}
fn run(owner: &str, pages: Value) -> Value {
    json!({ "owner": owner, "pages": pages })
}
fn login(website: &str) -> Value {
    json!({ "website": website, "values": { "email": "me@shop.test", "password": PASSWORD } })
}
fn account() -> Value {
    json!([{ "name": "account", "url": "http://one.test/login", "steps": [
        { "fill": { "into": { "label": "Email" }, "value": { "secret": "shop.email" } } },
        { "fill": { "into": { "label": "Password" }, "value": { "secret": "shop.password" } } },
        { "click": { "button": "Sign in" } },
        { "extract": { "name": "hello", "from": { "css": "h1" } } },
        { "screenshot": false }
    ] }])
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_from_start_to_clean_up() {
    let rt = runtime(picchio_service::app());
    let put = |body: &Value| RawRequest::put("/runs/r-1").json(body);
    assert_eq!(send(&rt, RawRequest::put("/owners/acme/logins/shop").json(&login("one.test"))).await.status, StatusCode::NO_CONTENT);
    let other = send(&rt, put(&run("other", account()))).await;
    assert_eq!(other.status, StatusCode::BAD_REQUEST, "the login belongs to acme: {}", other.body_text());
    for _ in 0..2 {
        assert_eq!(send(&rt, put(&run("acme", account()))).await.status, StatusCode::ACCEPTED, "the same again changes nothing");
    }
    assert_eq!(send(&rt, put(&run("acme", json!([{ "name": "a", "url": "http://a.test/" }])))).await.status, StatusCode::CONFLICT);
    rt.drain_jobs().await.unwrap();

    let v = view(&rt, "r-1").await;
    assert_eq!((v.state, &v.error), (State::Completed, &None));
    let page = &v.report.as_ref().unwrap().pages[0];
    assert_eq!((&page.data["hello"], &page.error), (&json!("Hello me"), &None));
    assert_eq!(v.files.keys().collect::<Vec<_>>(), ["account.1.png", RESULT]);
    assert!(!serde_json::to_string(&v).unwrap().contains(PASSWORD));
    assert!(!serde_json::to_string(&v.done).unwrap().contains("Hello"), "what a website says is only in files");
    assert_eq!(website().count("one.test POST /login"), 1);

    assert_eq!(send(&rt, RawRequest::delete("/runs/r-1")).await.status, StatusCode::NO_CONTENT);
    let v = view(&rt, "r-1").await;
    assert!(v.report.is_none() && v.files.is_empty());
    assert!(rt.ctx().bucket::<Files>().list("", None).await.unwrap().items.iter().all(|f| !f.key.contains("account")));
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_what_cannot_work() {
    let rt = runtime(picchio_service::app());
    let bad = |path: &'static str, body: Value| {
        let rt = &rt;
        async move {
            let r = send(rt, RawRequest::put(path).json(&body)).await;
            assert_eq!(r.status, StatusCode::BAD_REQUEST, "{path} {body}: {}", r.body_text());
        }
    };
    bad("/runs/a", run("", json!([{ "name": "a", "url": "http://a.test/" }]))).await;
    bad("/runs/a", run("acme", json!([]))).await;
    bad("/runs/a", run("acme", json!([{ "name": "a", "url": "file:///etc/passwd" }]))).await;
    bad("/runs/a", run("acme", account())).await;
    for website in ["com", "https://shop.test", "shop.test/x", "a b.c", ""] {
        bad("/owners/acme/logins/shop", json!({ "website": website, "values": { "password": "x" } })).await;
    }
    bad("/owners/acme/logins/shop", json!({ "website": "shop.test", "values": {} })).await;
    assert_eq!(send(&rt, RawRequest::get("/runs/a")).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn old_files_are_deleted() {
    website();
    let rt = LocalRuntime::builder(picchio_service::app()).in_memory().var("WEBSITES", "a.test, b.test").manual_clock(Timestamp::from_millis(1_800_000_000_000)).build().unwrap();
    let pages = json!([{ "name": "ok", "url": "http://a.test/", "steps": ["text"] }, { "name": "no", "url": "http://shop.test/", "steps": ["text"] }]);
    assert_eq!(send(&rt, RawRequest::put("/runs/old").json(&run("acme", pages))).await.status, StatusCode::ACCEPTED);
    rt.drain_jobs().await.unwrap();
    let v = view(&rt, "old").await;
    let errors: Vec<_> = v.done.unwrap().pages.into_iter().map(|p| p.error).collect();
    assert_eq!(errors, [None, Some(FailureKind::NotAllowed)], "only the websites of WEBSITES");

    rt.advance(6.days());
    rt.tick("clean_old").await.unwrap();
    assert!(view(&rt, "old").await.report.is_some());
    rt.advance(2.days());
    rt.tick("clean_old").await.unwrap();
    assert!(view(&rt, "old").await.files.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_run_acts_only_once() {
    website();
    let rt = LocalRuntime::builder(picchio_service::app()).in_memory().manual_clock(Timestamp::from_millis(1_800_000_000_000)).build().unwrap();
    // loads for a long time, so that the container disappears in the middle
    let never = |name: &str, first: Value| json!([{ "name": name, "url": "http://two.test/two", "steps": [first, { "open": "http://two.test/never" }, "text"] }]);
    for (id, first) in [("acts", json!({ "click": { "button": "Delete all" } })), ("reads", json!("links"))] {
        assert_eq!(send(&rt, RawRequest::put(&format!("/runs/{id}")).json(&run("acme", never(id, first)))).await.status, StatusCode::ACCEPTED);
    }
    let (mut i, seen) = (0, |what: &str| website().count(what));
    while seen("two.test GET /never") < 2 {
        rt.drain().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        i += 1;
        assert!(i < 600, "the runs don't start");
    }
    rt.kill_jobs();
    let ended = async {
        while !view(&rt, "acts").await.state.is_ended() || !view(&rt, "reads").await.state.is_ended() {
            rt.advance(5.seconds());
            rt.drain().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(90), ended).await.expect("the runs end");
    assert_eq!(view(&rt, "acts").await.state, State::Interrupted);
    assert_eq!(view(&rt, "reads").await.state, State::Completed, "only reading may start again");
    assert_eq!(seen("two.test GET /two "), 3);
}

// The goal of step 2: an app that collects 1,000 products behind a login, on a schedule.

const CATEGORIES: [&str; 5] = ["tools", "books", "toys", "food", "music"];

#[workflow]
async fn collect(wf: Wf, owner: String) -> Result<u64> {
    let runs = CATEGORIES.map(|c| {
        let list = page(c, "http://shop.test/login")
            .fill(label("Email"), secret("shop.email"))
            .fill(label("Password"), secret("shop.password"))
            .click(button("Sign in"))
            .open(format!("http://shop.test/category/{c}"))
            .each_with_next(css(".product"), [field("name", css("h2")), field("price", css("b"))], link("Next page"), 50);
        (c, Work::new(&owner, Plan::new([list])))
    });
    let mut jobs = Vec::new();
    for (c, work) in runs {
        let o = owner.clone();
        let plan = work.plan()?.secret_from("shop", move |ctx: Ctx| {
            let o = o.clone();
            async move { ctx.table::<StoredLogin>().get(&StoredLogin::key(&o, &"shop".to_owned())).await?.or_not_found()?.login.expose().to_secret() }
        });
        jobs.push(wf.job(c, plan));
    }
    let mut total = 0;
    for done in wf.all(jobs).at_once(2).each().await {
        let done = done?;
        let page = &done.output.as_ref().unwrap().pages[0];
        assert_eq!(page.error, None);
        let file = done.file(&format!("{}.jsonl", page.name))?.clone();
        let c = page.name.clone();
        total += wf
            .step(&format!("read-{c}"), move |s| {
                let (file, c) = (file.clone(), c.clone());
                async move {
                    let bytes = s.bucket::<Files>().get(&file.key).await?;
                    let names: BTreeSet<String> = String::from_utf8_lossy(&bytes.bytes).lines().map(|l| serde_json::from_str::<BTreeMap<String, String>>(l).unwrap()["name"].clone()).collect();
                    assert!(names.contains(&format!("{c}-1")) && names.contains(&format!("{c}-200")));
                    Ok(names.len() as u64)
                }
            })
            .await?;
    }
    Ok(total)
}

#[schedule(cron = "0 3 * * *")]
async fn every_night(ctx: Ctx, tick: Tick) -> Result<()> {
    ctx.workflow(collect).start_once(&format!("night-{}", tick.scheduled_at.as_millis()), &"acme".to_owned()).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scheduled_workflow_collects_a_thousand_products() {
    let app = App::new("shop-watch").tables(tables![StoredLogin]).schedule(every_night).workflows(workflows![collect]).jobs(jobs![browse]);
    let rt = runtime(app);
    let stored: Login = serde_json::from_value(login("shop.test")).unwrap();
    rt.ctx().table::<StoredLogin>().put(&StoredLogin { owner: "acme".into(), name: "shop".into(), login: stored.into() }).await.unwrap();
    rt.tick("every_night").await.unwrap();
    rt.drain_jobs().await.unwrap();
    let all = rt.ctx().workflow(collect).list(rondine_workflows::State::Completed, 10).await.unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].output, Some(1000), "{:?}", all[0].error);
}

#[tokio::test(flavor = "multi_thread")]
async fn another_app_calls_it() {
    let app = LocalRuntime::builder(App::new("shop-watch").calls("picchio")).in_memory().called_app("picchio", runtime(picchio_service::app())).build().unwrap();
    let ctx = app.ctx();
    let body = run("acme", json!([{ "name": "a", "url": "http://a.test/" }]));
    assert_eq!(ctx.app("picchio").put("/runs/called").json(&body).await.unwrap().status, StatusCode::ACCEPTED);
    let v: View = ctx.app("picchio").get("/runs/called").await.unwrap().error_for_status().unwrap().json().unwrap();
    assert_eq!((v.owner.as_str(), v.state.is_ended()), ("acme", false));
}
