//! In-place upgrade for the single existing production host. Its registry remains authoritative.
pub(super) mod files;
mod postgres;
mod runner;
#[cfg(test)]
mod tests;

use super::{ORIGIN, Source};
use anyhow::{Context, Result, ensure};
use files::{Owner, directory, read, write};
use runner::{Runner, System};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    ffi::{CStr, CString},
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
};

const SERVICE: &str = "company-ai-access.service";
const OWNER: &str = "changdar02";
const HOSTNAME: &str = "changdar02-System-Product-Name";
const VALIDATE: &str = concat!(
    "import sys,os,json;sys.path.insert(0,sys.argv[1]);",
    "os.environ.update(json.load(open(sys.argv[2])));",
    "from examples.company_ai_access.config import Settings;",
    "s=Settings.from_env();assert s.codex_models==s.models and s.models;",
    "from examples.company_ai_access.app import create_app;create_app()"
);

struct Paths {
    home: PathBuf,
    nginx: PathBuf,
    dropin: PathBuf,
    backups: PathBuf,
}
impl Paths {
    fn on(root: &Path) -> Self {
        Self {
            home: root.join("home/changdar02"),
            nginx: root.join("etc/nginx/snippets/company-ai-production.conf"),
            dropin: root
                .join("etc/systemd/system/company-ai-access.service.d/20-codex-release.conf"),
            backups: root.join("var/backups/company-ai-access"),
        }
    }
}

