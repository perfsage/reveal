//! `reveal token create|list|revoke`.

use clap::{Args, Subcommand, ValueEnum};
use reveal_app::config::{database_path_from_vars, env_vars};
use reveal_app::tokens::Scope;
use std::path::PathBuf;

#[derive(Clone, Copy, ValueEnum)]
pub enum ScopeArg {
    Read,
    Ingest,
    Write,
    Admin,
}

impl From<ScopeArg> for Scope {
    fn from(s: ScopeArg) -> Scope {
        match s {
            ScopeArg::Read => Scope::Read,
            ScopeArg::Ingest => Scope::Ingest,
            ScopeArg::Write => Scope::Write,
            ScopeArg::Admin => Scope::Admin,
        }
    }
}

#[derive(Args)]
pub struct DatabaseArg {
    /// SQLite database path (default: from DATABASE_URL, else ./data/perfsage.db).
    #[arg(long, global = true)]
    database: Option<PathBuf>,
}

impl DatabaseArg {
    fn path(self) -> PathBuf {
        self.database.unwrap_or_else(|| database_path_from_vars(&env_vars()))
    }
}

#[derive(Subcommand)]
pub enum TokenCommand {
    /// Create a token and print it once.
    Create {
        #[arg(long)]
        name: String,
        /// read = GET; ingest = upload + read; write = edits + read; admin = everything.
        #[arg(long)]
        scope: ScopeArg,
        #[command(flatten)]
        db: DatabaseArg,
    },
    /// List tokens (never their secrets).
    List {
        #[command(flatten)]
        db: DatabaseArg,
    },
    /// Revoke a token by id.
    Revoke {
        id: String,
        #[command(flatten)]
        db: DatabaseArg,
    },
}

impl TokenCommand {
    pub fn run(self) -> Result<(), String> {
        match self {
            TokenCommand::Create { name, scope, db } => {
                let path = db.path();
                let token = reveal_app::app::create_token_blocking(&path, &name, scope.into())?;
                println!("{token}");
                eprintln!(
                    "Stored in {}. Copy the token now: it is not shown again.\nA server using this database now requires authentication.",
                    path.display()
                );
            }
            TokenCommand::List { db } => {
                for t in reveal_app::app::list_tokens_blocking(&db.path())? {
                    let state = t.revoked_at.as_ref().map_or("active", |_| "revoked");
                    println!("{}  {:<6}  {:<7}  {}  {}", t.id, t.scope, state, t.created_at, t.name);
                }
            }
            TokenCommand::Revoke { id, db } => {
                reveal_app::app::revoke_token_blocking(&db.path(), &id)?;
                eprintln!("revoked {id}");
            }
        }
        Ok(())
    }
}
