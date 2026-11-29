//! EIP credential persistence shared with the original automatic worker.
use super::{Result, catalog::OutputCatalog, invalid};
use serde::{Deserialize, Serialize};

use sqlx::Row;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct Secret {
    pub account: String,
    pub password: String,
}
pub struct Binding {
    pub generation: String,
    pub identity: String,
    pub secret: Secret,
}
impl OutputCatalog {
    /// Persist only after the private EIP session actor validated this login.
    pub async fn bind_account(
        &self,
        owner: &str,
        identity: &str,
        secret: &Secret,
        generation: &str,
        enabled: bool,
    ) -> Result<()> {
        let schema = &self.schema;
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!("{schema}:eip_account_bindings"))
            .execute(&mut *tx)
            .await?;
        let occupied: bool = sqlx::query_scalar(&format!(
            "SELECT EXISTS(SELECT 1 FROM {schema}.accounts WHERE identity=$1 AND owner<>$2)"
        ))
        .bind(identity)
        .bind(owner)
        .fetch_one(&mut *tx)
        .await?;
        if occupied {
            return Err(invalid(
                "此 EIP 帳號已綁定另一個 WebUI 使用者的自動處理，請先解除原綁定。",
            ));
        }
        let full:bool=sqlx::query_scalar(&format!("SELECT count(*)>=64 AND NOT EXISTS(SELECT 1 FROM {schema}.accounts WHERE owner=$1) FROM {schema}.accounts"))
            .bind(owner).fetch_one(&mut *tx).await?;
        if full {
            return Err(invalid("自動處理帳號數已達上限。"));
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs_f64();
        sqlx::query(&format!("INSERT INTO {schema}.scan_origins(owner,identity,scan_start) VALUES($1,$2,$3) ON CONFLICT DO NOTHING"))
            .bind(owner).bind(identity).bind(now-86400.0).execute(&mut *tx).await?;
        #[derive(Serialize)]
        struct Envelope<'a> {
            owner: &'a str,
            value: &'a Secret,
        }
        let serialized = Zeroizing::new(serde_json::to_vec(&Envelope {
            owner,
            value: secret,
        })?);
        let encrypted = self.cipher.encrypt(&serialized).into_bytes();
        let msg = if enabled {
            "已啟用，等待首次自動處理"
        } else {
            "已保存憑證；自動處理未啟用"
        };
        sqlx::query(&format!("INSERT INTO {schema}.accounts(owner,identity,secret,generation,enabled,next_run,scan_start,message)
            SELECT $1,$2,$3,$4,$5,$6,scan_start,$7 FROM {schema}.scan_origins WHERE owner=$1 AND identity=$2
            ON CONFLICT(owner) DO UPDATE SET identity=excluded.identity,secret=excluded.secret,generation=excluded.generation,
            enabled=excluded.enabled,next_run=excluded.next_run,scan_start=excluded.scan_start,failures=0,message=excluded.message"))
            .bind(owner).bind(identity).bind(encrypted).bind(generation).bind(enabled).bind(now+15.0).bind(msg).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
    pub async fn forget_account(&self, owner: &str) -> Result<()> {
        sqlx::query(&format!(
            "DELETE FROM {}.accounts WHERE owner=$1",
            self.schema
        ))
        .bind(owner)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
    pub async fn pause_account(&self, owner: &str, generation: &str) -> Result<()> {
        self.pause_binding(owner, generation, None).await
    }

    /// An unattended scan may lose its owner while another browser relinks.
    /// Only revoke the generation that supplied this scan's login.
    pub async fn pause_binding(
        &self,
        owner: &str,
        generation: &str,
        expected: Option<&str>,
    ) -> Result<()> {
        sqlx::query(&format!(
            "UPDATE {}.accounts SET enabled=false,generation=$1,message='已暫停' WHERE owner=$2 AND ($3::text IS NULL OR (enabled AND generation=$3))",
            self.schema
        ))
        .bind(generation)
        .bind(owner)
        .bind(expected)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
    pub async fn saved_binding(&self, owner: &str) -> Result<Option<Binding>> {
        let row = sqlx::query(&format!(
            "SELECT identity,generation,secret FROM {}.accounts WHERE owner=$1",
            self.schema
        ))
        .bind(owner)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let secret = serde_json::from_value(self.decode_owned(owner, row.try_get("secret")?)?)?;
        Ok(Some(Binding {
            generation: row.try_get("generation")?,
            identity: row.try_get("identity")?,
            secret,
        }))
    }
}
