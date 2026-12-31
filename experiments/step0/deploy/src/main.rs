//! Where the experiment runs: on this computer, and in every cloud whose account is in the environment. Copy
//! `accounts.example.env` to `accounts.env` for that; git ignores it.

use rondine_deploy::{aws, azure, cloudflare, gcp, local, prelude::*};

fn main() {
    rondine_deploy::run(picchio_step0::app(), environments())
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn environments() -> Environments {
    let env = || Env::new().secret("TOKEN");
    let mut all = Environments::new().env("dev", env().target(local::target())).default_env("dev");
    if let (Some(account), Some(region), Some(profile)) = (var("STEP0_AWS_ACCOUNT"), var("STEP0_AWS_REGION"), var("STEP0_AWS_PROFILE")) {
        all = all.env("aws", env().target(aws::target("aws").account(&account).region(&region).profile(&profile)));
    }
    if let (Some(tenant), Some(subscription), Some(region)) = (var("STEP0_AZURE_TENANT"), var("STEP0_AZURE_SUBSCRIPTION"), var("STEP0_AZURE_REGION")) {
        all = all.env("azure", env().target(azure::target("azure").tenant(&tenant).subscription(&subscription).region(&region)));
    }
    if let (Some(project), Some(region)) = (var("STEP0_GCP_PROJECT"), var("STEP0_GCP_REGION")) {
        all = all.env("gcp", env().target(gcp::target("gcp").project(&project).region(&region)));
    }
    if let Some(account) = var("STEP0_CLOUDFLARE_ACCOUNT") {
        all = all.env("cloudflare", env().target(cloudflare::target("cloudflare").account(&account)));
    }
    all
}
