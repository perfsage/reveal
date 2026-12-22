//! API tokens: `rvl_<id>_<secret>`. Only the SHA-256 of the secret is stored.

use crate::db::{now, Db};
use crate::error::{AppError, AppResult};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, Row};
use subtle::ConstantTimeEq;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Read,
    Ingest,
    Write,
    Admin,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Read => "read",
            Scope::Ingest => "ingest",
            Scope::Write => "write",
            Scope::Admin => "admin",
        }
    }

    pub fn parse(s: &str) -> Option<Scope> {
        [Scope::Read, Scope::Ingest, Scope::Write, Scope::Admin].into_iter().find(|v| v.as_str() == s)
    }

    /// Every scope can read; `admin` can do everything.
    pub fn allows(self, needed: Scope) -> bool {
        self == Scope::Admin || needed == Scope::Read || self == needed
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct TokenRow {
    pub id: String,
    pub name: String,
    pub scope: String,
    pub created_at: String,
    pub revoked_at: Option<String>,
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn random_hex<const N: usize>() -> AppResult<String> {
    let mut buf = [0u8; N];
    getrandom::getrandom(&mut buf)
        .map_err(|e| AppError::Internal(format!("reading {N} random bytes for a token: {e}")))?;
    Ok(hex(&buf))
}

/// Splits a token into id and secret.
fn parse(token: &str) -> Option<(&str, &str)> {
    token.strip_prefix("rvl_")?.split_once('_')
}

/// Creates a token; the returned string is the only copy of the secret.
pub async fn create(db: &Db, name: &str, scope: Scope) -> AppResult<(TokenRow, String)> {
    let name = name.trim();
    if name.is_empty() {
        return Err(AppError::BadRequest("token name must not be empty".into()));
    }
    let row = TokenRow {
        id: random_hex::<6>()?,
        name: name.to_string(),
        scope: scope.as_str().to_string(),
        created_at: now(),
        revoked_at: None,
    };
    let secret = random_hex::<32>()?;
    sqlx::query("INSERT INTO api_token (id, name, scope, secret_hash, created_at) VALUES (?, ?, ?, ?, ?)")
        .bind(&row.id)
        .bind(&row.name)
        .bind(&row.scope)
        .bind(hex(&Sha256::digest(secret.as_bytes())))
        .bind(&row.created_at)
        .execute(db.pool())
        .await?;
    let token = format!("rvl_{}_{secret}", row.id);
    Ok((row, token))
}

/// The scope of a valid, unrevoked token.
pub async fn verify(db: &Db, token: &str) -> AppResult<Option<Scope>> {
    let Some((id, secret)) = parse(token) else { return Ok(None) };
    let Some(row) =
        sqlx::query("SELECT scope, secret_hash FROM api_token WHERE id = ? AND revoked_at IS NULL")
            .bind(id)
            .fetch_optional(db.pool())
            .await?
    else {
        return Ok(None);
    };
    let expected: String = row.get("secret_hash");
    let given = hex(&Sha256::digest(secret.as_bytes()));
    if !bool::from(expected.as_bytes().ct_eq(given.as_bytes())) {
        return Ok(None);
    }
    let scope: String = row.get("scope");
    Scope::parse(&scope)
        .map(Some)
        .ok_or_else(|| AppError::Internal(format!("token {id} has unknown scope {scope:?}")))
}

pub async fn list(db: &Db) -> AppResult<Vec<TokenRow>> {
    Ok(sqlx::query_as::<_, TokenRow>(
        "SELECT id, name, scope, created_at, revoked_at FROM api_token ORDER BY created_at, id",
    )
    .fetch_all(db.pool())
    .await?)
}

/// `false` if there is no active token with this id.
pub async fn revoke(db: &Db, id: &str) -> AppResult<bool> {
    Ok(sqlx::query("UPDATE api_token SET revoked_at = ? WHERE id = ? AND revoked_at IS NULL")
        .bind(now())
        .bind(id)
        .execute(db.pool())
        .await?
        .rows_affected()
        > 0)
}

async fn exists(db: &Db, sql: &str) -> AppResult<bool> {
    Ok(sqlx::query(sql).fetch_one(db.pool()).await?.get::<i64, _>("found") != 0)
}

/// Whether a token was ever created, revoked ones included.
pub async fn any_token_ever(db: &Db) -> AppResult<bool> {
    exists(db, "SELECT EXISTS (SELECT 1 FROM api_token) AS found").await
}

pub async fn has_active_token(db: &Db) -> AppResult<bool> {
    exists(db, "SELECT EXISTS (SELECT 1 FROM api_token WHERE revoked_at IS NULL) AS found").await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use sqlx::Row;

    #[tokio::test]
    async fn tokens_are_shown_once_and_stored_only_as_a_hash() {
        let db = Db::memory().await.unwrap();
        assert!(!any_token_ever(&db).await.unwrap());
        let (row, token) = create(&db, "ci", Scope::Ingest).await.unwrap();
        let (id, secret) = parse(&token).unwrap();
        assert_eq!(id, row.id);
        assert!(token.starts_with("rvl_") && secret.len() == 64, "{token}");
        let stored =
            sqlx::query("SELECT id, name, scope, secret_hash, created_at, revoked_at FROM api_token")
                .fetch_one(db.pool())
                .await
                .unwrap();
        for col in ["id", "name", "scope", "secret_hash", "created_at"] {
            assert!(!stored.get::<String, _>(col).contains(secret), "{col} leaks the secret");
        }
        assert_eq!(stored.get::<String, _>("secret_hash"), hex(&Sha256::digest(secret.as_bytes())));

        assert_eq!(verify(&db, &token).await.unwrap(), Some(Scope::Ingest));
        let wrong = format!("rvl_{id}_{}", "0".repeat(64));
        for bad in [wrong.as_str(), "rvl_nope_nope", "junk", ""] {
            assert_eq!(verify(&db, bad).await.unwrap(), None, "{bad:?}");
        }

        assert!(revoke(&db, &row.id).await.unwrap());
        assert!(!revoke(&db, &row.id).await.unwrap(), "already revoked");
        assert_eq!(verify(&db, &token).await.unwrap(), None);
        assert!(any_token_ever(&db).await.unwrap(), "revoking never re-opens the server");
        assert!(!has_active_token(&db).await.unwrap());
        assert!(list(&db).await.unwrap()[0].revoked_at.is_some());
    }

    #[test]
    fn scopes_allow_what_they_name() {
        use Scope::*;
        for (scope, allowed) in [
            (Read, vec![Read]),
            (Ingest, vec![Read, Ingest]),
            (Write, vec![Read, Write]),
            (Admin, vec![Read, Ingest, Write, Admin]),
        ] {
            for need in [Read, Ingest, Write, Admin] {
                assert_eq!(scope.allows(need), allowed.contains(&need), "{scope:?} -> {need:?}");
            }
        }
        assert_eq!(Scope::parse("write"), Some(Write));
        assert_eq!(Scope::parse("root"), None);
    }

    #[tokio::test]
    async fn token_names_are_required() {
        let db = Db::memory().await.unwrap();
        assert!(create(&db, "  ", Scope::Read).await.unwrap_err().to_string().contains("name"));
    }
}
