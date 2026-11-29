//! Adapt the MCP workspace grant to the shared, owner-bound EIP reader.
use super::{operations, Access, Authority, Error};
use company_agent::bound_reads::{
    self,
    eip::{Grant, Scope},
};
use serde_json::Value;
use sqlx::PgConnection;
struct Workspace<'a> {
    authority: &'a Authority,
    access: &'a Access,
    id: &'a str,
}
impl Grant for Workspace<'_> {
    fn check<'a>(
        &'a self,
        db: &'a mut PgConnection,
        revision: &'a str,
    ) -> bound_reads::eip::GrantCheck<'a> {
        Box::pin(async move {
            let a = self.authority;
            let snap = operations::context(&a.eip, a.eip_ack, db, self.access, self.id)
                .await
                .map_err(|e| match e {
                    Error::Denied(c, m) => bound_reads::Error::Denied(c, m),
                    Error::Domain(c, m) => bound_reads::Error::Domain(c, m),
                    Error::Authentication => bound_reads::Error::Authentication,
                    Error::Unavailable => bound_reads::Error::Unavailable,
                })?;
            if snap["eip_generation"] != revision {
                return Err(bound_reads::Error::Denied(
                    "resource_unavailable",
                    "EIP 來源與目前本人綁定或工作不符。",
                ));
            }
            Ok(())
        })
    }
}
pub(super) async fn execute(
    s: &Authority,
    access: &Access,
    name: &str,
    args: &Value,
) -> Result<Value, Error> {
    let id = args["workspace"].as_str().ok_or_else(super::invalid)?;
    let mut db = s.db.acquire().await?;
    let snap = operations::context(&s.eip, s.eip_ack, &mut db, access, id).await?;
    let rev = snap["eip_generation"]
        .as_str()
        .ok_or_else(super::invalid)?
        .to_owned();
    drop(db);
    let workspace = Workspace {
        authority: s,
        access,
        id,
    };
    let scope = Scope {
        db: &s.db,
        accounts: &s.netask,
        schema: &s.schema,
        owner: &access.owner,
        id,
        rev,
        grant: &workspace,
    };
    if name == "eip_calendar_prepare" {
        let mut result = company_agent::calendar_drafts::prepare(&scope, args).await?;
        let file = result["files"][0]["id"]
            .as_str()
            .ok_or(Error::Unavailable)?;
        result["confirmation_url"] =
            serde_json::json!(format!("{}/agents/mcp?calendar={file}", s.cfg.origin));
        return Ok(result);
    }
    Ok(bound_reads::eip::execute(scope, name, args, None).await?)
}
