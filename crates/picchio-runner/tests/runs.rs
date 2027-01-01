//! Whole runs in a real Chrome, on the website of the tests. They need Chrome, but not the internet.

mod website;

use picchio::*;
use picchio_runner::proxy::Rules;
use picchio_runner::{Runner, Secret};
use serde_json::{json, Value};
use std::path::PathBuf;
use website::{Website, PASSWORD};

struct Folder(PathBuf);
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
impl Folder {
    fn new(name: &str) -> Self {
        let f = std::env::temp_dir().join(format!("picchio-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&f);
        std::fs::create_dir_all(&f).unwrap();
        Folder(f)
    }
    fn read(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.0.join(name)).unwrap()
    }
    fn lines(&self, name: &str) -> Vec<Value> {
        String::from_utf8(self.read(name)).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }
}

fn runner(site: &Website) -> Runner {
    let mut rules = Rules::default();
    for h in ["shop.test", "other.test", "broken.test", "none.test", "a.test", "b.test", "icon.test"] {
        rules = rules.with_test_website(h, site.address);
    }
    Runner::new().unwrap().rules(rules).secret("SHOP", Secret::new(PASSWORD, "shop.test"))
}

fn at(name: &str, path: &str) -> Page {
    page(name, format!("http://shop.test{path}"))
}

async fn run(name: &str, plan: Plan) -> (Report, Folder, Website) {
    let (site, folder) = (Website::start().await, Folder::new(name));
    let report = runner(&site).run(&plan, &folder.0).await.unwrap();
    (report, folder, site)
}

fn get<'a>(r: &'a Report, name: &str) -> &'a PageReport {
    r.pages.iter().find(|p| p.name == name).unwrap()
}
fn fine<'a>(r: &'a Report, name: &str) -> &'a PageReport {
    let p = get(r, name);
    assert!(p.error.is_none(), "{name}: {:?}", p.error);
    p
}
fn failure(r: &Report, name: &str) -> (Option<usize>, FailureKind) {
    let e = get(r, name).error.as_ref().unwrap_or_else(|| panic!("{name} should fail"));
    (e.step, e.kind)
}

#[tokio::test(flavor = "multi_thread")]
async fn signs_in_and_downloads() {
    let plan = Plan::new([
        at("invoices", "/login").fill(label("Email"), "me@shop.test").fill(label("Password"), secret("SHOP")).screenshot().click(button("Sign in")).extract("hello", css("h1")).download(link("Latest invoice")),
        at("stranger", "/account").extract("hello", css("h1")),
        at("echo", "/echo").fill(label("Password"), secret("SHOP")).text().extract("o", css("#o")).field(field("typed", css("input")).attribute("value").optional()),
        page("trick", "http://other.test/login").fill(label("Password"), secret("SHOP")),
    ]);
    let (r, folder, site) = run("login", plan).await;
    let p = fine(&r, "invoices");
    assert_eq!((p.title.as_str(), &p.data["hello"]), ("Account", &json!("Hello me")));
    let file = &p.files[1];
    assert_eq!((file.kind, file.original.as_deref(), file.size), (FileKind::Download, Some("invoice 7.pdf"), 16));
    assert_eq!(folder.read(&file.name), b"%PDF-1.4 invoice");
    assert_eq!(fine(&r, "stranger").data["hello"], "Please sign in", "each page has its own cookies");
    let e = fine(&r, "echo");
    assert_eq!((&e.data["o"], e.title.as_str(), &e.data["typed"]), (&json!("•••"), "•••", &Value::Null));
    assert!(!serde_json::to_string(&r).unwrap().contains(PASSWORD));
    assert_eq!(failure(&r, "trick"), (Some(0), FailureKind::NotAllowed));
    assert!(!site.requests.lock().unwrap().iter().any(|q| q.starts_with("other.test") && q.contains("s3cret")));
}

