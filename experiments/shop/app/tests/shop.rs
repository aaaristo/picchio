use rondine::prelude::*;
use rondine_local::LocalRuntime;

#[tokio::test]
async fn products_need_a_login() {
    let rt = LocalRuntime::builder(picchio_shop::app()).in_memory().secret("PASSWORD", "pw1").build().unwrap();
    let list = || RawRequest::get("/category/tools?page=10");
    assert_eq!(rt.call(list()).await.status, StatusCode::SEE_OTHER);
    let r = rt.call(list().header("cookie", "shop-user=pw1")).await;
    assert!(r.status == StatusCode::OK && r.body_text().contains("tools-200") && !r.body_text().contains("Next page"));
    let post = |b: &'static str| RawRequest::post("/login").header("content-type", "application/x-www-form-urlencoded").with_body(b);
    assert_eq!(rt.call(post("user=picchio&password=pw1")).await.status, StatusCode::SEE_OTHER);
    assert_eq!(rt.call(post("user=picchio&password=x")).await.status, StatusCode::OK);
}
