use super::Options;
use crate::{Error, digest, err, internal};
use chrono::{Duration, SecondsFormat, Utc};
use redis::{AsyncCommands, aio::MultiplexedConnection};
use serde_json::json;
pub struct Guard {
    pair: String,
    name: String,
}
impl Guard {
    pub fn new(who: &str, ip: &str) -> Self {
        let who = who.trim().to_lowercase();
        Self {
            pair: digest(&format!("{who}|{ip}")),
            name: digest(&who),
        }
    }
    fn keys(&self) -> [String; 5] {
        [
            format!("login_fail:pair:{}", self.pair),
            format!("login_cooldown:pair:{}", self.pair),
            format!("login_fail:account:{}", self.name),
            format!("login_lock:account:{}", self.name),
            format!("login_pairs:account:{}", self.name),
        ]
    }
    fn locked(until: &str) -> Error {
        err(423, json!({"code":"account_locked","locked_until":until}))
    }
    fn cooldown(ttl: u64) -> Error {
        let mut e = err(
            429,
            json!({"code":"login_cooldown","retry_after_seconds":ttl}),
        );
        e.2 = Some(ttl);
        e
    }
    pub async fn check(
        &self,
        conn: &mut MultiplexedConnection,
        cfg: &Options,
    ) -> Result<(), Error> {
        let keys = self.keys();
        if let Some(until) = conn
            .get::<_, Option<String>>(&keys[3])
            .await
            .map_err(|_| internal())?
        {
            return Err(Self::locked(&until));
        }
        let ttl: i64 = conn.ttl(&keys[1]).await.map_err(|_| internal())?;
        if ttl != -2 {
            return Err(Self::cooldown(if ttl > 0 {
                ttl as u64
            } else {
                cfg.cooldown
            }));
        }
        Ok(())
    }
    pub async fn clear(&self, conn: &mut MultiplexedConnection) -> Result<(), Error> {
        let _: i32 = conn.del(&self.keys()[..4]).await.map_err(|_| internal())?;
        Ok(())
    }
    pub async fn failure(&self, conn: &mut MultiplexedConnection, cfg: &Options) -> Error {
        let until = (Utc::now() + Duration::seconds(cfg.lock as i64))
            .to_rfc3339_opts(SecondsFormat::Secs, true);
        let script = redis::Script::new(
            r#"
redis.call('SADD',KEYS[5],ARGV[1]); redis.call('EXPIRE',KEYS[5],ARGV[2])
local pair=redis.call('INCR',KEYS[1]); local acct=redis.call('INCR',KEYS[3])
if redis.call('TTL',KEYS[1])<0 then redis.call('EXPIRE',KEYS[1],ARGV[3]) end
if redis.call('TTL',KEYS[3])<0 then redis.call('EXPIRE',KEYS[3],ARGV[3]) end
if acct>=tonumber(ARGV[4]) then redis.call('SET',KEYS[4],ARGV[5],'EX',ARGV[6]); redis.call('DEL',KEYS[3]); return -2 end
if pair>=tonumber(ARGV[7]) then redis.call('SET',KEYS[2],'1','EX',ARGV[8]); return -1 end
return pair
"#,
        );
        let result = script
            .prepare_invoke()
            .key(&self.keys()[..])
            .arg(&self.pair)
            .arg(cfg.window.max(cfg.cooldown).max(cfg.lock))
            .arg(cfg.window)
            .arg(cfg.lock_count)
            .arg(&until)
            .arg(cfg.lock)
            .arg(cfg.cooldown_count)
            .arg(cfg.cooldown)
            .invoke_async::<i64>(conn)
            .await;
        match result {
            Ok(-2) => Self::locked(&until),
            Ok(-1) => Self::cooldown(cfg.cooldown),
            Ok(n) => err(
                401,
                json!({"code":"invalid_credentials","remaining_attempts":cfg.cooldown_count.saturating_sub(n as u64)}),
            ),
            Err(_) => internal(),
        }
    }
}
