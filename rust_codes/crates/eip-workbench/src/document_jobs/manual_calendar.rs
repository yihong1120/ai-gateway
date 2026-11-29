//! Aggregate reviewed EIP events across all selected flows before applying the owner's reminders.
use super::*;
use document_workflow::{CalendarRow, HEADERS};

#[derive(Default)]
pub(super) struct Collected {
    pub rows: Vec<CalendarRow>,
    pub warnings: Vec<String>,
    pub notices: Vec<String>,
    pub pins: Vec<(String, String)>,
    pub estimates: Vec<Value>,
}
impl Collected {
    fn reminders(&mut self, choice: &Choice) -> Result<()> {
        let base = self
            .rows
            .iter()
            .map(|r| {
                Value::Object(
                    HEADERS
                        .iter()
                        .zip(r)
                        .map(|(k, v)| (k.to_string(), json!(v)))
                        .collect(),
                )
            })
            .collect::<Vec<_>>();
        let result = document_workflow::reminder_rows::transform(
            &base,
            choice.reminders.clone(),
            HashMap::new(),
            false,
        )
        .map_err(|_| Error::invalid("無法依選取的期限計算相對提醒。"))?;
        for report in result["reports"].as_array().ok_or_else(Error::host)? {
            if let Some(msg) = report["clarification"].as_str().filter(|s| !s.is_empty()) {
                self.warnings.push(msg.into());
            } else if let Some(n) = report["applied"].as_u64().filter(|n| *n > 0) {
                self.notices.push(format!(
                    "已加入 {} 筆「{}」相對提醒。",
                    n,
                    report["title"].as_str().unwrap_or("")
                ));
            }
        }
        for item in result["additions"].as_array().ok_or_else(Error::host)? {
            let row = &item[1];
            if !HEADERS.iter().all(|k| row[k].is_string()) {
                return Err(Error::host());
            }
            self.rows.push(std::array::from_fn(|i| {
                row[HEADERS[i]].as_str().unwrap().into()
            }));
        }
        Ok(())
    }
    pub async fn finish<F, Fut>(
        mut self,
        app: &App,
        owner: &str,
        job: &str,
        headers: &HeaderMap,
        generation: &str,
        choice: &Choice,
        current: &mut Value,
        check: F,
    ) -> Result<bool>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<Arc<Session>>>,
    {
        self.reminders(choice)?;
        current["date_estimates"] = json!(self.estimates);
        if !self.estimates.is_empty() {
            self.notices
                .push("相對期限已依收文日期或發文日期推估，請核對實際期限。".into());
        }
        current["calendar_ready"] = json!(false);
        current["calendar_errors"] = json!(self.warnings);
        current["calendar_status"] = json!(if self.warnings.is_empty() && self.rows.is_empty() {
            "no_events"
        } else {
            "needs_review"
        });
        current["warnings"] = json!(self.warnings);
        current["notices"] = json!(self.notices);
        if self.rows.is_empty() {
            current["notices"]
                .as_array_mut()
                .unwrap()
                .push(json!("沒有可匯出的已驗證行程。"));
            return Ok(!self.warnings.is_empty());
        }
        let ids = self
            .pins
            .iter()
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        let verify = || async {
            check().await?;
            for (id, sha) in &self.pins {
                let (_, bytes) = output_bytes(app, Some(headers), owner, id).await?;
                if digest(&bytes) != *sha {
                    return Err(Error::stale());
                }
            }
            Ok(())
        };
        verify().await?;
        let minutes = std::env::var("EIP_CALENDAR_DEFAULT_DURATION_MINUTES")
            .unwrap_or_else(|_| "60".into())
            .parse()
            .map_err(|_| Error::invalid("行事曆預留時間設定錯誤。"))?;
        let bytes = document_workflow::export_eip_csv(&self.rows, minutes)
            .map_err(|_| Error::invalid("行事曆 CSV 驗證失敗。"))?;
        let name = "公文行事曆.csv";
        let delivery = Delivery {
            job,
            owner,
            name,
            part: "",
            kind: "calendar_csv",
            mime: "text/csv",
            source: ids.first().ok_or_else(Error::host)?,
            sources: &ids,
        };
        let id = delivery.publish(app, Some(headers), bytes).await?;
        let files = current["files"].as_array_mut().ok_or_else(Error::host)?;
        files.push(json!({"id":id,"name":name,"kind":"calendar_csv","url":format!("/api/v1/files/{id}/content?attachment=true")}));
        current["csv_ids"] = json!([id]);
        current["calendar_ready"] = json!(self.warnings.is_empty());
        if self.warnings.is_empty() {
            current["calendar_status"] = json!("ready");
        }
        record(app, owner, job, current).await?;
        if choice.preview {
            verify().await?;
            let link = app.link(owner).await?;
            if link.generation != generation {
                return Err(Error::stale());
            }
            let draft = crate::calendar::document_preview(app, headers, owner, &link, &id).await?;
            verify().await?;
            current["calendar_preview"] = draft;
            let count = current["calendar_preview"]["events"]
                .as_array()
                .map_or(0, Vec::len);
            current["notices"]
                .as_array_mut()
                .unwrap()
                .push(json!(format!(
                    "已預覽 {count} 筆行程。請使用 CSV 旁的「預覽匯入」核對並確認新增。"
                )));
        }
        Ok(!self.warnings.is_empty())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn several_verified_deadlines_need_an_explicit_target() {
        let row = |subject: &str, date: &str| {
            let mut r: CalendarRow = Default::default();
            r[1] = subject.into();
            r[2] = date.into();
            r
        };
        let mut c = Collected {
            rows: vec![row("甲", "2026/12/05"), row("乙", "2026/12/08")],
            ..Default::default()
        };
        let mut choice = Choice {
            reminders: vec![("提醒".into(), "single_verified_deadline".into(), -1, true)],
            ..Default::default()
        };
        c.reminders(&choice).unwrap();
        assert_eq!(c.rows.len(), 2);
        assert!(!c.warnings.is_empty());
        choice.reminders[0].1 = "all_verified_deadlines".into();
        c.reminders(&choice).unwrap();
        assert_eq!(c.rows.len(), 4);
        assert_eq!(&c.rows[3][2], "2026/12/07");
    }
}
