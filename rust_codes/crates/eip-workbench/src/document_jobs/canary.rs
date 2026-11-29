//! Verify a single synthetic source with the same model policy and billing identity as the scheduler.
use super::*;
use document_workflow::CalendarRow;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

pub(crate) fn read_source(path: &Path) -> Result<Vec<u8>> {
    const MAX: u64 = 1024 * 1024;
    let source = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = source.metadata()?;
    if !meta.is_file() || meta.len() > MAX {
        return Err(Error::invalid("測試來源必須為 1 MiB 以下的 PDF。"));
    }
    let mut bytes = Vec::new();
    source.take(MAX + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX as usize || !bytes.starts_with(b"%PDF-") {
        return Err(Error::invalid("測試來源格式無效。"));
    }
    Ok(bytes)
}

pub(crate) async fn review<F, Fut>(
    db: &sqlx::PgPool,
    catalog: &OutputCatalog,
    owner: &str,
    path: &Path,
    id: &str,
    date: &str,
    authorize: F,
) -> Result<CalendarRow>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<()>>,
{
    let marker = format!(
        "RUST-CALENDAR-{}",
        &Uuid::parse_str(id)
            .map_err(|_| Error::invalid("測試識別碼無效。"))?
            .simple()
            .to_string()[..8]
    );
    authorize().await?;
    let policy = background::approved(db, owner).await?;
    let mut settings = Settings::from_valves(&policy.1).map_err(|_| Error::host())?;
    // This operator test covers one explicit event. It never requests inferred reminders.
    settings.automatic_calendar(false);
    settings.pdf = true;
    settings.word = true;
    let scratch = tempfile::tempdir()?;
    let pinned = scratch.path().join("source.pdf");
    let source = read_source(path)?;
    let hash = digest(&source);
    tokio::fs::write(&pinned, &source).await?;
    let input = Input {
        owner: owner.into(),
        job: format!("release-check-{id}"),
        files: vec![Source {
            source_id: "S1".into(),
            name: format!("{marker}.pdf"),
            path: pinned,
        }],
    };
    let check = || async {
        authorize().await.map_err(|_| "測試帳號綁定已變更。")?;
        if background::approved(db, owner)
            .await
            .map_err(|_| "無法確認測試帳號的模型權限。")?
            != policy
            || digest(&read_source(path).map_err(|_| "測試來源無法讀取。")?) != hash
        {
            return Err("測試來源或模型權限已變更。".into());
        }
        Ok(policy.0.clone())
    };
    let result = group_analysis::run(&input, &settings, catalog, &check)
        .await
        .map_err(|_| Error::invalid("正式模型公文判讀未完成，請核對模型作業紀錄。"))?;
    if !result.warnings.is_empty()
        || result.outputs.len() != 2
        || !result.outputs.iter().any(|f| {
            f.source_id == "S1" && f.kind == "document_pdf" && f.bytes.starts_with(b"%PDF-")
        })
        || !result
            .outputs
            .iter()
            .any(|f| f.source_id == "S1" && f.kind == "document_docx" && f.bytes.starts_with(b"PK"))
    {
        return Err(Error::invalid("公文輸出或原文欄位尚待核對。"));
    }
    let calendar = document_workflow::calendar_rows::automatic(
        &result.analysis,
        result.sources,
        &result.document,
        &policy.1,
        &input,
        &settings,
        catalog,
        &json!({}),
        &policy.0,
        &check,
    )
    .await
    .map_err(|_| Error::invalid("正式模型的行事曆核對未完成。"))?;
    let [row]: [CalendarRow; 1] = calendar
        .rows
        .try_into()
        .map_err(|_| Error::invalid("測試公文必須恰好產生一筆行程。"))?;
    if !calendar.warnings.is_empty()
        || !calendar.date_estimates.is_empty()
        || !calendar.tracking_reminders.is_empty()
        || row[2].replace('/', "-") != date
        || !row[11].contains(&marker)
    {
        return Err(Error::invalid("模型所核對的行程日期或測試標記與原文不符。"));
    }
    check().await.map_err(|_| Error::stale())?;
    Ok(row)
}
