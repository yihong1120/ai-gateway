use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use document_workflow::{CsvFormat, Result, export_eip_csv, parse_csv};

fn run() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let mut source = None;
    let mut output = None;
    while let Some(arg) = args.next() {
        if arg == "--help" || arg == "-h" {
            println!("prepare-calendar-csv SOURCE [--output TARGET]");
            return Ok(());
        } else if arg == "--output" {
            output = Some(PathBuf::from(args.next().ok_or("--output 需要輸出路徑")?));
        } else if source.is_none() {
            source = Some(PathBuf::from(arg));
        } else {
            return Err("用法：prepare-calendar-csv SOURCE [--output TARGET]".into());
        }
    }
    let source = source.ok_or("用法：prepare-calendar-csv SOURCE [--output TARGET]")?;
    let target = output.unwrap_or_else(|| {
        let mut stem = OsString::from(source.file_stem().unwrap_or_default());
        stem.push("_EIP直接匯入.csv");
        source.with_file_name(stem)
    });
    let rows = parse_csv(&fs::read(source)?, CsvFormat::Plain, None)?;
    let duration = match env::var("EIP_CALENDAR_DEFAULT_DURATION_MINUTES") {
        Ok(value) => value.parse()?,
        Err(env::VarError::NotPresent) => 60,
        Err(err) => return Err(err.into()),
    };
    let payload = export_eip_csv(&rows, duration)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)?;
    file.write_all(&payload)?;
    println!(
        "已產生 {} 筆行程：{}",
        rows.len(),
        fs::canonicalize(target)?.display()
    );
    println!("在 EIP 網站直接上傳此檔，編碼選 UTF-8；%2B 會還原為 +。");
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
