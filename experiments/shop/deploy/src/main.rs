//! The test shop runs on this computer, and in every cloud whose account is in the environment. Picchio has to be deployed
//! first: the shop calls it in the environment with the same name.

use rondine_deploy::{aws, azure, cloudflare, gcp, local, prelude::*};

fn var(name: &str) -> Option<String> {
    std::env::var(format!("PICCHIO_{name}")).ok().filter(|v| !v.is_empty())
}

fn env(target: impl Into<Target>) -> Env {
    Env::new().secret("PASSWORD").target(target)
}

fn main() {
    let mut all = Environments::new().env("dev", env(local::target())).default_env("dev");
    if let (Some(account), Some(region), Some(profile)) = (var("AWS_ACCOUNT"), var("AWS_REGION"), var("AWS_PROFILE")) {
        all = all.env("aws", env(aws::target("aws").account(&account).region(&region).profile(&profile)));
    }
    if let (Some(tenant), Some(subscription), Some(region)) = (var("AZURE_TENANT"), var("AZURE_SUBSCRIPTION"), var("AZURE_REGION")) {
        all = all.env("azure", env(azure::target("azure").tenant(&tenant).subscription(&subscription).region(&region)));
    }
    if let (Some(project), Some(region)) = (var("GCP_PROJECT"), var("GCP_REGION")) {
        all = all.env("gcp", env(gcp::target("gcp").project(&project).region(&region)));
    }
    if let Some(account) = var("CLOUDFLARE_ACCOUNT") {
        all = all.env("cloudflare", env(cloudflare::target("cloudflare").account(&account)));
    }
    rondine_deploy::run(picchio_shop::app(), all)
}
