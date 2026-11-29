use document_workflow::{CsvFormat, HEADERS, export_eip_csv, parse_csv, transport_csv};

const SOURCE: &[u8] = include_bytes!("fixtures/calendar-input.csv");
// Output from examples.official_document_workflow.cli.prepare_calendar_csv.prepare(SOURCE).
const DIRECT: &[u8] = include_bytes!("fixtures/calendar-eip.csv");

fn col(key: &str) -> usize {
    HEADERS.iter().position(|value| *value == key).unwrap()
}

#[test]
fn matches_python_export_bytes_and_reopens_its_download() {
    let rows = parse_csv(SOURCE, CsvFormat::Plain, None).unwrap();
    assert_eq!(rows.len(), 8);
    assert_eq!(export_eip_csv(&rows, 60).unwrap(), DIRECT);
    let decoded = parse_csv(DIRECT, CsvFormat::NetaskUrlencodedV1, None).unwrap();
    assert_eq!(decoded.len(), 7);
    assert_eq!(export_eip_csv(&decoded, 60).unwrap(), DIRECT);
    let transport = transport_csv(&decoded).unwrap();
    let transport = std::str::from_utf8(&transport).unwrap();
    assert!(transport.contains("2K+500"));
    assert!(transport.contains("50%，字面 %2B"));
    assert!(transport.contains("下午12:00:00"));
}

#[test]
fn rejects_incomplete_or_conflicting_generated_segments() {
    let original = parse_csv(SOURCE, CsvFormat::Plain, None).unwrap();
    let partial = transport_csv(&original[1..2]).unwrap();
    assert!(parse_csv(&partial, CsvFormat::Plain, None).is_err());
    let mut different = original[1..3].to_vec();
    different[1][col("Custom Field2")] = "changed".to_string();
    assert!(parse_csv(&transport_csv(&different).unwrap(), CsvFormat::Plain, None).is_err());
}

#[test]
fn reserves_missing_end_only_when_requested() {
    let mut rows = parse_csv(SOURCE, CsvFormat::Plain, None).unwrap();
    rows.truncate(1);
    let row = &mut rows[0];
    row[col("Start Time")].clear();
    row[col("Start Time(24hr)")] = "23:30".into();
    for key in ["End Time", "End Time(24hr)", "End Date"] {
        row[col(key)].clear();
    }
    let source = transport_csv(&rows).unwrap();
    assert!(parse_csv(&source, CsvFormat::Plain, None).is_err());
    let parts = parse_csv(&source, CsvFormat::Plain, Some(60)).unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[1][col("End Time(24hr)")], "00:30");
    for minutes in [0, 90] {
        assert!(export_eip_csv(&rows, minutes).is_err());
    }
}

#[test]
fn rejects_invalid_counts_and_conflicting_clocks() {
    let rows = parse_csv(SOURCE, CsvFormat::Plain, None).unwrap();
    let mut row = rows[0].clone();
    assert!(export_eip_csv(&[], 60).is_err());
    assert!(export_eip_csv(&vec![row.clone(); 101], 60).is_err());
    row[col("Start Time")] = "14:20:00".into();
    assert!(export_eip_csv(&[row], 60).is_err());
}

#[test]
fn cli_preserves_existing_output() {
    let dir =
        std::env::temp_dir().join(format!("document-workflow-calendar-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let source = dir.join("日程.csv");
    std::fs::write(&source, SOURCE).unwrap();
    let run = || {
        std::process::Command::new(env!("CARGO_BIN_EXE_prepare-calendar-csv"))
            .env_remove("EIP_CALENDAR_DEFAULT_DURATION_MINUTES")
            .arg(&source)
            .output()
            .unwrap()
    };
    let output = run();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let target = dir.join("日程_EIP直接匯入.csv");
    assert_eq!(std::fs::read(&target).unwrap(), DIRECT);
    std::fs::write(&target, "preserve").unwrap();
    assert!(!run().status.success());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "preserve");
    std::fs::remove_dir_all(&dir).unwrap();
}
