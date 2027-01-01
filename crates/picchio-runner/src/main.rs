//! Runs a plan on this computer: `picchio-runner plan.json results/`.

use picchio::Plan;
use picchio_runner::Runner;
use std::path::Path;
use std::process::ExitCode;

async fn run() -> Result<(), String> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [plan, folder] = args.as_slice() else { return Err("usage: picchio-runner <plan.json> <folder for results>".into()) };
    let plan: Plan = serde_json::from_slice(&std::fs::read(plan).map_err(|e| format!("{plan}: {e}"))?).map_err(|e| format!("{plan}: {e}"))?;
    let folder = Path::new(folder);
    std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let report = Runner::new()?.run(&plan, folder).await?;
    let json = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
    std::fs::write(folder.join("result.json"), &json).map_err(|e| e.to_string())?;
    println!("{json}");
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