#[tokio::test(flavor = "multi_thread")]
async fn acts_like_a_person() {
    let plan = Plan::new([
        at("late", "/late").wait_for(text("price: 12")).click(button("Buy")).extract("p", css("p")),
        at("covered", "/covered").click(button("Go")),
        at("two", "/two").click(button("delete")),
        at("all", "/two").click(button("Delete all")),
        at("select", "/controls").select(label("Size"), "Large"),
        at("press", "/controls").fill(label("Search"), "x y").press("Enter"),
        at("confirm", "/controls").click(button("Ask")),
        at("alert", "/controls").click(button("Alert")),
        at("component", "/component").click(button("Inside")).extract("v", css(".v")),
        at("back", "/products").click(css("a[href='/p/12']")).back(),
    ]);
    let (r, _, _) = run("acts", plan).await;
    assert_eq!(fine(&r, "late").data["p"], "Bought");
    assert_eq!(failure(&r, "two"), (Some(0), FailureKind::Ambiguous));
    for (name, title) in [("covered", "clicked"), ("select", "l"), ("press", "found x y"), ("confirm", "yes"), ("alert", "after"), ("component", "deep click"), ("back", "Products")] {
        assert_eq!(fine(&r, name).title, title, "{name}");
    }
    assert_eq!(fine(&r, "component").data["v"], "Deep");
    fine(&r, "all");
}

#[tokio::test(flavor = "multi_thread")]
async fn collects() {
    let fields = || [field("name", css("h2")), field("url", link("Details")).attribute("href"), field("sale", css(".sale")).optional()];
    let plan = Plan::new([
        at("products", "/products").each_with_next(css(".product"), fields(), link("Next page"), 50),
        at("some", "/products").each_with_next(css(".product"), fields(), link("Next page"), 1),
        at("app", "/app-list").each_with_next(css("li"), [field("t", css("li"))], button("More"), 9),
        at("gap", "/gap").each(css("li"), [field("price", css("b"))]),
        at("scroll", "/endless").scroll(10).each(css("p"), [field("t", css("p"))]),
        at("article", "/article").read(10_000).links(),
        at("short", "/article").read(20),
        at("pictures", "/tall").screenshot().full_screenshot().pdf(),
    ]);
    let (r, folder, _) = run("collects", plan).await;
    assert_eq!(fine(&r, "products").items, Some(9));
    let l = folder.lines("products.jsonl");
    assert_eq!(l[0], json!({ "name": "Product 1-1", "url": "http://shop.test/p/11", "sale": "Sale" }));
    assert_eq!(l[8], json!({ "name": "Product 3-3", "url": "http://shop.test/p/33", "sale": null }));
    assert_eq!(fine(&r, "some").items, Some(6));
    fine(&r, "app");
    assert_eq!(folder.lines("app.jsonl").iter().map(|v| v["t"].as_str().unwrap().to_owned()).collect::<Vec<_>>(), ["a1", "a2", "b1", "b2", "c1", "c2"]);
    assert_eq!(failure(&r, "gap"), (Some(0), FailureKind::NotFound), "missing data is an error");
    assert_eq!(fine(&r, "scroll").items, Some(60));
    let a = fine(&r, "article");
    assert_eq!(a.data["markdown"], "# Big news\n\nFirst **bold** and [a link](http://shop.test/more).\n\n- One\n- Two\n  - Below\n\n| A | B |\n| --- | --- |\n| 1 | 2\\|3 |\n\n```\nlet x = 1;\nlet y;\n```");
    assert_eq!(a.data["links"], json!([{ "text": "Home", "url": "http://shop.test/" }, { "text": "a link", "url": "http://shop.test/more" }]));
    assert_eq!(fine(&r, "short").data["markdown"].as_str().unwrap().chars().count(), 21);
    let files: Vec<_> = fine(&r, "pictures").files.iter().map(|f| folder.read(&f.name)).collect();
    let height = |png: &[u8]| u32::from_be_bytes(png[20..24].try_into().unwrap());
    assert_eq!(height(&files[1]), 16_000);
    assert!(height(&files[0]) < 1000 && files[2].starts_with(b"%PDF"));
}

