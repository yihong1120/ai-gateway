//! The injected runner never spawns a child, connects to the network, or touches the host's services.
use super::*;
use anyhow::bail;
use std::{collections::BTreeMap, ffi::OsStr, fs, os::unix::fs::PermissionsExt};
use tempfile::TempDir;

const STAMP: &str = "20261128T000000Z";
const REGISTRY_KEY: &[u8] = b"fixture-existing-registry-key";
const NGINX: &str = "location = /company-ai/downloads/Get-CompanyAIKey.ps1 {\n    deny all;\n    proxy_pass http://127.0.0.1:8013;\n}\n";
struct Fixture {
    _tmp: TempDir,
    paths: Paths,
    source: Source,
    smoke: PathBuf,
    config: PathBuf,
    state: PathBuf,
    owner: Owner,
    original: Vec<u8>,
}
impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::on(tmp.path());
        let owner = (unsafe { libc::geteuid() }, unsafe { libc::getegid() });
        let config = paths.home.join(".config/company-ai-access/production.json");
        let state = paths.home.join(".local/share/company-ai-access");
        let original=json_bytes(&json!({"AI_ACCESS_ENVIRONMENT":"production","AI_ACCESS_ORIGIN":ORIGIN,
            "AI_ACCESS_LITELLM_URL":"http://127.0.0.1:4000","AI_ACCESS_MODELS":"one,two","AI_ACCESS_STATE_DIR":state,
            "AI_ACCESS_DATABASE_URL":"postgresql://fixture:synthetic%2Fsecret@127.0.0.1:5544/registry?sslmode=disable","AI_ACCESS_DB_SCHEMA":"fixture_schema",
            "PRIVATE_EXISTING_VALUE":"keep-me","AI_ACCESS_CODEX_RELEASE":"0.8.0"})).unwrap();
        write(&config, &original, owner, 0o600).unwrap();
        write(&paths.nginx, NGINX.as_bytes(), owner, 0o640).unwrap();
        write(&state.join("access.key"), REGISTRY_KEY, owner, 0o600).unwrap();
        write(&state.join("records/old"), b"old registry", owner, 0o640).unwrap();
        let smoke = tmp.path().join("smoke.py");
        write(&smoke, b"# private fixture", owner, 0o600).unwrap();
        let payload = b"# public fixture";
        let name = "examples/company_ai_access/app.py";
        let manifest=json_bytes(&json!({"version":"1.1.3","portal":ORIGIN,"signed":false,
            "files":[{"name":name,"bytes":payload.len(),"sha256":format!("{:x}",Sha256::digest(payload))}]})).unwrap();
        let content = crate::distribution::source_zip(
            [(name, payload.as_slice()), ("release.json", &manifest)],
            (2026, 1, 1),
        )
        .unwrap();
        let archive = tmp.path().join("source.zip");
        fs::write(&archive, &content).unwrap();
        let source = Source {
            archive,
            source_version: "1.1.3".into(),
            sha256: format!("{:x}", Sha256::digest(content)),
        };
        Self {
            _tmp: tmp,
            paths,
            source,
            smoke,
            config,
            state,
            owner,
            original,
        }
    }
    fn apply(&self, run: &mut Fake) -> Result<Value> {
        upgrade(
            &self.source,
            "1.2.3",
            &self.smoke,
            &self.paths,
            self.owner,
            self.owner,
            STAMP,
            run,
        )
    }
    fn backup(&self) -> PathBuf {
        self.paths.backups.join(STAMP)
    }
    fn candidate(&self) -> PathBuf {
        self.paths
            .home
            .join(".local/state/company-ai-deployments")
            .join(STAMP)
            .join("candidate-config.json")
    }
}