fn json_bytes(v: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(v)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn commands<const N: usize>(program: &str, args: [&str; N]) -> Command {
    let mut c = Command::new(program);
    c.args(args);
    c
}
fn run_as(python: &Path) -> Command {
    let mut c = commands("runuser", ["-u", OWNER, "--"]);
    c.arg(python).arg("-B");
    c
}

fn host_guard(uid: u32, name: &[u8]) -> Result<()> {
    ensure!(
        uid == 0 && name == HOSTNAME.as_bytes(),
        "run as root on the verified production B host"
    );
    Ok(())
}
fn actual_owner() -> Result<Owner> {
    let name = CString::new(OWNER)?;
    let mut result = std::ptr::null_mut();
    let mut data = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut buffer = vec![0u8; 16384];
    let code = unsafe {
        libc::getpwnam_r(
            name.as_ptr(),
            data.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut result,
        )
    };
    ensure!(
        code == 0 && !result.is_null(),
        "expected the existing production service account"
    );
    let data = unsafe { data.assume_init() };
    Ok((data.pw_uid, data.pw_gid))
}
pub(super) fn execute(source: &Source, codex: &str, smoke: &Path) -> Result<()> {
    let mut hostname = [0 as libc::c_char; 256];
    ensure!(
        unsafe { libc::gethostname(hostname.as_mut_ptr(), hostname.len()) } == 0,
        "could not identify deployment host"
    );
    ensure!(hostname.contains(&0), "invalid deployment hostname");
    host_guard(
        unsafe { libc::geteuid() },
        unsafe { CStr::from_ptr(hostname.as_ptr()) }.to_bytes(),
    )?;
    unsafe {
        libc::umask(0o077);
    }
    let owner = actual_owner()?;
    let mut system = System::new()?;
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let result = upgrade(
        source,
        codex,
        smoke,
        &Paths::on(Path::new("/")),
        (0, 0),
        owner,
        &stamp,
        &mut system,
    )?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

struct Candidate(PathBuf);
impl Drop for Candidate {
    fn drop(&mut self) {
        let _ = files::remove(&self.0);
    }
}

#[allow(clippy::too_many_arguments)]
fn upgrade(
    source: &Source,
    codex: &str,
    smoke: &Path,
    paths: &Paths,
    root: Owner,
    owner: Owner,
    stamp: &str,
    run: &mut impl Runner,
) -> Result<Value> {
    ensure!(
        super::version(codex) && super::version(&source.source_version),
        "expected stable Codex and source release versions"
    );
    let config = paths.home.join(".config/company-ai-access/production.json");
    let state = paths.home.join(".local/share/company-ai-access");
    let key = state.join("access.key");
    let backup_root = directory(&paths.backups, Some((0o700, root)))?;
    ensure!(
        backup_root.metadata()?.uid() == root.0 && backup_root.metadata()?.mode() & 0o077 == 0,
        "backup directory is not private"
    );
    backup_root
        .try_lock()
        .context("another production upgrade is active")?;
    let (config_data, meta) = read(&config)?;
    ensure!(
        meta.mode() & 0o077 == 0,
        "production configuration must be private"
    );
    let mut values: Value = serde_json::from_slice(&config_data)?;
    ensure!(
        values["AI_ACCESS_ENVIRONMENT"] == "production"
            && values["AI_ACCESS_ORIGIN"] == ORIGIN
            && values["AI_ACCESS_LITELLM_URL"] == "http://127.0.0.1:4000"
            && values["AI_ACCESS_MODELS"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
            && values["AI_ACCESS_STATE_DIR"].as_str().map(Path::new) == Some(state.as_path()),
        "unexpected production environment, model policy or registry"
    );
    let dsn = values["AI_ACCESS_DATABASE_URL"]
        .as_str()
        .filter(|v| !v.is_empty())
        .context("existing production PostgreSQL registry is required")?;
    let db_env = postgres::environment(dsn)?;
    let schema = values
        .get("AI_ACCESS_DB_SCHEMA")
        .map(|v| v.as_str().context("invalid PostgreSQL schema"))
        .transpose()?
        .unwrap_or("company_ai_access")
        .to_owned();
    let original_key = Sha256::digest(read(&key)?.0);
    let backup = paths.backups.join(stamp);
    files::exclusive_dir(&backup, root)?;
    let active = run.call(commands("systemctl", ["is-active", SERVICE]), &backup, None)?;
    ensure!(
        std::str::from_utf8(&active)?.trim() == "active",
        "expected existing access service to be active"
    );
    let release = paths
        .home
        .join("company-ai-access-releases")
        .join(format!("{}-codex-{codex}-{stamp}", source.source_version));
    let nginx_candidate = backup.join("candidate-nginx.conf");
    let staged = super::stage(source, &release, &paths.nginx, &nginx_candidate)?;
    let antigravity = staged["antigravity_installer_verified"]
        .as_bool()
        .context("missing release verification")?;
    let installer = staged["windows_installer_present"]
        .as_bool()
        .context("missing installer verification")?;
    let mut smoke_bytes = Vec::new();
    super::file(smoke)?.read_to_end(&mut smoke_bytes)?;
    write(&backup.join("smoke.py"), &smoke_bytes, root, 0o600)?;
    let validation = paths
        .home
        .join(".local/state/company-ai-deployments")
        .join(stamp);
    directory(validation.parent().unwrap(), Some((0o700, owner)))?;
    files::exclusive_dir(&validation, owner)?;
    let smoke_user = validation.join("smoke.py");
    write(&smoke_user, &smoke_bytes, owner, 0o600)?;
    values["AI_ACCESS_CODEX_RELEASE"] = json!(codex);
    values["AI_ACCESS_CODEX_CATALOG"] =
        json!(release.join("examples/company_ai_access/codex-models.example.json"));
    let candidate_bytes = json_bytes(&values)?;
    let candidate = Candidate(validation.join("candidate-config.json"));
    write(&candidate.0, &candidate_bytes, owner, 0o600)?;
    let python = paths.home.join(".conda/envs/webui_env/bin/python");
    let mut validate = run_as(&python);
    validate
        .args(["-c", VALIDATE])
        .arg(&release)
        .arg(&candidate.0);
    run.call(validate, &backup, None)?;
    ensure!(
        read(&config)?.0 == config_data && Sha256::digest(read(&key)?.0) == original_key,
        "production configuration or registry key changed during preflight"
    );
    let unit = format!(
        "[Service]\nWorkingDirectory={}\nExecStart=\nExecStart={} {}\n",
        release.display(),
        python.display(),
        release
            .join("examples/company_ai_access/deployment/production/run.py")
            .display()
    );
    let receipts = files::receipts(&[&config, &paths.nginx, &paths.dropin], &backup, root)?;
    let mut stop_requested = false;
    let switched = (|| -> Result<Value> {
        write(&paths.nginx, &read(&nginx_candidate)?.0, root, 0o644)?;
        run.call(commands("/usr/sbin/nginx", ["-t"]), &backup, None)?;
        // A cancelled stop can take effect even when the client never receives its reply.
        stop_requested = true;
        run.call(commands("systemctl", ["stop", SERVICE]), &backup, None)?;
        files::backup_tree(&state, &backup.join("registry"), root)?;
        let mut dump = commands("pg_dump", ["--format=custom", "--schema", &schema]);
        for (k, _) in std::env::vars_os().filter(|(k, _)| k.as_encoded_bytes().starts_with(b"PG")) {
            dump.env_remove(k);
        }
        dump.envs(db_env);
        run.call(dump, &backup, Some(&backup.join("registry.dump")))?;
        run.active()?;
        write(&config, &candidate_bytes, owner, 0o600)?;
        write(&paths.dropin, unit.as_bytes(), root, 0o644)?;
        run.call(commands("systemctl", ["daemon-reload"]), &backup, None)?;
        run.call(commands("systemctl", ["start", SERVICE]), &backup, None)?;
        run.healthy()?;
        run.call(commands("systemctl", ["reload", "nginx"]), &backup, None)?;
        let mut smoke_cmd = run_as(&python);
        smoke_cmd
            .arg(smoke_user)
            .args(["--require-codex", "--model-call", "--source-root"])
            .arg(&release)
            .arg("--operator-file")
            .arg(
                paths
                    .home
                    .join("company-ai-production-20261019/operator.json"),
            )
            .arg("--output-dir")
            .arg(&validation);
        let result: Value = serde_json::from_slice(&run.call(smoke_cmd, &backup, None)?)?;
        super::check_smoke(&result, antigravity, installer)?;
        ensure!(
            Sha256::digest(read(&key)?.0) == original_key,
            "production registry encryption key changed"
        );
        run.active()?;
        let receipt = json!({"version":source.source_version,"codex_release":codex,"release":release,"backup":backup,"validation":validation,
            "source_sha256":source.sha256,"registry_encryption_key_preserved":true,"smoke_sha256":format!("{:x}",Sha256::digest(smoke_bytes)),
            "checks":result["checks"],"model_calls":result["model_calls"],"windows_native_acceptance":"pending","windows_scripts_signed":staged["windows_scripts_signed"]});
        write(
            &backup.join("deployment.json"),
            &json_bytes(&receipt)?,
            root,
            0o600,
        )?;
        Ok(receipt)
    })();
    if let Err(failure) = switched {
        run.rollback();
        files::restore(&receipts)?;
        run.call(commands("systemctl", ["daemon-reload"]), &backup, None)?;
        if stop_requested {
            run.call(commands("systemctl", ["restart", SERVICE]), &backup, None)?;
            run.healthy()?;
        }
        run.call(commands("/usr/sbin/nginx", ["-t"]), &backup, None)?;
        run.call(commands("systemctl", ["reload", "nginx"]), &backup, None)?;
        eprintln!("{}", json!({"deployment":"rolled_back","backup":backup}));
        return Err(failure);
    }
    switched
}
