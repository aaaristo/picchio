//! A shop for testing Picchio in the clouds, where it refuses the addresses of a developer's computer: a login, and five
//! categories with 200 products each. Nothing in it is real. The password only keeps others out of the test.

use rondine::prelude::*;

const PAGES: u32 = 10;
const PER_PAGE: u32 = 20;
const COOKIE: &str = "shop-user";

fn html(status: StatusCode, body: String) -> RawResponse {
    RawResponse::new(status).with_header("content-type", "text/html; charset=utf-8").with_body(format!("<!doctype html><html lang=en>{body}"))
}
fn to(path: &str) -> RawResponse {
    RawResponse::new(StatusCode::SEE_OTHER).with_header("location", path)
}

#[endpoint(GET "/robots.txt")]
pub async fn robots(_ctx: Ctx) -> ApiResult<RawResponse> {
    Ok(RawResponse::new(StatusCode::OK).with_header("content-type", "text/plain").with_body("User-agent: *\nDisallow: /private\n"))
}

#[endpoint(GET "/login")]
pub async fn show_login(_ctx: Ctx) -> ApiResult<RawResponse> {
    let form = "<title>Sign in</title><h1>Picchio test shop</h1><p>This is a technical test. Please don't enter anything.</p><form method=post><label>Name <input name=user></label><label>Password <input name=password type=password></label><button>Sign in</button></form>";
    Ok(html(StatusCode::OK, form.into()))
}

#[endpoint(POST "/login")]
pub async fn login(ctx: Ctx, req: RawRequest) -> ApiResult<RawResponse> {
    let password = ctx.secret("PASSWORD").await?;
    // the test's password only has letters and digits, so the form sends it as it is
    match !password.is_empty() && req.body == format!("user=picchio&password={password}").as_bytes() {
        true => Ok(to("/").with_header("set-cookie", &format!("{COOKIE}={password}; Path=/; HttpOnly; Secure; SameSite=Lax"))),
        false => Ok(html(StatusCode::OK, "<h1>Wrong name or password</h1>".into())),
    }
}

async fn signed_in(ctx: &Ctx, headers: &HeaderMap) -> ApiResult<bool> {
    let want = format!("{COOKIE}={}", ctx.secret("PASSWORD").await?);
    Ok(headers.get("cookie").and_then(|c| c.to_str().ok()).is_some_and(|c| c.split("; ").any(|c| c == want)))
}

#[endpoint(GET "/")]
pub async fn home(ctx: Ctx, headers: HeaderMap) -> ApiResult<RawResponse> {
    Ok(if signed_in(&ctx, &headers).await? { html(StatusCode::OK, "<title>Shop</title><h1>Hello picchio</h1>".into()) } else { to("/login") })
}

#[derive(Debug, Deserialize)]
pub struct Which {
    #[serde(default)]
    page: Option<u32>,
}

#[endpoint(GET "/category/{name}")]
pub async fn category(ctx: Ctx, headers: HeaderMap, Path(name): Path<String>, Query(q): Query<Which>) -> ApiResult<RawResponse> {
    if !signed_in(&ctx, &headers).await? {
        return Ok(to("/login"));
    }
    let page = q.page.unwrap_or(1);
    if !name.bytes().all(|b| b.is_ascii_lowercase()) || !(1..=PAGES).contains(&page) {
        return Ok(html(StatusCode::NOT_FOUND, "<h1>Not found</h1>".into()));
    }
    let items: String = (1..=PER_PAGE).map(|i| (page - 1) * PER_PAGE + i).map(|n| format!("<li class=product><h2>{name}-{n}</h2><b>{n}.00</b></li>")).collect();
    let next = if page < PAGES { format!("<a href='/category/{name}?page={}'>Next page</a>", page + 1) } else { String::new() };
    Ok(html(StatusCode::OK, format!("<title>{name}</title><ul>{items}</ul>{next}")))
}

// Picchio is private, so the test on a developer's computer can't call it. The shop can, and passes its requests on.

async fn pass_on(ctx: &Ctx, headers: &HeaderMap, call: rondine::calls::Call) -> ApiResult<RawResponse> {
    let password = ctx.secret("PASSWORD").await?;
    if password.is_empty() || headers.get("x-shop-password").and_then(|h| h.to_str().ok()) != Some(password.as_str()) {
        return Err(ApiError::unauthorized("only for the test"));
    }
    let r = call.await?;
    Ok(RawResponse::new(r.status).with_header("content-type", "application/json").with_body(r.body))
}

#[endpoint(PUT "/picchio/runs/{id}")]
pub async fn start_run(ctx: Ctx, headers: HeaderMap, Path(id): Path<String>, Json(run): Json<serde_json::Value>) -> ApiResult<RawResponse> {
    pass_on(&ctx, &headers, ctx.app("picchio").put(format!("/runs/{id}")).json(&run)).await
}

#[endpoint(GET "/picchio/runs/{id}")]
pub async fn show_run(ctx: Ctx, headers: HeaderMap, Path(id): Path<String>) -> ApiResult<RawResponse> {
    pass_on(&ctx, &headers, ctx.app("picchio").get(format!("/runs/{id}"))).await
}

#[endpoint(PUT "/picchio/login")]
pub async fn save_login(ctx: Ctx, headers: HeaderMap, Json(values): Json<serde_json::Value>) -> ApiResult<RawResponse> {
    pass_on(&ctx, &headers, ctx.app("picchio").put("/owners/test/logins/shop").json(&values)).await
}

pub fn app() -> App {
    App::new("picchio-shop").secret("PASSWORD").calls("picchio").endpoints(endpoints![robots, show_login, login, home, category, start_run, show_run, save_login])
}
