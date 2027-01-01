//! Where the service runs: on this computer, and on Cloudflare if the account is in the environment. The other clouds come
//! with the rest of step 3 of `DESIGN.md`.

use rondine_deploy::{cloudflare, local, prelude::*};

fn main() {
    let env = || Env::new().secret("TOKEN");
    let mut all = Environments::new().env("dev", env().target(local::target())).default_env("dev");
    if let Some(account) = std::env::var("PICCHIO_CLOUDFLARE_ACCOUNT").ok().filter(|v| !v.is_empty()) {
        all = all.env("cloudflare", env().target(cloudflare::target("cloudflare").account(&account)));
    }
    rondine_deploy::run(picchio_service::app(), all)
}
