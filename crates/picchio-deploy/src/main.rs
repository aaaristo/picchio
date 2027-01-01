//! Where the service runs. So far only on this computer; the clouds come with step 3 of `DESIGN.md`.

use rondine_deploy::{local, prelude::*};

fn main() {
    let dev = Env::new().secret("TOKEN").target(local::target());
    rondine_deploy::run(picchio_service::app(), Environments::new().env("dev", dev).default_env("dev"))
}
