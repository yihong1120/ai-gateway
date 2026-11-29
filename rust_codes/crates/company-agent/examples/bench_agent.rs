//! Warm-process driver for the synthetic Python/Rust Agent benchmark.
use anyhow::{ensure, Context, Result};
use company_agent::{Agent, ClientModel, Config, Permissions, Role};
use serde_json::json;
use std::{
    io::{self, BufRead, Write},
    time::Instant,
};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let port = std::env::args()
        .nth(1)
        .context("fixture port required")?
        .parse::<u16>()?;
    ensure!(port > 0, "invalid fixture port");
    let client = ClientModel::new(
        &format!("http://127.0.0.1:{port}/v1"),
        "synthetic-benchmark".into(),
    )?;
    let agent = Agent::new(
        Config::for_model("fixture-local".into()),
        client,
        Permissions::default(),
    )?;
    let stdout = io::stdout();
    for line in io::stdin().lock().lines() {
        let task = line?;
        let start = Instant::now();
        let answer = agent.run(Role::Coordinator, &task).await?;
        writeln!(
            stdout.lock(),
            "{}",
            json!({"elapsed_ms":start.elapsed().as_secs_f64()*1000.0,"answer":answer})
        )?;
        stdout.lock().flush()?;
    }
    Ok(())
}
