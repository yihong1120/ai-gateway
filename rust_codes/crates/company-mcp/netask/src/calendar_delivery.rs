//! Apply sharing or attachments to newly created calendar events under per-edit receipts.
use super::calendar_wire;
use regex::Regex;
use serde_json::{json, Value};
use std::{collections::BTreeSet, sync::LazyLock};

type Check<T> = Result<T, &'static str>;
static MEMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^Ru\d+$").unwrap());
#[derive(PartialEq)]
enum Kind {
    Project,
    Attach,
}
enum Stage {
    Select,
    Allowed,
    Reserved,
    Written,
    Recorded,
    Published,
    Complete,
}
pub struct Delivery {
    kind: Kind,
    stage: Stage,
    owner: String,
    events: Vec<Value>,
    files: Value,
    index: usize,
    skipped: usize,
    applied: usize,
    private: usize,
    decisions: Vec<Value>,
    sharing: Value,
    receipt: Value,
}
impl Delivery {
    pub fn new(kind: &str, owner: String, events: Vec<Value>, files: Value) -> Check<Self> {
        let kind = match kind {
            "project" => Kind::Project,
            "attach" => Kind::Attach,
            _ => return Err("未知的行事曆更新操作。"),
        };
        Ok(Self {
            kind,
            stage: Stage::Select,
            owner,
            events,
            files,
            index: 0,
            skipped: 0,
            applied: 0,
            private: 0,
            decisions: vec![],
            sharing: Value::Null,
            receipt: Value::Null,
        })
    }
    fn request(&mut self, stage: Stage, op: &str, value: Value) -> Value {
        self.stage = stage;
        json!({"op":op,"index":self.index,"value":value})
    }
    fn select(&mut self) -> Value {
        if self.kind == Kind::Attach && self.files.as_array().is_none_or(Vec::is_empty) {
            self.index = self.events.len();
        }
        while let Some(e) = self.events.get(self.index) {
            let fresh = e["receipt"].as_object().is_some_and(|v| !v.is_empty());
            if !fresh {
                self.skipped += 1;
                if self.kind == Kind::Project {
                    self.decisions
                        .push(json!({"status":"existing_event_not_changed"}));
                }
            } else if self.kind == Kind::Project && e["project_match"]["status"] != "matched" {
                self.private += 1;
                let decision = &e["project_match"];
                let status = if decision.as_object().is_some_and(|v| !v.is_empty()) {
                    decision["status"].clone()
                } else {
                    json!("no_source_project")
                };
                self.decisions
                    .push(json!({"status":status,"document_project":decision["document_project"]}));
            } else {
                return self.request(Stage::Allowed, "allowed", Value::Null);
            }
            self.index += 1;
        }
        self.stage = Stage::Complete;
        let result = if self.kind == Kind::Project {
            json!({"assigned_events":self.applied,"private_events":self.private,"skipped_events":self.skipped,"events":self.decisions})
        } else {
            json!({"attached_events":self.applied,"skipped_events":self.skipped})
        };
        json!({"result":result})
    }
    pub fn advance(&mut self, reply: Value) -> Check<Value> {
        let e = &self.events.get(self.index).unwrap_or(&Value::Null);
        let id = &e["receipt"]["event_id"];
        let project = &e["project_match"]["project"];
        let assigned = &e["project_assignment_receipt"];
        Ok(match self.stage {
            Stage::Select => self.select(),
            Stage::Allowed => {
                if reply != true {
                    return Err(if self.kind == Kind::Project {
                        "自動處理已暫停或綁定變更，未繼續設定行事曆專案。"
                    } else {
                        "自動處理已暫停或綁定變更，未繼續夾帶附件。"
                    });
                }
                calendar_wire::validate(e["line"].as_str().unwrap_or(""), &self.owner)?;
                let data = if self.kind == Kind::Project {
                    const BAD: &str = "EIP 專案成員資料不完整，未設定專案。";
                    let mut members = BTreeSet::from([format!("Ru{}", self.owner)]);
                    for v in project["members"]
                        .as_array()
                        .filter(|s| !s.is_empty())
                        .ok_or(BAD)?
                    {
                        members.insert(
                            v.as_str()
                                .filter(|s| MEMBER.is_match(s))
                                .ok_or(BAD)?
                                .to_owned(),
                        );
                    }
                    self.sharing = json!(members);
                    json!({"calendar_project":{"event_id":id,"project_id":project["id"]}})
                } else {
                    json!({"calendar_attachment":{"event_id":id,"files":self.files}})
                };
                self.request(Stage::Reserved, "reserve", data)
            }
            Stage::Reserved if reply == "done" => {
                self.skipped += 1;
                if self.kind == Kind::Project {
                    let cached =
                        json!({"event_id":id,"project_id":project["id"],"sharing":self.sharing});
                    self.decisions
                        .push(json!({"status":"assigned","project":project,"reused_receipt":true}));
                    self.request(Stage::Published, "project_receipt", cached)
                } else {
                    self.index += 1;
                    self.select()
                }
            }
            Stage::Reserved if reply == "reserved" => {
                let args = if self.kind == Kind::Project {
                    json!({"event_id":id,"project_id":project["id"],"sharing":self.sharing})
                } else if assigned["project_id"]
                    .as_str()
                    .is_some_and(|v| !v.is_empty())
                {
                    json!({"event_id":id,"project_id":assigned["project_id"],"sharing":assigned["sharing"]})
                } else {
                    json!({"event_id":id})
                };
                self.request(
                    Stage::Written,
                    if self.kind == Kind::Project {
                        "assign"
                    } else {
                        "attach"
                    },
                    args,
                )
            }
            Stage::Reserved => {
                return Err(if self.kind == Kind::Project {
                    "行事曆專案設定結果不明，請到 EIP 核對；未重送。"
                } else {
                    "行事曆附件上傳結果不明，請到 EIP 核對；未重送。"
                })
            }
            Stage::Written => {
                self.receipt = reply;
                let durable = if self.kind == Kind::Project {
                    self.receipt.clone()
                } else {
                    json!({"event_id":id,"detail_verified":true})
                };
                self.request(Stage::Recorded, "done", durable)
            }
            Stage::Recorded => {
                self.applied += 1;
                let op = if self.kind == Kind::Project {
                    self.decisions
                        .push(json!({"status":"assigned","project":project}));
                    "project_receipt"
                } else {
                    "attachment_receipt"
                };
                let receipt = self.receipt.take();
                self.request(Stage::Published, op, receipt)
            }
            Stage::Published => {
                self.index += 1;
                self.select()
            }
            Stage::Complete => return Err("行事曆作業已結束。"),
        })
    }
}
