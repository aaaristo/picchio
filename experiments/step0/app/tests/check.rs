//! One test needs an installed Chrome and the internet, so it only runs when asked: `cargo test -- --ignored`. On a Mac the
//! display has to be awake, or Chrome loads no pages in tabs.

use picchio_step0::{app, View};
use rondine::prelude::*;
use rondine_jobs::State;
use rondine_local::LocalRuntime;
use serde_json::json;

fn runtime() -> LocalRuntime {
    LocalRuntime::builder(app()).in_memory().secret("TOKEN", "t").build().expect("valid app")
}

#[tokio::test]
async fn only_with_the_token_and_only_https() {
    let rt = runtime();
    let pages = |p: &str| RawRequest::post("/checks/a").json(&json!({ "pages": [p] }));
    assert_eq!(rt.call(pages("https://example.com/")).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(rt.call(RawRequest::get("/checks/a")).await.status, StatusCode::UNAUTHORIZED);
    let res = rt.call(pages("file:///etc/passwd").header("authorization", "Bearer t")).await;
    assert_eq!(res.status, StatusCode::BAD_REQUEST, "{}", res.body_text());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Chrome, the internet and a display that is awake"]
async fn the_installed_chrome() {
    let rt = runtime();
    let start = RawRequest::post("/checks/a").json(&json!({ "pages": ["https://example.com/"] })).header("authorization", "Bearer t");
    let res = rt.call(start).await;
    assert_eq!(res.status, StatusCode::ACCEPTED, "{}", res.body_text());
    rt.drain_jobs().await.unwrap();
    let view: View = rt.call(RawRequest::get("/checks/a").header("authorization", "Bearer t")).await.body_json().unwrap();
    println!("{}", serde_json::to_string_pretty(&view).unwrap());
    assert_eq!(view.state, State::Completed, "{:?}", view.error);
    let report = view.report.unwrap();
    assert!(report.answers.iter().all(|a| a.yes), "{:?}", report.answers);
    assert!(report.pages_ready_ms.is_some());
}