#[tokio::test(flavor = "multi_thread")]
async fn works_in_frames() {
    let plan = Plan::new([
        at("banner", "/with-banner").click(button("Accept all")).click(button("Buy")),
        at("covered", "/with-banner").click(button("Buy")),
        at("card", "/pay").wait_for(text("card details")).fill(label("Card number"), "42").press("Enter").extract("first", css("li b")).each(css("li"), [field("n", css("b"))]),
        at("click", "/pay").click(button("Pay")),
        at("two", "/two-frames").click(button("Pay")),
    ]);
    let (r, _, _) = run("frames", plan).await;
    assert_eq!(fine(&r, "banner").title, "bought");
    assert_eq!(failure(&r, "covered"), (Some(0), FailureKind::TimedOut));
    let p = fine(&r, "card");
    assert_eq!((p.title.as_str(), &p.data["first"], p.items), ("paid 42", &json!("1"), Some(2)));
    assert_eq!(fine(&r, "click").title, "clicked");
    assert_eq!(failure(&r, "two"), (Some(0), FailureKind::Ambiguous));
}

/// Whether the field, which fills 400 x 200 pixels, is black everywhere.
fn is_black(png: &[u8]) -> bool {
    let mut r = png::Decoder::new(std::io::Cursor::new(png)).read_info().unwrap();
    let mut b = vec![0; r.output_buffer_size().unwrap()];
    let i = r.next_frame(&mut b).unwrap();
    let n = i.color_type.samples();
    (5..195).all(|y| (5..395).all(|x| b[y * i.line_size + x * n..][..3] == [0, 0, 0]))
}

#[tokio::test(flavor = "multi_thread")]
async fn pictures_hide_secrets() {
    let plan = Plan::new([
        at("open", "/key").fill(label("Key"), "visible").screenshot(),
        at("secret", "/key").fill(label("Key"), secret("SHOP")).screenshot().full_screenshot().extract("still", css("input")),
        page("frame", "http://other.test/key-frame").fill(label("Key"), secret("SHOP")).screenshot(),
        page("error", "http://a.test/key-frame").fill(label("Key"), secret("SHOP")).click(button("Nothing")),
        at("wrong", "/wrong-key-frame").fill(label("Key"), secret("SHOP")),
    ]);
    let (r, folder, _) = run("pictures", plan).await;
    let black = |p: &PageReport, i: usize| is_black(&folder.read(&p.files[i].name));
    assert!(!black(fine(&r, "open"), 0), "or the test sees nothing");
    let s = fine(&r, "secret");
    assert!(black(s, 0) && black(s, 1));
    assert_eq!(s.data["still"], "•••");
    assert!(black(fine(&r, "frame"), 0));
    assert!(black(get(&r, "error"), 0));
    assert_eq!(failure(&r, "wrong"), (Some(0), FailureKind::NotAllowed));
}

