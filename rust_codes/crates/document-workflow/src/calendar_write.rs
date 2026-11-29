//! Confirmed EIP imports span a database reservation, one remote write and a
//! verified receipt. The host awaits I/O in its existing user session. This
//! controller only advances after that operation has returned successfully.
use serde_json::{Value, json};
use std::collections::HashSet;
const DISABLED: &str = "自動處理已暫停或綁定變更，未繼續寫入。";
const UNKNOWN: &str = "先前匯入結果不明，已停止重送；請到 EIP 核對。";
const INVALID: &str = "EIP 既有行程核對回應不完整，未新增。";
type Check<T> = Result<T, &'static str>;

#[derive(Clone, Copy)]
enum Step {
    Start,
    BeforeLock,
    BeforeLockStates,
    Locked,
    Active,
    InsideStates,
    Reconciled,
    BatchChecked,
    BatchAllowed,
    SourceReserved,
    RowAllowed,
    RowChecked,
    RowRechecked,
    RowReserved,
    Adopted,
    Begun,
    Created,
    Tracked,
    Finished,
    Complete,
}
pub struct Plan {
    step: Step,
    count: usize,
    idx: usize,
    batches: Vec<usize>,
    cursor: usize,
    missing_origin: bool,
    known: Vec<bool>,
    existing: Vec<bool>,
    created: usize,
    skipped: usize,
}
impl Plan {
    pub fn new(inputs: &[Value]) -> Check<Self> {
        let mut groups = HashSet::new();
        let mut batches = vec![];
        let mut missing_origin = false;
        for (i, row) in inputs.iter().enumerate() {
            let batch = row["source_batch"].as_array().filter(|v| !v.is_empty());
            if !row["row"]["_eip_origin"].is_null()
                && row["row"]["_eip_origin"]
                    .as_object()
                    .is_some_and(|g| !g.is_empty())
                && batch.is_none()
            {
                missing_origin = true;
            }
            if let Some(batch) = batch {
                if batch.len() != 2 {
                    return Err(INVALID);
                }
                let pair = (
                    batch[0].as_str().ok_or(INVALID)?.to_owned(),
                    batch[1].as_str().ok_or(INVALID)?.to_owned(),
                );
                if groups.insert(pair) {
                    batches.push(i)
                }
            }
        }
        Ok(Self {
            step: Step::Start,
            count: inputs.len(),
            idx: 0,
            batches,
            cursor: 0,
            missing_origin,
            known: vec![],
            existing: vec![],
            created: 0,
            skipped: 0,
        })
    }
    fn request(&mut self, op: &str, step: Step) -> Value {
        self.step = step;
        json!({"op":op,"index":self.idx})
    }
    fn row(&mut self) -> Value {
        if self.idx >= self.count {
            self.step = Step::Complete;
            json!({"result":{"created":self.created,"skipped":self.skipped}})
        } else {
            self.request("allowed", Step::RowAllowed)
        }
    }
    fn source(&mut self) -> Value {
        if let Some(&index) = self.batches.get(self.cursor) {
            self.cursor += 1;
            self.step = Step::SourceReserved;
            json!({"op":"source","index":index})
        } else {
            self.row()
        }
    }
    fn next_row(&mut self, created: bool) -> Value {
        if created {
            self.created += 1
        } else {
            self.skipped += 1
        }
        self.idx += 1;
        self.row()
    }
    pub fn advance(&mut self, reply: &Value) -> Check<Value> {
        let enabled = || {
            if reply.as_bool() == Some(true) {
                Ok(())
            } else {
                Err(DISABLED)
            }
        };
        let safe_states = || {
            let states = reply.as_array().ok_or(INVALID)?;
            if states.iter().any(|r| r == "unknown") {
                Err(UNKNOWN)
            } else {
                Ok(())
            }
        };
        Ok(match self.step {
            Step::Start => self.request("allowed", Step::BeforeLock),
            Step::BeforeLock => {
                enabled()?;
                self.request("states", Step::BeforeLockStates)
            }
            Step::BeforeLockStates => {
                safe_states()?;
                self.request("lock", Step::Locked)
            }
            Step::Locked => self.request("allowed", Step::Active),
            Step::Active => {
                enabled()?;
                if self.missing_origin {
                    return Err("尚未完成原始來源重跑核對，未匯入。");
                }
                self.request("states", Step::InsideStates)
            }
            Step::InsideStates => {
                safe_states()?;
                if self.count == 0 {
                    self.request("matches", Step::BatchChecked)
                } else {
                    self.request("reconcile", Step::Reconciled)
                }
            }
            Step::Reconciled => self.request("matches", Step::BatchChecked),
            Step::BatchChecked => {
                let matches = reply
                    .as_array()
                    .filter(|r| r.len() == self.count)
                    .ok_or(INVALID)?;
                self.known = matches
                    .iter()
                    .map(|m| m[0].as_bool().ok_or(INVALID))
                    .collect::<Check<_>>()?;
                self.existing = matches
                    .iter()
                    .map(|m| m[1].as_bool().ok_or(INVALID))
                    .collect::<Check<_>>()?;
                self.request("allowed", Step::BatchAllowed)
            }
            Step::BatchAllowed => {
                enabled()?;
                self.source()
            }
            Step::SourceReserved => self.source(),
            Step::RowAllowed => {
                enabled()?;
                if self.created > 0 && !self.known[self.idx] {
                    self.request("match_one", Step::RowChecked)
                } else {
                    self.request("reserve", Step::RowReserved)
                }
            }
            Step::RowChecked => {
                self.existing[self.idx] = reply.as_bool().ok_or(INVALID)?;
                self.request("allowed", Step::RowRechecked)
            }
            Step::RowRechecked => {
                enabled()?;
                self.request("reserve", Step::RowReserved)
            }
            Step::RowReserved => match reply.as_str() {
                Some("done") => self.next_row(false),
                Some("reserved") if self.existing[self.idx] => self.request("adopt", Step::Adopted),
                Some("reserved") => self.request("begin", Step::Begun),
                _ => return Err(UNKNOWN),
            },
            Step::Adopted => self.next_row(false),
            Step::Begun => self.request("commit", Step::Created),
            Step::Created => self.request("track", Step::Tracked),
            Step::Tracked => self.request("finish", Step::Finished),
            Step::Finished => self.next_row(true),
            Step::Complete => return Err("行事曆作業已結束。"),
        })
    }
}
