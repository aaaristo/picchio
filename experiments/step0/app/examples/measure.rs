//! Runs one check without a cloud and prints the result: `measure https://example.com/ ...`. Made to run inside the
//! image with Chrome, with the limits of a `medium` job; `experiments/step0/measure.sh` does that.

use picchio_step0::{app, check, Input};
use rondine_jobs::prelude::*;
use rondine_local::LocalRuntime;

#[tokio::main]
async fn main() {
    let input = Input { pages: std::env::args().skip(1).collect() };
    let rt = LocalRuntime::builder(app()).in_memory().secret("TOKEN", "unused").build().expect("valid app");
    rt.ctx().job(check).start("measure", &input).await.expect("start");
    rt.drain_jobs().await.expect("drain");
    let run = rt.ctx().job(check).get("measure").await.expect("get").expect("a run");
    match (run.output, run.error) {
        (Some(r), _) => println!("{}", serde_json::to_string_pretty(&r).expect("JSON")),
        (None, e) => {
            eprintln!("{:?}: {e:?}", run.state);
            std::process::exit(1);
        }
    }
}
