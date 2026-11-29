//! Versioned PostgreSQL migrations shared by the EIP and Company Agent processes.
mod keys;
use sqlx::{Connection, PgConnection};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
#[derive(Clone, Copy)]
pub enum Service {
    Agent,
    Eip,
}
impl Service {
    pub fn name(self) -> &'static str {
        match self {
            Self::Agent => "company_agent",
            Self::Eip => "eip",
        }
    }
    fn migrations(self) -> &'static [(i32, &'static str)] {
        macro_rules! files{($dir:literal, $($number:literal:$filename:literal),+)=>{&[$(($number,include_str!(concat!("../sql/",$dir,"/",$filename,".sql")))),+]};}
        match self {
            Self::Agent => files!("agent",1:"01",2:"02",3:"03",4:"04",5:"05",6:"06"),
            Self::Eip => {
                files!("eip",2:"02",3:"03",4:"04",5:"05",6:"06",7:"07",8:"08",9:"09",10:"10",11:"11",12:"12")
            }
        }
    }
    pub fn schema_valid(self, schema: &str) -> bool {
        let prefix = self.name();
        schema.len() <= 63
            && (schema == prefix
                || schema
                    .strip_prefix(prefix)
                    .and_then(|s| s.strip_prefix('_'))
                    .is_some_and(|s| {
                        !s.is_empty()
                            && s.bytes()
                                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
                    }))
    }
    pub async fn ensure(self, db: &mut PgConnection, schema: &str, upgrade: bool) -> Result<i32> {
        if !self.schema_valid(schema) {
            return Err("invalid workflow schema".into());
        }
        let migrations = self.migrations();
        let expected = migrations.last().unwrap().0;
        let mut tx = db.begin().await?;
        sqlx::raw_sql("SET LOCAL lock_timeout='5000'; SET LOCAL statement_timeout='30000'")
            .execute(&mut *tx)
            .await?;
        if upgrade {
            let prefix = match self {
                Self::Agent => "company_agent:schema:",
                Self::Eip => "examples.official_document_workflow:",
            };
            sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
                .bind(format!("{prefix}{schema}"))
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query(&format!("SET LOCAL search_path TO {schema}"))
            .execute(&mut *tx)
            .await?;
        let exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(format!("{schema}.schema_migrations"))
            .fetch_one(&mut *tx)
            .await?;
        let version: i32 = if exists {
            sqlx::query_scalar("SELECT coalesce(max(version),0) FROM schema_migrations")
                .fetch_one(&mut *tx)
                .await?
        } else {
            0
        };
        if version > expected {
            return Err("workflow database version is newer than this service".into());
        }
        if version < expected {
            if !upgrade {
                return Err("workflow database needs upgrade".into());
            }
            if !exists {
                sqlx::query(&format!("CREATE SCHEMA IF NOT EXISTS {schema}"))
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("CREATE TABLE schema_migrations(version integer PRIMARY KEY,applied_at timestamptz NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&mut *tx).await?;
            }
            for &(n, sql) in migrations.iter().filter(|(n, _)| *n > version) {
                sqlx::raw_sql(sql).execute(&mut *tx).await?;
                sqlx::query("INSERT INTO schema_migrations(version) VALUES($1)")
                    .bind(n)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        tx.commit().await?;
        Ok(expected)
    }
}