struct Fake {
    calls: Vec<String>,
    fail: &'static str,
    rollback: bool,
    report: Value,
    state: PathBuf,
    change_key: bool,
}
impl Fake {
    fn new(f: &Fixture, fail: &'static str) -> Self {
        let checks: BTreeMap<_, _> = super::super::SMOKE_CHECKS
            .iter()
            .map(|n| (*n, true))
            .collect();
        Self {
            calls: vec![],
            fail,
            rollback: false,
            report: json!({"environment":"production","mode":"public_bff","model_calls":1,
            "disposable_device_revoked_and_key_deleted":true,"checks":checks}),
            state: f.state.clone(),
            change_key: false,
        }
    }
    fn record(&mut self, name: &str) -> Result<()> {
        self.calls.push(if self.rollback {
            format!("rollback:{name}")
        } else {
            name.to_string()
        });
        if !self.rollback && self.fail == name {
            bail!("injected failure")
        }
        Ok(())
    }
}
impl Runner for Fake {
    fn call(&mut self, cmd: Command, backup: &Path, dump: Option<&Path>) -> Result<Vec<u8>> {
        let args: Vec<_> = cmd.get_args().map(|a| a.to_str().unwrap()).collect();
        assert!(
            !args
                .iter()
                .any(|s| s.contains("synthetic/secret") || s.contains("synthetic%2Fsecret"))
        );
        let program = cmd.get_program().to_str().unwrap();
        let action = match program {
            "systemctl" => args[0],
            "/usr/sbin/nginx" => "nginx-test",
            "pg_dump" => "dump",
            "runuser" if args.contains(&"-c") => "validate",
            "runuser" => "smoke",
            _ => panic!("unexpected executable {program}"),
        };
        self.record(action)?;
        match action {
            "is-active" => return Ok(b"active\n".to_vec()),
            "validate" => {
                assert_eq!(&args[..3], ["-u", OWNER, "--"]);
                let config: Value = serde_json::from_slice(&fs::read(args.last().unwrap())?)?;
                assert_eq!(config["PRIVATE_EXISTING_VALUE"], "keep-me");
            }
            "dump" => {
                assert_eq!(args, ["--format=custom", "--schema", "fixture_schema"]);
                let received: BTreeMap<_, _> = cmd.get_envs().collect();
                assert_eq!(
                    received[OsStr::new("PGPASSWORD")],
                    Some(OsStr::new("synthetic/secret"))
                );
                assert_eq!(
                    received[OsStr::new("PGDATABASE")],
                    Some(OsStr::new("registry"))
                );
                let dest = dump.unwrap();
                assert_eq!(dest.parent(), Some(backup));
                fs::write(dest, b"PGDMP fixture dump")?;
            }
            "smoke" => {
                assert_eq!(&args[..3], ["-u", OWNER, "--"]);
                assert!(
                    args.contains(&"--require-codex")
                        && args.contains(&"--model-call")
                        && args.contains(&"--operator-file")
                );
                fs::write(self.state.join("revoked"), b"device remains revoked")?;
                if self.change_key {
                    fs::write(self.state.join("access.key"), b"changed-by-fixture")?;
                }
                return Ok(json_bytes(&self.report)?);
            }
            _ => (),
        }
        Ok(Vec::new())
    }
    fn healthy(&mut self) -> Result<()> {
        self.record("healthy")
    }
    fn rollback(&mut self) {
        self.rollback = true;
    }
}

#[test]
fn guarded_host_and_libpq_connection_settings() {
    assert!(host_guard(0, HOSTNAME.as_bytes()).is_ok());
    assert!(host_guard(1, HOSTNAME.as_bytes()).is_err());
    assert!(host_guard(0, b"other").is_err());
    let env=postgres::environment("host=/private/socket port=5544 dbname='service data' user=alice password='synthetic password'").unwrap();
    assert_eq!(env["PGHOST"], "/private/socket");
    assert_eq!(env["PGDATABASE"], "service data");
    assert_eq!(env["PGPASSWORD"], "synthetic password");
    assert!(
        !postgres::environment("unknown=synthetic")
            .unwrap_err()
            .to_string()
            .contains("synthetic")
    );
}

