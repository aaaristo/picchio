//! The test shop runs on this computer, and on Cloudflare if the account is in the environment.

use rondine_deploy::{cloudflare, local, prelude::*};

fn main() {
    let env = || Env::new().secret("PASSWORD");
    let mut all = Environments::new().env("dev", env().target(local::target())).default_env("dev");
    if let Some(account) = std::env::var("PICCHIO_CLOUDFLARE_ACCOUNT").ok().filter(|v| !v.is_empty()) {
        all = all.env("cloudflare", env().target(cloudflare::target("cloudflare").account(&account)));
    }
    rondine_deploy::run(picchio_shop::app(), all)
}
