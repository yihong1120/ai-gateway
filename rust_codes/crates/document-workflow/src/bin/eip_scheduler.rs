use clap::Parser;
use document_workflow::{
    Result,
    catalog::OutputCatalog,
    scheduler::{Completion, Scheduler},
};
use serde_json::json;
use std::{
    io::{BufRead, Write, stdin, stdout},
    time::Duration,
};
use tokio::sync::mpsc;

/// Drive the consented hourly EIP work queue through the WebUI host's private stdio.
#[derive(Parser)]
struct Args {
    #[arg(long)]
    slots: usize,
}

async fn run() -> Result<()> {
    let config = Args::parse();
    let catalog = OutputCatalog::from_env().await?;
    let Some(mut scheduler) = Scheduler::acquire(catalog, config.slots).await? else {
        println!("{}", json!({"standby":true}));
        return Ok(());
    };
    let (sender, mut responses) = mpsc::channel(config.slots);
    // A detached reader cannot hold the Tokio runtime open if the database
    // lease is lost while the parent is waiting for a heartbeat.
    std::thread::spawn(move || {
        for line in stdin().lock().lines() {
            if sender.blocking_send(line).is_err() {
                break;
            }
        }
    });
    loop {
        let accounts = scheduler.claim().await?;
        serde_json::to_writer(stdout().lock(), &json!({"claims":accounts}))?;
        println!();
        stdout().flush()?;
        tokio::select! {
            response=responses.recv()=>match response {
                Some(line)=> scheduler.complete(serde_json::from_str::<Completion>(&line?)?).await?,
                None=>return Ok(()),
            },
            _=tokio::time::sleep(Duration::from_secs(15))=>{}
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(_) => {
            eprintln!("EIP scheduler is unavailable.");
            std::process::ExitCode::FAILURE
        }
    }
}
