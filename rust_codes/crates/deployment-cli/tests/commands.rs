use std::{fs, os::unix::fs::PermissionsExt, process::Command};
use tempfile::tempdir;
fn cli() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ai-gateway"));
    c.env_clear().env("PATH", "/usr/bin:/bin");
    c
}
#[test]
fn selected_section_and_caller_precedence() {
    let tmp = tempdir().unwrap();
    let conf = tmp.path().join("cfg.toml");
    fs::write(
        &conf,
        "[web]\nVALUE='synthetic'\nFLAG=true\n[private]\nSECRET='never'\n",
    )
    .unwrap();
    let check = cli()
        .arg("--config")
        .arg(&conf)
        .arg("check")
        .output()
        .unwrap();
    assert!(check.status.success());
    assert_eq!(check.stdout, b"Configuration valid: private, web\n");
    let child = cli()
        .env("VALUE", "caller")
        .arg("--config")
        .arg(&conf)
        .args([
            "exec",
            "web",
            "--",
            "/bin/sh",
            "-c",
            r#"printf '%s/%s/%s' "$1" "$FLAG" "${SECRET-unset}""#,
            "sh",
            "{VALUE}",
        ])
        .output()
        .unwrap();
    assert!(child.status.success());
    assert_eq!(child.stdout, b"caller/true/unset");
}
#[test]
fn rejects_unknown_section_and_hides_private_input() {
    let tmp = tempdir().unwrap();
    let p = tmp.path().join("private.toml");
    fs::write(&p, "[x]\nsecret='private-test-value'").unwrap();
    let r = cli().arg("--config").arg(p).arg("check").output().unwrap();
    assert_eq!(r.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&r.stderr).contains("private-test-value"));
}
#[test]
fn migrates_private_files_once_and_keeps_shell_syntax_literal() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join(".env"),
        "VALUE=hello\nCOMBINED=${VALUE} world # note\nPLAIN='$VALUE'\nMULTI=\"one\ntwo\"\n",
    )
    .unwrap();
    let run = || cli().current_dir(root).args(["migrate"]).output().unwrap();
    assert!(run().status.success());
    let path = root.join("config.local.toml");
    let s = fs::read_to_string(&path)
        .unwrap()
        .parse::<toml::Table>()
        .unwrap();
    assert_eq!(s["sdk"]["COMBINED"].as_str(), Some("hello world"));
    assert_eq!(s["sdk"]["PLAIN"].as_str(), Some("$VALUE"));
    assert_eq!(s["sdk"]["MULTI"].as_str(), Some("one\ntwo"));
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(!run().status.success());
}
#[test]
fn compose_runs_only_selected_environment_and_guards_start_requirements() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join("config.local.toml"),
        "[fileserver]\nFILESERVER_ROOT='/srv/files'\n[other]\nSECRET='never'\n",
    )
    .unwrap();
    fs::write(root.join("docker-compose.yml"), "services: {}").unwrap();
    fs::write(
        root.join("docker"),
        "#!/bin/sh\nprintf '%s\\n' \"$@\" \"$FILESERVER_ROOT\" \"${SECRET-unset}\"",
    )
    .unwrap();
    fs::set_permissions(root.join("docker"), fs::Permissions::from_mode(0o700)).unwrap();
    let args = cli()
        .current_dir(root)
        .env("PATH", root)
        .args(["compose", "files", "up", "-d"])
        .output()
        .unwrap();
    assert!(args.status.success());
    assert!(
        String::from_utf8(args.stdout)
            .unwrap()
            .contains("-p\nai-gateway\n--profile\nfiles\nup\n-d\n/srv/files\nunset")
    );
    assert!(
        !cli()
            .current_dir(root)
            .args(["compose", "dev-db", "up"])
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn formats_scientific_values_like_the_original_cli() {
    let tmp = tempdir().unwrap();
    let cfg = tmp.path().join("numbers.toml");
    fs::write(&cfg, "[service]\nSMALL=1e-8\nBIG=1e20\nWHOLE=-2.0\n").unwrap();
    let out = cli()
        .arg("--config")
        .arg(&cfg)
        .args([
            "exec",
            "service",
            "--",
            "/usr/bin/printf",
            "%s %s %s",
            "{SMALL}",
            "{BIG}",
            "{WHOLE}",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, b"1e-08 1e+20 -2.0");
    fs::write(&cfg, "[service]\nNUM=nan\n").unwrap();
    assert!(
        !cli()
            .arg("--config")
            .arg(&cfg)
            .arg("check")
            .output()
            .unwrap()
            .status
            .success()
    );
}
