//! Last-mile checks for workflow-owned manual supersession operations.
use super::*;
use std::future::Future;
impl Session {
    pub async fn backup_calendar_attachment(
        &self,
        id: &str,
        name: &str,
        url: &str,
    ) -> Result<Vec<u8>> {
        let rows = self.visible_detail_rows(id).await?;
        let current = parse::calendar_detail_rows(rows.as_array().ok_or(Error::Invalid)?, id)?;
        if rows[0][2] != self.identity()
            || !current["attachments"].as_array().is_some_and(|files| {
                files
                    .iter()
                    .any(|file| file["name"] == name && file["url"] == url)
            })
        {
            return Err(Error::Binding);
        }
        self.download(url, name, 50_000_000).await
    }

    /// Retire an operator-selected deployment canary after its receipt has been checked.
    pub async fn remove_private_canary(&self, id: &str, tag: &str, detail: &Value) -> Result<()> {
        if !tag
            .strip_prefix("RUST-CALENDAR-")
            .is_some_and(|s| s.len() == 8 && s.bytes().all(|c| c.is_ascii_hexdigit()))
            || detail[0][0] != id
            || detail[0][2] != self.identity()
            || !detail[0].as_array().is_some_and(|row| {
                row.iter()
                    .any(|v| v.as_str().is_some_and(|s| s.contains(tag)))
            })
        {
            return Err(Error::Binding);
        }
        self.verify_calendar_snapshot(id, detail).await?;
        self.verify().await?;
        self.rpc(
            "Delete",
            0,
            true,
            &[("ap_name", "cm"), ("event_id", id), ("__tag", "delitem")],
        )
        .await?;
        Ok(())
    }

    /// Only for a durably reserved, encrypted and verified manual supersession.
    pub async fn remove_superseded_event<F, Fut>(
        &self,
        id: &str,
        original: &Value,
        keep: &str,
        human: &Value,
        authorise: F,
    ) -> Result<()>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        if id == keep
            || original[0][0] != id
            || original[0][2] != self.identity()
            || human[0][0] != keep
        {
            return Err(Error::Binding);
        }
        self.verify_calendar_snapshot(id, original).await?;
        self.verify_calendar_snapshot(keep, human).await?;
        authorise().await?;
        self.rpc(
            "Delete",
            0,
            true,
            &[("ap_name", "cm"), ("event_id", id), ("__tag", "delitem")],
        )
        .await?;
        Ok(())
    }
}