#[tokio::test(flavor = "multi_thread")]
async fn does_not_wait_for_icons() {
    let open = |n: &str| (0..5).fold(page(n, "http://icon.test/"), |p, i| p.open(format!("http://icon.test/?{i}"))).text();
    let begun = std::time::Instant::now();
    let (r, _, _) = run("icons", Plan::new([open("a"), open("b")])).await;
    fine(&r, "a");
    fine(&r, "b");
    // with the wait it would be more than 15 seconds
    assert!(begun.elapsed().as_secs() < 12, "{:?}", begun.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
async fn respects_websites() {
    let plan = Plan::new([
        at("ok", "/agent").text(),
        at("half", "/half").text(),
        at("forbidden", "/forbidden").text(),
        at("named", "/not-for-picchio").text(),
        at("redirect", "/to-forbidden").text(),
        page("broken", "http://broken.test/"),
        page("none", "http://none.test/forbidden").text(),
        page("own", "http://a.test/forbidden").text(),
        at("missing", "/missing"),
        at("absent", "/").extract("x", css(".not-there")),
    ])
    .ignore_robots("a.test");
    let (r, folder, site) = run("respects", plan).await;
    let agent = fine(&r, "ok").data["text"].as_str().unwrap();
    assert!(agent.contains("Chrome") && agent.contains("Picchio/"), "{agent}");
    assert_eq!(fine(&r, "half").data["text"], "a\u{fffd}b");
    for n in ["forbidden", "named", "redirect"] {
        assert_eq!(failure(&r, n), (None, FailureKind::NotAllowed), "{n}");
        assert!(get(&r, n).data.is_empty());
    }
    assert_eq!(site.count("shop.test GET /not-for-picchio"), 0);
    assert_eq!(failure(&r, "broken"), (None, FailureKind::Unreachable));
    assert!(!fine(&r, "none").ignored_robots);
    assert!(fine(&r, "own").ignored_robots);
    assert_eq!(failure(&r, "missing"), (None, FailureKind::Unreachable));
    assert_eq!(failure(&r, "absent"), (Some(0), FailureKind::NotFound));
    let shot = &get(&r, "absent").files[0];
    assert_eq!(shot.kind, FileKind::ErrorScreenshot);
    assert!(folder.read(&shot.name).starts_with(b"\x89PNG"));
    assert_eq!(site.count("shop.test GET /robots.txt"), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn hostile_pages_get_nowhere() {
    let plan = Plan::new([
        page("metadata", "http://169.254.169.254/").text(),
        page("https", "https://127.0.0.1/").text(),
        page("redirect", "http://a.test/to-metadata").text(),
        page("click", "http://a.test/click-metadata").click(link("Go")).text(),
        page("steal", "http://b.test/steal").wait_for(text("got:")).extract("got", css("#r")),
        page("popups", "http://b.test/popups").click(button("Go")).text(),
        page("dialogs", "http://none.test/dialogs").text(),
        page("tricks", "http://none.test/tricks").text().extract("p", css("p")),
        page("frames", "http://none.test/many-frames").click(text("Text")).text().timeout(40),
        page("hang", "http://other.test/hang").wait_for(text("nothing")).timeout(6),
        page("never", "http://other.test/never").text().timeout(40),
        at("huge", "/huge-download").download(link("Get")),
        at("after", "/").text(),
    ])
    .ignore_robots("169.254.169.254")
    .ignore_robots("127.0.0.1");
    let (r, folder, site) = run("hostile", plan).await;
    for n in ["metadata", "https", "redirect"] {
        assert_eq!(failure(&r, n), (None, FailureKind::NotAllowed), "{n}");
    }
    assert_eq!(failure(&r, "click"), (Some(0), FailureKind::NotAllowed));
    assert_eq!(fine(&r, "steal").data["got"], "got:");
    assert_eq!(site.count("127.0.0.1") + site.count("localhost"), 0, "nothing reached this computer");
    assert_eq!(fine(&r, "popups").title, "opened");
    assert_eq!(fine(&r, "dialogs").data["text"], "Text");
    assert_eq!(fine(&r, "tricks").data, *json!({ "text": "Real", "p": "Real" }).as_object().unwrap());
    assert_eq!(fine(&r, "frames").data["text"], "Text");
    assert_eq!(failure(&r, "hang").1, FailureKind::TimedOut);
    assert_eq!(fine(&r, "never").data["text"], "The start");
    assert_eq!(failure(&r, "huge"), (Some(0), FailureKind::TooLarge));
    assert!(!folder.0.join("huge.1.bin").exists());
    fine(&r, "after");
}

#[tokio::test(flavor = "multi_thread")]
async fn says_early_what_is_wrong() {
    let (site, folder) = (Website::start().await, Folder::new("early"));
    let e = runner(&site).run(&Plan::new([at("a", "/login").fill(label("Password"), secret("NOBODY"))]), &folder.0).await.unwrap_err();
    assert!(e.contains("NOBODY"));
    assert!(site.requests.lock().unwrap().is_empty());
}
