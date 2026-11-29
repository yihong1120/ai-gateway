mod config;
mod distribution;
mod identity_bundle;
mod migrate;
mod native;
mod production_upgrade;

use clap::{Parser, Subcommand, ValueEnum};
use config::Result;
use regex::Regex;
use std::{
    collections::BTreeMap,
    env,
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Command, ExitCode},
};

#[derive(Parser)]
#[command(
    name = "ai-gateway",
    about = "Validate, migrate and execute service-scoped deployment configuration"
)]
struct Cli {
    #[arg(long)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    action: Action,
}
#[derive(Subcommand)]
enum Action {
    /// Start selected Rust services or prepare their workflow databases.
    Native(native::Native),
    /// Build a reproducible Company AI source release.
    CompanyAiRelease(distribution::Release),
    /// Build, verify or stage the legacy identity/BFF source bundle.
    IdentityBundle(identity_bundle::Args),
    /// Validate and stage a production upgrade.
    ProductionUpgrade(production_upgrade::Args),
    Check,
    Migrate {
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    Exec {
        service: String,
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    Compose {
        #[arg(long)]
        project: Option<String>,
        profile: Profile,
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
}
#[derive(Clone, Copy, ValueEnum)]
enum Profile {
    Litellm,
    LocalModel,
    Ocr,
    Files,
    DevDb,
    Images,
}
impl Profile {
    fn settings(
        self,
    ) -> (
        &'static str,
        Option<&'static str>,
        &'static str,
        &'static [&'static str],
    ) {
        match self {
            Self::Litellm => (
                "litellm",
                Some("litellm"),
                "ai-gateway",
                &[
                    "LITELLM_DATABASE_URL",
                    "LITELLM_MASTER_KEY",
                    "VERTEX_CREDENTIALS",
                ],
            ),
            Self::LocalModel => (
                "local-model",
                Some("local_inference"),
                "local-model",
                &[
                    "LOCAL_INFERENCE_IMAGE",
                    "LOCAL_INFERENCE_MODEL_PATH",
                    "LOCAL_INFERENCE_CONFIG_PATH",
                ],
            ),
            Self::Ocr => (
                "ocr",
                Some("ocr"),
                "paddleocr-vl16",
                &[
                    "OCR_INFERENCE_IMAGE",
                    "OCR_MODEL_PATH",
                    "OCR_INFERENCE_CONFIG_PATH",
                ],
            ),
            Self::Files => (
                "files",
                Some("fileserver"),
                "ai-gateway",
                &["FILESERVER_ROOT"],
            ),
            Self::DevDb => ("dev-db", None, "ai-gateway-dev", &["DEV_CONFIG_DIR"]),
            Self::Images => ("images", None, "ai-gateway-build", &[]),
        }
    }
}

fn value(values: &BTreeMap<String, String>, k: &str) -> Option<String> {
    values.get(k).cloned().or_else(|| env::var(k).ok())
}

fn execute(args: Cli) -> Result<()> {
    let path = args.config.as_deref();
    match args.action {
        Action::Native(native) => native::execute(native, path)?,
        Action::CompanyAiRelease(args) => distribution::run(args).map_err(|e| eprintln!("{e}"))?,
        Action::IdentityBundle(args) => identity_bundle::run(args).map_err(|e| eprintln!("{e}"))?,
        Action::ProductionUpgrade(args) => {
            production_upgrade::execute(args).map_err(|e| eprintln!("{e}"))?
        }
        Action::Check => {
            let settings = config::read(&config::file_path(path)?)?;
            println!(
                "Configuration valid: {}",
                settings.into_keys().collect::<Vec<_>>().join(", ")
            );
        }
        Action::Migrate { root } => {
            let counts = migrate::import(&root, path)?;
            println!(
                "Imported service key counts: {}",
                serde_json::to_string(&counts).map_err(|_| ())?
            );
        }
        Action::Exec { service, command } => {
            let values = config::environment(&service, path)?;
            let pattern = Regex::new(r"\{([A-Z][A-Z0-9_]*)\}").unwrap();
            let mut expanded = Vec::new();
            for argument in command {
                let mut missing = false;
                let argument = pattern.replace_all(&argument, |cap: &regex::Captures| {
                    value(&values, &cap[1]).unwrap_or_else(|| {
                        missing = true;
                        String::new()
                    })
                });
                if missing {
                    return Err(());
                }
                expanded.push(argument.into_owned());
            }
            let _ = Command::new(&expanded[0])
                .args(&expanded[1..])
                .envs(values)
                .exec();
            return Err(());
        }
        Action::Compose {
            project,
            profile,
            command,
        } => {
            let (name, section, default_project, required) = profile.settings();
            let source = env::current_dir()
                .map_err(|_| ())?
                .join("docker-compose.yml");
            if !source.is_file() || command[0].starts_with('-') {
                return Err(());
            }
            let values = match section {
                Some(section) => config::environment(section, path)?,
                None => BTreeMap::from([("PYTHON_DOTENV_DISABLED".into(), "1".into())]),
            };
            if matches!(
                command[0].as_str(),
                "up" | "run" | "create" | "start" | "restart"
            ) && required
                .iter()
                .any(|k| value(&values, k).is_none_or(|v| v.trim().is_empty()))
            {
                return Err(());
            }
            let _ = Command::new("docker")
                .args(["compose", "--env-file", "/dev/null", "-f"])
                .arg(source)
                .args([
                    "-p",
                    project.as_deref().unwrap_or(default_project),
                    "--profile",
                    name,
                ])
                .args(command)
                .envs(values)
                .exec();
            return Err(());
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    if execute(Cli::parse()).is_err() {
        eprintln!("Configuration operation failed; check file, section and command settings.");
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    }
}
