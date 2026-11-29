//! Netask's owner-scoped temporary upload and calendar attachment edit protocol.
use super::*;
use serde_json::json;

impl Session {
    pub async fn attachment_site(&self) -> Result<String> {
        self.verify().await?;
        let reply = self
            .rpc(
                "PerManDepList",
                0,
                true,
                &[
                    ("ProjName", "WEBOFFICE3"),
                    ("update_cache", "0"),
                    ("__tag", "isDepLst"),
                ],
            )
            .await?;
        // The participant lookup itself can supply the first upload authorisation.
        if self
            .upload_token
            .lock()
            .map_err(|_| Error::Unavailable)?
            .is_none()
        {
            return Err(Error::Authentication);
        }
        let site = match &reply[1][4] {
            Value::Number(n) => n.to_string(),
            Value::String(s) => s.clone(),
            _ => return Err(Error::Invalid),
        };
        if site.is_empty() || !site.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::Invalid);
        }
        Ok(site)
    }

    pub async fn upload_calendar_pdf(&self, name: &str, pdf: &[u8]) -> Result<Value> {
        self.verify().await?;
        if name.is_empty()
            || name.len() > 240
            || name.contains(['/', '\\', '\0'])
            || !pdf.starts_with(b"%PDF-")
            || pdf.len() > 100_000_000
        {
            return Err(Error::Invalid);
        }
        let mut url = self.url("/tw/fm/att_upload.php")?;
        url.query_pairs_mut().append_pair("filename", name);
        let req = {
            let current = self.upload_token.lock().map_err(|_| Error::Unavailable)?;
            let token = current.as_ref().ok_or(Error::Authentication)?;
            self.http.post(url).bearer_auth(token.as_str())
        }
        .header("Content-Type", "application/octet-stream")
        .body(pdf.to_vec());
        let response: Value = serde_json::from_slice(&self.response(req, 512 * 1024).await?)
            .map_err(|_| Error::Invalid)?;
        let item = &response["data"];
        let size = item["size"]
            .as_u64()
            .or_else(|| item["size"].as_str()?.parse().ok());
        let id = match &item["id"] {
            Value::Number(n) if n.is_u64() => n.to_string(),
            Value::String(s) if !s.is_empty() => s.clone(),
            _ => return Err(Error::Invalid),
        };
        let link = item["url"].as_str().ok_or(Error::Invalid)?;
        if response["status"] != true
            || item["filename"] != name
            || size != Some(pdf.len() as u64)
            || !(link.starts_with("/fo/") || link.starts_with("/fo1/"))
            || self.url(link).is_err()
        {
            return Err(Error::Invalid);
        }
        Ok(json!({"id":id,"filename":name,"size":size,"url":link}))
    }

    pub async fn attach_uploaded(
        &self,
        edit: &calendar_edits::Event<'_>,
        before: &Value,
        site: &str,
        files: &[Value],
    ) -> Result<()> {
        if edit.owner != self.identity() {
            return Err(Error::Binding);
        }
        self.verify_calendar_snapshot(edit.id, before).await?;
        let params = edit
            .attach(before, site, files)
            .map_err(|_| Error::Invalid)?;
        self.commit_calendar_edit(&params).await
    }

    /// Read back the exact attachment tuple that was verified on the committed event.
    pub async fn read_calendar_pdf(
        &self,
        event_id: &str,
        name: &str,
        link: &str,
        size: usize,
    ) -> Result<Vec<u8>> {
        let detail = self.calendar_detail(event_id).await?;
        if !detail["attachments"]
            .as_array()
            .is_some_and(|files| files.iter().any(|f| f["name"] == name && f["url"] == link))
            || size > 100_000_000
            || !(link.starts_with("/fo/") || link.starts_with("/fo1/"))
        {
            return Err(Error::Binding);
        }
        let bytes = self.download(link, name, size).await?;
        if bytes.len() != size {
            return Err(Error::Invalid);
        }
        Ok(bytes)
    }
}
