use rondine::prelude::*;
use rondine::app::EndpointDef;
use rondine_local::LocalRuntime;

/// Answers as Picchio would, with the path.
fn picchio() -> LocalRuntime {
    let show = EndpointDef::new(Method::GET, "/runs/{id}", "show", |_, req: RawRequest| Box::pin(async move { RawResponse::text(StatusCode::OK, &req.path) }));
    LocalRuntime::in_memory(App::new("picchio").endpoints(vec![show])).unwrap()
}

#[tokio::test]
async fn only_the_test_reaches_picchio() {
    let rt = LocalRuntime::builder(picchio_shop::app()).in_memory().secret("PASSWORD", "pw1").called_app("picchio", picchio()).build().unwrap();
    let show = || RawRequest::get("/picchio/runs/r-1");
    assert_eq!(rt.call(show()).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(rt.call(show().header("x-shop-password", "x")).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(rt.call(show().header("x-shop-password", "pw1")).await.body_text(), "/runs/r-1");
}

#[tokio::test]
async fn products_need_a_login() {
    let rt = LocalRuntime::builder(picchio_shop::app()).in_memory().secret("PASSWORD", "pw1").called_app("picchio", picchio()).build().unwrap();
    let list = || RawRequest::get("/category/tools?page=10");
    assert_eq!(rt.call(list()).await.status, StatusCode::SEE_OTHER);
    let r = rt.call(list().header("cookie", "shop-user=pw1")).await;
    assert!(r.status == StatusCode::OK && r.body_text().contains("tools-200") && !r.body_text().contains("Next page"));
    let post = |b: &'static str| RawRequest::post("/login").header("content-type", "application/x-www-form-urlencoded").with_body(b);
    assert_eq!(rt.call(post("user=picchio&password=pw1")).await.status, StatusCode::SEE_OTHER);
    assert_eq!(rt.call(post("user=picchio&password=x")).await.status, StatusCode::OK);
}
