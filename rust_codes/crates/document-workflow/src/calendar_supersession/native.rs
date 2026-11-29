//! Bind the shared supersession rules to a single identified Netask session and the EIP ledger.
use super::*;
use crate::{
    calendar_journal::Journal, calendar_search, catalog::OutputCatalog, managed_events::Operation,
};
use company_netask::Session;
use std::future::Future;

pub type GuardFuture<'a> = std::pin::Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;
pub type Guard<'a> = dyn Fn() -> GuardFuture<'a> + Sync + 'a;
struct Native<'a> {
    journal: &'a Journal,
    catalogue: &'a OutputCatalog,
    session: &'a Session,
    keys: Option<&'a [String]>,
    guard: &'a Guard<'a>,
}
impl Host for Native<'_> {
    async fn call<'a>(&'a self, op: Action<'a>) -> Result<Value> {
        let owner = self.session.identity();
        let history = self.catalogue;
        let mutate = |op| history.managed_event(op);
        Ok(match op {
            Action::Guard => {
                (self.guard)().await?;
                Value::Null
            }
            Action::Due => {
                let rows = history
                    .due_managed(owner, self.keys.map(|s| s.to_vec()), 20, false)
                    .await?;
                Value::Array(rows.into_iter().map(|r| r.metadata).collect())
            }
            Action::Attention => {
                mutate(Operation::Attention {
                    identity: owner.into(),
                })
                .await?
            }
            Action::Key(id) => {
                // Python json.dumps(..., ensure_ascii=False, sort_keys=True) separates with spaces.
                let material = format!(
                    "[{}, {{\"calendar_manual_supersession_v1\": {}}}]",
                    json!(owner),
                    json!(id)
                );
                json!(format!("{:x}", Sha256::digest(material.as_bytes())))
            }
            Action::Status(key) => json!(self.journal.statuses(&[key.into()]).await?.get(key)),
            Action::Statuses(keys) => json!(
                self.journal
                    .statuses(&keys.into_iter().cloned().collect::<Vec<_>>())
                    .await?
            ),
            Action::Matches(line) => {
                json!(calendar_search::visible(self.session, vec![line.into()]).await?)
            }
            Action::Managed(id) => mutate(Operation::Managed { event: id.into() }).await?,
            Action::Unresolved(identity) => {
                mutate(Operation::Unresolved {
                    identity: identity.into(),
                })
                .await?
            }
            Action::State(id, state) => {
                mutate(Operation::State {
                    identity: owner.into(),
                    event: id.into(),
                    state: state.into(),
                })
                .await?
            }
            Action::Detail(id) => self.session.visible_detail_rows(id).await?,
            Action::Backup(id, value) => {
                mutate(Operation::Backup {
                    identity: owner.into(),
                    event: id.into(),
                    value,
                })
                .await?
            }
            Action::Reserve(key) => json!(self.journal.reserve_event(vec![key.into()]).await?),
            Action::Delete {
                id,
                original,
                keep,
                human,
            } => {
                self.session
                    .remove_superseded_event(id, original, keep, human, || async {
                        (self.guard)()
                            .await
                            .map_err(|_| company_netask::Error::Binding)
                    })
                    .await?;
                Value::Null
            }
            Action::List(day) => self.session.visible_calendar_rows(day, day).await?,
            Action::Done(key) => {
                self.journal.done(&[key.into()], None).await?;
                Value::Null
            }
        })
    }
    async fn download<'a>(&'a self, id: &'a str, file: &'a Value) -> Result<Vec<u8>> {
        let field = |k: &str| file[k].as_str().ok_or_else(|| error(INCOMPLETE));
        Ok(self
            .session
            .backup_calendar_attachment(id, field("name")?, field("url")?)
            .await?)
    }
}

/// The caller holds the cross-process calendar write lock through this entire operation.
pub async fn reconcile_native<'a>(
    journal: &'a Journal,
    catalogue: &'a OutputCatalog,
    session: &'a Session,
    keys: Option<&'a [String]>,
    guard: &'a Guard<'a>,
) -> Result<Value> {
    run(
        &Native {
            journal,
            catalogue,
            session,
            keys,
            guard,
        },
        session.identity(),
    )
    .await
}