#[test]
fn success_backups_scope_and_acceptance() {
    let f = Fixture::new();
    let mut runner = Fake::new(&f, "");
    let result = f.apply(&mut runner).unwrap();
    assert_eq!(
        runner.calls,
        [
            "is-active",
            "validate",
            "nginx-test",
            "stop",
            "dump",
            "daemon-reload",
            "start",
            "healthy",
            "reload",
            "smoke"
        ]
    );
    assert_eq!(result["registry_encryption_key_preserved"], true);
    assert_eq!(result["windows_native_acceptance"], "pending");
    let data: Value = serde_json::from_slice(&fs::read(&f.config).unwrap()).unwrap();
    assert_eq!(data["AI_ACCESS_CODEX_RELEASE"], "1.2.3");
    assert_eq!(data["PRIVATE_EXISTING_VALUE"], "keep-me");
    assert_eq!(
        fs::read(f.backup().join("registry/access.key")).unwrap(),
        REGISTRY_KEY
    );
    assert_eq!(
        fs::read(f.backup().join("registry/records/old")).unwrap(),
        b"old registry"
    );
    assert_eq!(
        fs::read(f.backup().join("registry.dump")).unwrap(),
        b"PGDMP fixture dump"
    );
    assert_eq!(fs::read(f.backup().join("0")).unwrap(), f.original);
    assert_eq!(
        fs::metadata(f.backup().join("receipt.json"))
            .unwrap()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(fs::metadata(f.backup()).unwrap().mode() & 0o777, 0o700);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(f.backup().join("deployment.json")).unwrap())
            .unwrap(),
        result
    );
    assert!(
        fs::read_to_string(&f.paths.dropin)
            .unwrap()
            .contains("production/run.py")
    );
    assert!(!f.candidate().exists());
    assert_eq!(fs::read(&f.state.join("access.key")).unwrap(), REGISTRY_KEY);
}

#[test]
fn command_failures_recover_files_and_do_not_repeat_model_call() {
    for fail in [
        "validate",
        "nginx-test",
        "stop",
        "dump",
        "daemon-reload",
        "start",
        "healthy",
        "reload",
        "smoke",
    ] {
        let f = Fixture::new();
        let mut runner = Fake::new(&f, fail);
        assert!(f.apply(&mut runner).is_err(), "{fail}");
        assert_eq!(fs::read(&f.config).unwrap(), f.original);
        assert_eq!(fs::read_to_string(&f.paths.nginx).unwrap(), NGINX);
        assert_eq!(fs::metadata(&f.paths.nginx).unwrap().mode() & 0o777, 0o640);
        assert!(!f.paths.dropin.exists() && !f.candidate().exists());
        assert!(!f.backup().join("deployment.json").exists());
        if fail == "validate" {
            assert!(!runner.rollback);
        } else {
            assert!(runner.calls.contains(&"rollback:reload".to_owned()));
            assert_eq!(
                runner.calls.contains(&"rollback:restart".to_owned()),
                fail != "nginx-test"
            );
        }
        assert!(
            runner
                .calls
                .iter()
                .filter(|v| v.as_str() == "smoke")
                .count()
                <= 1
        );
    }
}

#[test]
fn bad_smoke_or_changed_key_rolls_back_service_without_reverting_registry() {
    for change_key in [false, true] {
        let f = Fixture::new();
        write(&f.paths.dropin, b"original unit", f.owner, 0o640).unwrap();
        let mut runner = Fake::new(&f, "");
        if change_key {
            runner.change_key = true
        } else {
            runner.report["disposable_device_revoked_and_key_deleted"] = json!(false)
        }
        assert!(f.apply(&mut runner).is_err());
        assert_eq!(fs::read(&f.paths.dropin).unwrap(), b"original unit");
        assert_eq!(
            fs::metadata(&f.paths.dropin).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(
            fs::read(f.state.join("revoked")).unwrap(),
            b"device remains revoked"
        );
        assert_eq!(
            fs::read(f.backup().join("registry/access.key")).unwrap(),
            REGISTRY_KEY
        );
        assert_eq!(
            runner
                .calls
                .iter()
                .filter(|v| v.as_str() == "smoke")
                .count(),
            1
        );
        assert!(runner.calls.contains(&"rollback:healthy".to_owned()));
    }
}

#[test]
fn locked_upgrade_and_non_private_configuration_never_switch() {
    let f = Fixture::new();
    let lock = directory(&f.paths.backups, Some((0o700, f.owner))).unwrap();
    lock.try_lock().unwrap();
    let mut runner = Fake::new(&f, "");
    assert!(f.apply(&mut runner).is_err());
    assert!(runner.calls.is_empty());
    drop(lock);
    fs::set_permissions(&f.config, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(f.apply(&mut runner).is_err());
    assert!(runner.calls.is_empty());
}
