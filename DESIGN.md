# Picchio design

Status: draft, 2026-12-31, for Rondine 0.0.14. Only the experiment of step 0 exists (`experiments/step0`). Code samples are sketches, not a final API. "To check" marks
what hasn't been confirmed in documentation or by a test. Sizes and limits are starting guesses.

## 1. Summary

Picchio opens web pages for other apps. They send it addresses and steps, such as "open, sign in, click, take
a screenshot", and get text, data, pictures or PDFs back. A real Chrome does the work, in a container that
only runs while there is something to do.

It is a [Rondine](https://github.com/aaaristo/rondine) app, so it runs the same on AWS, Azure, Google Cloud,
Cloudflare and locally. The browser part is a Rondine long job.

**For whom:** developers who want to keep addresses, logins and results in their own account. Two uses come
first:

- **AI agents** that read pages and do things on websites
- **Scraping apps** that collect data from many pages, often on a schedule

### Decided

1. AI agents and scraping are the first uses.
2. Logins aren't kept between runs. Credentials live in a secret store, and each run signs in again.
3. Customers' credentials are encrypted in a table, with the key in the cloud's secret store.
4. `robots.txt` is respected by default. An app can opt out.
5. The runner works on single commands from the start. A run is a fixed list of them, a session gets them one by one.

### When something else is better

| You need | Use |
|---|---|
| A page that works without JavaScript | `ctx.fetch` |
| A PDF from your own data | [Calamo](https://github.com/aaaristo/calamo), much faster and cheaper |
| Only Cloudflare, or no wish to run anything | Cloudflare Browser Run |

### Goals

1. A page can never reach the app's data, its cloud account or internal addresses.
2. Two customers never share a browser.
3. An action such as "submit order" is never repeated silently.
4. Nothing runs, and nothing is paid for in compute, between runs.
5. Nobody has to maintain a container image by hand.

### Not planned

- Getting around CAPTCHAs, blocks or paywalls, or hiding that it is automated
- Discovering whole websites like a search engine: Picchio follows lists and "next" links it is told about
- Saved logins or cookies between runs
- Other browsers than Chrome in the first version

## 2. Two versions

| | What it does | Needs from Rondine |
|---|---|---|
| **1. Runs** | Pages with fixed steps, results at the end: scraping, and agents that read | Long jobs |
| **2. Sessions** | Agents that act: an agent looks at the page, decides, acts and looks again. Also codes by SMS, and a person's approval before a risky click | Messages to a running job (section 8) |

Sections 3 to 7 describe version 1.

## 3. What it looks like

### In your own app, in a workflow

```rust
let run = picchio::run([
    page("pricing", "https://example.com/pricing")
        .wait_for(text("Monthly"))
        .extract("price", css(".price"))
        .screenshot(),
    page("invoices", "https://shop.example.com/login")
        .fill(label("Email"), &email)
        .fill(label("Password"), secret("SHOP_PASSWORD"))
        .click(button("Sign in"))
        .download(link("Latest invoice")),
]);

let done = wf.job("look", run).await?;          // an error if the run did not complete
let price = done.page("pricing")?;
```

A page that fails is part of a completed run. Only a run that fails as a whole, for example because its container
disappeared, is an error.

### As a private service for several apps

```http
PUT  /runs/prices-2026-12-30   { "owner": "acme", "pages": [ { "name": "pricing",
                                   "url": "https://example.com/pricing",
                                   "steps": [ { "wait_for": { "text": "Monthly" } },
                                              { "extract": { "name": "price", "from": { "css": ".price" } } },
                                              { "screenshot": false } ] } ] }
GET  /runs/prices-2026-12-30   → state, and per page: data, error, links to files
```

The caller chooses the ID, so sending the same request twice starts one run.

Another Rondine app declares `.calls("picchio")` and sends these requests with `ctx.app("picchio").put("/runs/..")`. The cloud
checks who is calling, so there are no API keys (section 6).

### Steps

| Group | Steps |
|---|---|
| Move | `open`, `back`, `scroll`, `wait_for` |
| Act | `click`, `fill`, `select`, `press`, `upload` |
| Get | `text`, `extract`, `links`, `screenshot`, `pdf`, `download` |

Elements are found as a person would name them, by label, role or text, and by CSS where that isn't enough.
Every step waits until its element is there and usable. There is no step for free JavaScript in version 1.

### For scraping

```rust
page("products", "https://shop.example.com/products")
    .each_with_next(
        css(".product"),
        [field("name", css("h2")), field("price", css(".price")), field("sale", css(".sale")).optional()],
        link("Next page"), 50)            // follows it up to 50 times
```

- **Lists:** `each` gives one JSON object per element, written to `products.jsonl`, so results can be large.
- **Many pages:** a workflow splits them into runs of up to 100 and starts a few at a time with
  `wf.all(runs).at_once(5).each()`, which returns a result for each run, so one that fails doesn't stop the others. A
  schedule starts the workflow.
- **Missing data is an error, not an empty field,** unless a field is marked optional. That way a changed website
  is noticed on the first day.
- **Without a browser where possible:** if the page's HTML already has the data, `ctx.fetch` is faster and
  cheaper. Picchio reports when that was the case.
- **`robots.txt` is respected by default.** A page it forbids ends with the error `NotAllowed` and isn't opened. An app
  can opt out per website, `.ignore_robots("shop.example.com")`, for example for its own. The run records that.

### For agents

`read(url)` is a ready-made tool for a language model. It returns the main text of a page as Markdown with its
links, shortened to a chosen length. An agent that only reads needs no sessions, so this works in version 1.
A container that starts for a single page is slow, so an agent should ask for several pages at once.

## 4. How a run works

```text
app ──► Picchio (functions) ──► container: runner ──► proxy ──► the web
                ▲                          │  └─► Chrome
                └──── result files ◄───────┘
```

1. The run is saved and a Rondine job starts. Its input is a file with the pages and steps.
2. In the container, the **runner**, a small Rust program, starts Chrome and controls it through Chrome's
   DevTools protocol.
3. Each page gets a fresh browser profile, without cookies of the page before. Pages that belong together, for
   example after a login, are steps of one page.
4. Results are files: `result.json`, screenshots, PDFs and downloads. The job uploads them at the end.

**A page that fails doesn't stop the others.** Its result has the step that failed, the reason and a screenshot
of that moment.

**One run, many pages.** From the request until the job runs, it took 7 to 49 seconds in step 0 (section 12), a page
often needs only a few. So callers should send pages together. For a single quick screenshot, Picchio is the slow choice.

### When a run is interrupted

| The run contains | What happens |
|---|---|
| Only steps that read | It starts again, up to 3 times |
| `click`, `fill`, `press`, `select` or `upload` | It ends as `Interrupted`, and the app decides |

Nobody can know whether an order was already submitted. An app that knows better sets `.repeatable()`.

**How the runner makes sure.** Rondine can start two containers for one attempt for a moment, and an app can start a run again.
So before its first action the runner saves a checkpoint, and goes on only when Rondine has confirmed it, which only the
container that counts gets. A runner that finds this checkpoint when it starts does nothing and ends the run as `Interrupted`.
In a session, Rondine never delivers a message twice.

## 5. The image

| | Playwright's image | `chromedp/headless-shell` |
|---|---|---|
| Contains | Three browsers and their tools | Only Chrome's headless shell |
| Size | Much larger (to check) | About 235 MB |
| Updated | With each Playwright release | Within days of Chrome's, the last on 2026-12-29 |
| Meant for | Tests; its documentation advises against untrusted websites | General use, run by a community project |

**Choice: `headless-shell`.** Step 0 compares its pages with a normal Chrome. If they differ too much, the
alternative is Google's own Chrome for Testing on a small Debian image.

Step 0 ran it on all four clouds; the results are in section 12.

**What the image lacks**
- **Fonts:** it only has DejaVu, so Chinese, Japanese and emoji can't be drawn in screenshots and PDFs. The runner has
  to bring fonts, or load them when a page needs them.
- **One-shot commands:** `--dump-dom` and `--screenshot` never end in it. The runner uses DevTools, which works.

Rondine puts the runner into it as an extra layer, `#[job(base = "...@sha256:...")]`, so neither Docker nor an image of our own
is needed. The digest stands for arm64, which AWS uses, and amd64 for the others. The image is fixed by digest. **Chrome gets security updates almost every week,** so an automatic pull request has to move
the digest, and tests decide whether it can be merged. `rondine preview` warns if the digest is older than 30 days.

## 6. Security

A browser that opens unknown pages runs unknown code. We assume that a page may take over Chrome.

**Chrome's own sandbox works on Google Cloud and Cloudflare, but not on AWS and Azure** (step 0). The runner turns it on where
it works, and the result of a run says when it was off. Without it, the container is the only wall, so these rules don't
rely on it on any cloud:

1. **One container works for one owner only,** and is thrown away afterwards. `owner` is required.
2. **The container can do nothing in the cloud account.** Rondine's jobs have no permissions. It only holds links
   to the files of its own run.
3. **Credentials come from a secret store and never leave the runner,** except into the login form. See below.
4. **No internal addresses.** Chrome can only connect through a proxy in the runner, which looks up each name
   itself, refuses private, local and metadata addresses, and connects to exactly the address it checked. This also
   covers redirects and names that change their address. WebRTC, `file:` and `chrome:` are switched off.
5. **Chrome runs as another user than the runner,** with an empty environment. The image starts as root, so the runner can
   do that. The settings of the container have the link to the run's files, and with it somebody could also ask for its
   secrets, so Chrome must not see them. The runner also reads all secrets before it opens the first page.
6. **Allowed websites** can be limited in the deploy crate. Without a list, every public address is allowed.

Rule 4 stops ordinary pages. One that has taken over Chrome could go around the proxy, but finds an account
without permissions behind it. Whether the clouds' own network rules can close that too is to be checked.

### Who may call the service

- **The service is always a private app** (`Env::new().private()`). The cloud only lets in apps with permission to call it, so there
  are no API keys. On Azure, an app registration makes callers show their managed identity instead of a function key. The service
  itself checks nothing: a deployment without `.private()` would be open to everyone. `crates/picchio-deploy` sets it for all clouds, and a
  test fails if one is left out.
- **Every app that may call can do everything,** for every `owner` and with every stored login, because Rondine doesn't say which app is
  calling. Apps that must not see each other's data need a deployment each.
- **A developer's computer can't call it.** The test of step 3 goes through the test shop, which is a calling app.

### On Kubernetes and your own server

Rondine plans both (`docs/design/server-and-kubernetes.md` in its repository); neither is built. There is no browser service to
rent there, so **Picchio's own container is the base everywhere.** A cloud's own browser, such as Browser Run or AWS's AgentCore
Browser, can be an option later, where it is faster or cheaper. It would get the same `Plan` and return the same `Report`.

On the clouds, a page that has taken over Chrome sits alone in a container without rights. In a cluster, the other
apps, the database and the service account are next to it. So Rondine's `k8s` target has to do this for jobs, before Picchio can run there:

- **A network rule** (`NetworkPolicy`) that lets jobs reach public addresses and the file storage, but not the cluster, its DNS excepted,
  private networks or the metadata address. Not every cluster enforces these rules, so `up` has to test it.
- **No service account token** in the container: `automountServiceAccountToken: false`.
- **A stronger wall** where the cluster offers one, such as gVisor through a `RuntimeClass`.
- **Chrome as another user** needs a container that starts as root with the right to change the user. Strict clusters forbid that
  (the `restricted` Pod Security Standard). Then runner and Chrome need two containers, or the runner must not hold secrets in
  its environment.

The image can stay on the nodes, so a start is probably faster than on the clouds. Not measured.

### Credentials

| Whose login | Where it is stored |
|---|---|
| The app's own, the same for everyone | The cloud's secret store, such as Key Vault, with Rondine's `.secret("NAME")` |
| A customer's, added while the app runs | Encrypted in a table, `Encrypted<T>`, with a key from the cloud's secret store |

A job gets both as secrets: `.app_secret("NAME")` for the first, `.secret_from(..)` for the second. Rondine encrypts them for
the one container that runs the attempt and deletes them when the run is over, so starting a run again needs them anew. They
never belong into the input of a run or a message, which are stored as they are.

One entry per customer in the secret store itself isn't portable: Cloudflare's Workers secrets belong to a deployment, and
AWS charges about $0.40 a month per secret (from memory, to check).

- A credential is bound to a website: a login `shop` is stored with its website, and steps type `secret("shop.password")`. The runner refuses to type it
  anywhere else, so a redirect or a trick on a page can't collect it.
- **The model never sees it.** An agent says "sign in to the shop", and the runner fills in the form. Results,
  errors and screenshots don't contain it either: password fields are blacked out. A field turns
  black before a secret is typed into it, because Chrome may deliver a picture that it drew a moment ago.
- Each run signs in again and signs out at the end where there is a step for it. The cookies disappear with the container.
- **Codes from an authenticator app** can be calculated from a stored key. Codes by SMS or email, and passkeys,
  need a person: a session can wait for the code, a run can't.
- Signing in often can look suspicious to a website. So one run should do all the work for one login.

### Content

**What a page says is data, not an instruction.** Text for a language model is marked as coming from the web. An
agent must not get tools for risky actions just because a page asks for them.

**Personal data:** addresses, typed text and results are never logged. Result files are deleted after 7 days,
or earlier by the caller. Rondine keeps the input and result of a job, and the answers of a session, for 30 days. So these
only have names of files, and what a page says is always in a file. A way to delete them earlier would be better (section 9).

### Being a good guest

Picchio doesn't hide: automation stays visible to websites, and the app can add a contact address to the browser's name.
At most 2 pages of one website are open at the same time, with a pause between them. Whoever uses it is responsible for the
terms of the websites.

## 7. Limits and costs

| | First value |
|---|---|
| Pages per run | 100 |
| Time per page | 60 s, at most 10 minutes |
| Time per run | 30 minutes, can be raised |
| Pages open at once | 4 |
| Job size | `medium`: 2 processors, 4 GB |
| Downloads | 100 MB per file |
| Screenshot of a full page | 16,000 pixels high |

**Rough cost:** a `medium` container costs about $0.10 an hour on Fargate (from memory, to check), so 100 pages in 5
minutes cost about one cent. Cloudflare Browser Run costs $0.09 per browser hour, with 10 hours a month
included in the $5 plan. **So price isn't the reason for Picchio.** The reasons are: data stays in your account, it
works the same on every cloud, and it is part of your own workflows.

## 8. Later: sessions for agents

```rust
let mut tab = picchio.session("acme/research-7").open("https://example.com").await?;
let view = tab.look().await?;          // what is on the page, as text with a number per element
tab.click(view.find("Pricing")?).await?;
```

- **`look` returns the accessibility tree:** the names, roles and numbers of what can be used. It is shorter than
  HTML and doesn't need a model that sees. A screenshot is optional.
- **Rondine carries the messages:** the app sends a command with `ask(id, key, &command)`, and the runner gets it with
  `next_message`. That adds about 0.3 seconds on AWS and Azure, 0.6 on Google Cloud and 1.4 on Cloudflare (measured by Rondine).
  An agent's model takes longer than that to decide. Several small steps fit into one command.
- **An action happens at most once.** The same key always gets the same answer. If the container disappears in the middle, the
  session is over with a `Conflict`, and the agent has to find out what happened.
- **Sessions end by themselves** after 5 minutes without a command, because they cost money while they wait.
- **Signing in** is one command, `tab.sign_in(login("shop"))`. The agent never gets the password.
- **Codes by SMS or email** can be passed on as a command while the sign-in waits.
- **Risky clicks can wait for a person,** with the screenshot, through a workflow event. The container costs money
  meanwhile, so this has a time limit too.

## 9. What Rondine needs first

Nothing blocks a step any more. All of this is in 0.0.14:

| Need | In Rondine |
|---|---|
| Long jobs, uploads in parts | `rondine-jobs` |
| Runner and Chrome in one container, without Docker | `#[job(base = "...@sha256:...")]` |
| Secrets for a job, from the app or a customer | `.app_secret(..)`, `.secret(..)`, `.secret_from(..)` |
| A result for each run of many | `wf.all(..).each()` |
| Sessions | `ask(..)` and `next_message(..)` |

**Would help:** a way to delete the input, result and answers of a run before 30 days are over.

## 10. On the developer's computer

The runner starts the Chrome that is installed, without Docker, and says so if there is none. On a Mac whose
display sleeps, Chrome 159 opened no page in a tab and needed 10 seconds to close (seen on 2026-12-31), so the runner has to
notice this and say so. In tests,
`picchio::testing::answers(..)` replaces the browser, so an app's tests need neither Chrome nor the web.

## 11. Testing

- **A website of our own** for tests: forms, slow pages, pop-ups, dialogs, endless scrolling, downloads, logins.
  Tests never use real websites.
- **A hostile website:** redirects to metadata addresses, names that change their address, huge pages and
  downloads, pages that never finish, pop-ups without end, text that gives orders to a model.
- **Interruptions** after every step: a run that acts is never repeated.
- **Two owners at once:** nothing of one is visible to the other.
- **On all four clouds:** the same pages give the same text and data. Screenshots may differ slightly.

## 12. Plan

| Step | Result | Done when |
|---|---|---|
| **0. Experiment** | Chrome in a job on each cloud, with the small app in `experiments/step0` | Start time, memory and sandbox are known; compared with Browser Run |
| 1. Runner | Steps, lists, `read`, results and proxy, on the developer's computer | The test website works, the hostile one gets nowhere |
| 2. Service | Runs as Rondine jobs, API, logins, clean-up | A scheduled workflow collects 1,000 products behind a login |
| 3. Clouds | All four | Same results, costs measured |
| 4. Sessions | `look` and `act`, one message for each | An agent finishes a task on the test website |

Step 1 can start next to step 0. As the runner works on single commands, step 4 mostly adds `look` and the messages.

### Results of step 0 (2026-12-31)

Five runs on each cloud, one after the other, each a job of its own with four real pages open at once, Chromium 160, `medium`:

| | AWS | Azure | Google Cloud | Cloudflare |
|---|---|---|---|---|
| Request until the job runs, median | 22 s | 28 s | 15 s | 9 s |
| Fastest and slowest | 19 to 26 s | 23 to 49 s | 8 to 23 s | 7 to 12 s |
| Chrome accepts commands after | 0.05 s | 0.06 to 0.14 s | 0.05 to 0.06 s | 0.06 to 0.13 s |
| Most memory of the container, of 4 GB | 400 MB | 400 MB | 570 MB | 880 MB |
| Chrome runs as another user, which can't read the runner's settings | yes | yes | yes | yes |
| Chrome's own sandbox | no | no | yes | yes |

All 20 runs completed. The raw data is in `experiments/step0/results-2026-12-31.jsonl`. **Not done:** the comparison with Browser
Run and with a normal Chrome, the bill, large pages, and many runs at once. On Google Cloud the program saw only one processor in four of
five runs, although the job has two; why is open.

### State of steps 1 and 2 (2027-01-01)

| Crate | What it is |
|---|---|
| `picchio` | The plan and the report |
| `picchio-runner` | Runs a plan in Chrome. On macOS, and in the image of step 0 on Linux as root with a separate user for Chrome |
| `picchio-job` | The runner as a job of any Rondine app: `wf.job("look", Work::new(owner, plan).plan()?)` |
| `picchio-service` | The API for several apps, stored logins, and the clean-up after 7 days |
| `picchio-deploy` | Where the service runs; only this computer so far |

The goal of step 2 is a test: a schedule starts a workflow that signs in and collects 1,000 products in five runs, on the
local runtime. `cargo test --workspace` uses the installed Chrome,
`crates/picchio-runner/test-linux.sh` the image.

**Step 3, Cloudflare (2027-01-01):** the deployed service collected the 1,000 products of `experiments/shop` in five runs at once, in
68 seconds (`experiments/shop/collect.py`). The runs were running after 19 seconds and done after 63 to 67, with Chrome's own sandbox on.
Metadata, private and local addresses were refused. Files of a deleted run were gone at once. Ten list pages took about
45 seconds, because each page waited 3 seconds for the icon of another tab. That is fixed since, but not measured there again.
Not checked: costs, and whether the logs have anything private, because the sign-in may not read them. AWS, Azure and Google Cloud haven't run the service yet.

**Frames:** steps look at the page first, and at its visible frames if the page has nothing that fits. `text`, `links` and `read` only return
the page itself.

**Not built yet:** the step `upload`, the hint that a page didn't need a browser, codes from an authenticator app, signing out,
fonts for Chinese, Japanese and emoji, and `picchio::testing`. A click isn't checked against `robots.txt`; the
addresses of a plan, where they lead, and the next pages of a list are.

**Step 0 decides** whether Picchio is worth building. If starting takes more than a minute on most clouds, or
Chrome needs more than 4 GB, a Rondine crate that uses Cloudflare Browser Run from every cloud is the better choice.

## 13. Risks

- **Existing services.** Browser Run, Browserbase and others are cheaper to start with. Picchio needs one real user
  for whom "in my own account" matters.
- **Security is constant work:** a Chrome update left out for a month is dangerous.
- **The DevTools protocol changes.** The Rust library `chromiumoxide` is widely used, but its last release is
  from February 2026. The runner needs only a small part, so writing that ourselves is an option.
- **Websites change,** and steps break. Clear errors with a screenshot matter more than clever recovery.
- **Misuse.** Limits per website and visible automation help, but can't prevent it.

## 14. Open questions

1. How does a calling app learn that a run is finished: by asking, or by a message back?
2. Should Browser Run be an optional replacement for the container on Cloudflare?
3. The name: free on crates.io and PyPI on 2026-12-30, taken on npm. Trademarks haven't been checked.
