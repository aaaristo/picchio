//! Where the service runs: on this computer, and in every cloud whose account is in the environment.

use rondine_deploy::{aws, azure, cloudflare, gcp, local, prelude::*};

fn main() {
    rondine_deploy::run(picchio_service::app(), environments(|name| std::env::var(format!("PICCHIO_{name}")).ok().filter(|v| !v.is_empty())))
}

/// Every deployment in a cloud starts here. The service doesn't check who is calling, so without `private` anyone could
/// use it and every stored login.
fn cloud(target: impl Into<Target>) -> Env {
    Env::new().private().target(target)
}

fn environments(var: impl Fn(&str) -> Option<String>) -> Environments {
    let mut all = Environments::new().env("dev", Env::new().target(local::target())).default_env("dev");
    if let (Some(account), Some(region), Some(profile)) = (var("AWS_ACCOUNT"), var("AWS_REGION"), var("AWS_PROFILE")) {
        all = all.env("aws", cloud(aws::target("aws").account(&account).region(&region).profile(&profile)));
    }
    // with the registration, callers show their managed identity instead of a function key
    if let (Some(tenant), Some(subscription), Some(region)) = (var("AZURE_TENANT"), var("AZURE_SUBSCRIPTION"), var("AZURE_REGION")) {
        all = all.env("azure", cloud(azure::target("azure").tenant(&tenant).subscription(&subscription).region(&region).app_registration("picchio")));
    }
    if let (Some(project), Some(region)) = (var("GCP_PROJECT"), var("GCP_REGION")) {
        all = all.env("gcp", cloud(gcp::target("gcp").project(&project).region(&region)));
    }
    if let Some(account) = var("CLOUDFLARE_ACCOUNT") {
        all = all.env("cloudflare", cloud(cloudflare::target("cloudflare").account(&account)));
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_cloud_deployment_is_private() {
        let var = |name: &str| {
            Some(match name {
                "AWS_ACCOUNT" => "123456789012",
                "AWS_REGION" => "eu-west-1",
                "AZURE_TENANT" | "AZURE_SUBSCRIPTION" => "00000000-0000-0000-0000-000000000001",
                "AZURE_REGION" => "italynorth",
                "GCP_REGION" => "europe-west1",
                "CLOUDFLARE_ACCOUNT" => "0123456789abcdef0123456789abcdef",
                _ => "some-name",
            }.to_owned())
        };
        let d = rondine_deploy::describe(&picchio_service::app(), &environments(var));
        assert_eq!(d.errors, Vec::<String>::new());
        for e in &d.environments {
            assert!(e.private || e.targets.iter().all(|t| matches!(t, Target::Local(_))), "`{}` is open to everyone", e.name);
        }
        assert_eq!(d.environments.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["dev", "aws", "azure", "gcp", "cloudflare"]);
    }
}
