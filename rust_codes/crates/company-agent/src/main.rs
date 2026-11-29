use anyhow::{bail, ensure, Context, Result};
use clap::Parser;
use company_agent::{Agent, ClientModel, Config, Permissions, Role};
use std::{env, fs::File, io::Read, path::PathBuf};

#[derive(Parser)]
#[command(
    about = "Run a company assistant role through an OpenAI-compatible gateway. Read a task from stdin."
)]
struct Args {
    #[arg(long, default_value = "http://127.0.0.1:4000/v1")]
    base_url: String,
    /// Use this model for all roles without a routing override.
    #[arg(long, conflicts_with = "config")]
    model: Option<String>,
    /// JSON routing settings (model_name, role_models, max_steps, model_timeout_seconds).
    #[arg(long)]
    config: Option<PathBuf>,
    #[arg(long, value_enum, default_value = "coordinator")]
    role: Role,
    /// Allow a coordinator to invoke this specialist using the same caller API key.
    #[arg(long, value_enum)]
    delegate: Vec<Role>,
    /// Allow designated roles to read this one UTF-8 text, Markdown or CSV attachment.
    #[arg(long)]
    attach: Vec<PathBuf>,
    /// Authorize creating this exact new output file. Repeat for multiple files.
    #[arg(long)]
    output: Vec<PathBuf>,
}
#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let config: Config = match (args.config, args.model) {
        (Some(path), _) => serde_json::from_reader(File::open(path)?)?,
        (_, Some(model)) => Config::for_model(model),
        _ => bail!("supply --model or --config"),
    };
    let mut permissions = Permissions {
        delegate: args.delegate.into_iter().collect(),
        ..Default::default()
    };
    for path in args.output {
        permissions.outputs.add(path)?;
    }
    for path in args.attach {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .context("invalid attachment filename")?;
        ensure!(path.is_file(), "attachment must be a regular file");
        let mut bytes = Vec::new();
        File::open(&path)?.take(2_000_001).read_to_end(&mut bytes)?;
        permissions.attachments.insert(name, bytes)?;
    }
    let model = ClientModel::new(
        &args.base_url,
        env::var("LITELLM_API_KEY").context("set LITELLM_API_KEY to the caller's key")?,
    )?;
    let agent = Agent::new(config, model, permissions)?;
    let mut request = String::new();
    std::io::stdin()
        .take(128 * 1024 + 1)
        .read_to_string(&mut request)?;
    println!("{}", agent.run(args.role, &request).await?);
    Ok(())
}
