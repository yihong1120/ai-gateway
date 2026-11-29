//! Netask's current participant-project list contains sparse JavaScript arrays.
//! Preserve column offsets while decoding only JSON scalars and arrays.
use super::*;
use serde_json::json;
use std::collections::{BTreeSet, HashSet};
use std::future::Future;

fn projects(body: &str) -> Result<Vec<Value>> {
    static DATA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bvar\s+data\s*=\s*").unwrap());
    let source = &body[DATA.find(body).ok_or(Error::Invalid)?.end()..];
    let mut json = String::new();
    let (mut depth, mut quoted, mut escape, mut empty) = (0usize, false, false, true);
    for (i, c) in source.char_indices() {
        if quoted {
            if !escape && c == '"' {
                quoted = false;
            }
            escape = !escape && c == '\\';
            json.push(c);
            continue;
        }
        match c {
            '"' => {
                quoted = true;
                empty = false;
            }
            '[' => {
                depth += 1;
                if depth > 128 {
                    return Err(Error::Limit);
                }
                empty = true;
            }
            ',' => {
                if empty {
                    json.push_str("null");
                }
                empty = true;
            }
            ']' => {
                depth = depth.checked_sub(1).ok_or(Error::Invalid)?;
                if json.trim_end().ends_with(',') {
                    json.truncate(json.trim_end().len() - 1);
                }
                empty = false;
                if depth == 0 {
                    let suffix = source[i + 1..].trim_start();
                    if !suffix.is_empty() && !suffix.starts_with(';') {
                        return Err(Error::Invalid);
                    }
                    json.push(c);
                    break;
                }
            }
            c if c.is_ascii_whitespace() => {}
            _ => {
                empty = false;
            }
        }
        json.push(c);
    }
    let rows: Vec<Vec<Value>> = serde_json::from_str(&json).map_err(|_| Error::Invalid)?;
    let status = rows.first().and_then(|r| r.first()).ok_or(Error::Invalid)?;
    if status != "0" && status.as_i64() != Some(0) {
        return Err(Error::Invalid);
    }
    let mut ids = HashSet::new();
    let mut result = Vec::with_capacity(rows.len() - 1);
    for row in rows.iter().skip(1) {
        let value = |i: usize| row.get(i).and_then(Value::as_str).ok_or(Error::Invalid);
        let id = row
            .get(4)
            .and_then(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .or_else(|| v.as_u64().map(|n| n.to_string()))
            })
            .ok_or(Error::Invalid)?;
        let name = parse::unescape(value(6)?)?.trim().to_owned();
        let members: BTreeSet<_> = value(12)?.split(',').collect();
        if id.is_empty()
            || !id.bytes().all(|b| b.is_ascii_digit())
            || id.bytes().all(|b| b == b'0')
            || !ids.insert(id.clone())
            || name.is_empty()
            || name.chars().count() > 200
            || name.chars().any(char::is_control)
            || !members.iter().all(|s| {
                s.strip_prefix("Ru")
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            })
        {
            return Err(Error::Invalid);
        }
        result.push(json!({"id":id,"name":name,"members":members}));
    }
    Ok(result)
}

impl Session {
    pub async fn calendar_projects(&self) -> Result<Vec<Value>> {
        self.verify().await?;
        let params = [
            ("__rpcname", "List"),
            ("__style", "html"),
            ("charset", "utf8"),
            ("u_str", self.ustr.as_str()),
            ("ap_name", "pm"),
            ("readtype", "1"),
            ("with_fmsize", "1"),
            ("__tag", "PM_List"),
        ];
        let bytes = self
            .response(
                self.http.post(self.url("/rpc2.php")?).form(&params),
                4 * 1024 * 1024,
            )
            .await?;
        let list = projects(std::str::from_utf8(&bytes).map_err(|_| Error::Invalid)?)?;
        self.verify().await?;
        Ok(list)
    }

