use anyhow::{Result, bail, ensure};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

pub(super) trait Runner {
    fn call(&mut self, cmd: Command, backup: &Path, dump: Option<&Path>) -> Result<Vec<u8>>;
    fn healthy(&mut self) -> Result<()>;
    fn rollback(&mut self) {}
    fn active(&self) -> Result<()> {
        Ok(())
    }
}

static INTERRUPTED: AtomicBool = AtomicBool::new(false);
extern "C" fn stop(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

pub(super) struct System {
    rolling_back: bool,
    client: reqwest::blocking::Client,
}

impl System {
    pub(super) fn new() -> Result<Self> {
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(2))
            .build()?;
        unsafe {
            libc::signal(libc::SIGINT, stop as *const () as libc::sighandler_t);
            libc::signal(libc::SIGTERM, stop as *const () as libc::sighandler_t);
        }
        Ok(Self {
            rolling_back: false,
            client,
        })
    }
}

impl Runner for System {
    fn active(&self) -> Result<()> {
        ensure!(
            self.rolling_back || !INTERRUPTED.load(Ordering::Relaxed),
            "upgrade interrupted"
        );
        Ok(())
    }
    fn rollback(&mut self) {
        self.rolling_back = true;
    }
    fn call(&mut self, mut cmd: Command, backup: &Path, dump: Option<&Path>) -> Result<Vec<u8>> {
        self.active()?;
        let mut out = tempfile::tempfile_in(backup)?;
        let mut err = tempfile::tempfile_in(backup)?;
        let name = Path::new(cmd.get_program())
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(out.try_clone()?)
            .stderr(err.try_clone()?)
            .process_group(0)
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(180);
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline || self.active().is_err() {
                unsafe {
                    libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
                }
                let _ = child.wait();
                bail!("{name} interrupted or timed out");
            }
            thread::sleep(Duration::from_millis(50));
        };
        out.seek(SeekFrom::Start(0))?;
        if !status.success() {
            err.seek(SeekFrom::Start(0))?;
            let mut log = OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(backup.join("private-error.log"))?;
            if dump.is_none() {
                std::io::copy(&mut out, &mut log)?;
            }
            std::io::copy(&mut err, &mut log)?;
            log.flush()?;
            bail!("{name} failed; private diagnostics retained in backup");
        }
        if let Some(path) = dump {
            let mut header = [0; 5];
            out.read_exact(&mut header)?;
            ensure!(
                &header == b"PGDMP",
                "pg_dump did not produce a custom-format backup"
            );
            out.rewind()?;
            let mut staged = tempfile::NamedTempFile::new_in(backup)?;
            std::io::copy(&mut out, &mut staged)?;
            staged.as_file().sync_all()?;
            staged.persist_noclobber(path)?;
            File::open(backup)?.sync_all()?;
            return Ok(Vec::new());
        }
        let mut bytes = Vec::new();
        out.read_to_end(&mut bytes)?;
        Ok(bytes)
    }
    fn healthy(&mut self) -> Result<()> {
        for _ in 0..40 {
            self.active()?;
            if let Ok(response) = self.client.get("http://127.0.0.1:8013/health").send()
                && response.status().is_success()
                && response.json::<serde_json::Value>().ok()
                    == Some(serde_json::json!({"status":true,"environment":"production"}))
            {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(500));
        }
        bail!("production access service failed its health check")
    }
}