    /// Verify the project list, exact membership, and private event immediately before the update.
    pub async fn assign_calendar_project<F, Fut>(
        &self,
        id: &str,
        line: &str,
        source: &str,
        expected: &Value,
        authorize: F,
    ) -> Result<(Value, Value, Value)>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        let target = calendar_edits::project_name(source);
        if target.is_empty() {
            return Err(Error::Invalid);
        }
        let catalogue = self.calendar_projects().await?;
        let matches: Vec<_> = catalogue
            .iter()
            .filter(|v| {
                v["name"]
                    .as_str()
                    .is_some_and(|n| calendar_edits::project_name(n) == target)
            })
            .collect();
        if matches.as_slice() != [expected] {
            return Err(Error::Binding);
        }
        let mut sharing: Vec<String> =
            serde_json::from_value(expected["members"].clone()).map_err(|_| Error::Invalid)?;
        sharing.push(format!("Ru{}", self.identity()));
        sharing.sort();
        sharing.dedup();
        let edit = calendar_edits::Event {
            line,
            owner: self.identity(),
            id,
            project: expected["id"].as_str().ok_or(Error::Invalid)?,
            sharing: Some(&sharing),
        };
        let before = self.visible_detail_rows(id).await?;
        let params = edit.assign(&before).map_err(|_| Error::Invalid)?;
        authorize().await?;
        self.verify_calendar_snapshot(id, &before).await?;
        self.commit_calendar_edit(&params).await?;
        let after = self.visible_detail_rows(id).await?;
        let receipt = edit.assigned(&before, &after).map_err(|_| Error::Invalid)?;
        Ok((before, after, receipt))
    }

    pub(crate) async fn verify_calendar_snapshot(&self, id: &str, before: &Value) -> Result<()> {
        // The second column is Netask's rolling edit token; all persisted fields must agree.
        let mut actual = self.visible_detail_rows(id).await?;
        let mut expected = before.clone();
        for detail in [&mut actual, &mut expected] {
            *detail
                .get_mut(0)
                .and_then(|row| row.get_mut(1))
                .ok_or(Error::Invalid)? = Value::Null;
        }
        if actual != expected {
            return Err(Error::Binding);
        }
        Ok(())
    }

    /// Send a calendar edit built by the narrow, verified project or attachment editor.
    pub(crate) async fn commit_calendar_edit(&self, params: &Value) -> Result<()> {
        let obj = params.as_object().ok_or(Error::Invalid)?;
        if obj.get("ap_name") != Some(&json!("cm"))
            || obj.get("__tag") != Some(&json!("edit_event"))
            || !obj
                .get("event_id")
                .and_then(Value::as_str)
                .is_some_and(|id| EVENT_ID.is_match(id))
            || obj
                .keys()
                .any(|k| matches!(k.as_str(), "u_str" | "__rpcname" | "__style" | "charset"))
        {
            return Err(Error::Invalid);
        }
        let values = obj
            .iter()
            .map(|(k, v)| {
                let text = match v {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => return Err(Error::Invalid),
                };
                Ok((k.as_str(), text))
            })
            .collect::<Result<Vec<_>>>()?;
        let fields = values
            .iter()
            .map(|(key, text)| (*key, text.as_str()))
            .collect::<Vec<_>>();
        self.verify().await?;
        self.rpc("Update", 0, false, &fields).await?;
        self.verify().await
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sparse_project_members_and_exact_names() {
        let input =
            r#"var data=[[0,""],["",,,,"77",,"01-Site, A",,,,,,"Ru10,Ru20,Ru10",]]; trailing();"#;
        let data = projects(input).unwrap();
        assert_eq!(
            data,
            vec![json!({"id":"77","name":"01-Site, A","members":["Ru10","Ru20"]})]
        );
        assert!(projects(&input.replace("Ru20", "any")).is_err());
        assert!(projects(&input.replace("\"77\"", "f()")).is_err());
    }
}
