//! `adt auth keygen` and `adt auth rotate-key` (old key from ADT_MASTER_KEY_OLD).
//!
//! Owner: workstream B. Keys are read from the environment (or the `_FILE` variants) only,
//! never from argv, and never printed except by `keygen` itself.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use super::{MasterKey, Vault};
use crate::auth::{auth_db_path, AuthDb};
use crate::config;

#[derive(clap::Args, Debug)]
pub struct AuthArgs {
    #[command(subcommand)]
    pub command: AuthCmd,
}

#[derive(clap::Subcommand, Debug)]
pub enum AuthCmd {
    /// Print a new random master key (base64) for ADT_MASTER_KEY
    Keygen {
        /// Write the key to this new file (mode 0600) instead of printing it, e.g. a Docker
        /// secret. Refuses to overwrite an existing file.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Re-encrypt every stored connection under ADT_MASTER_KEY (old key in ADT_MASTER_KEY_OLD)
    RotateKey,
}

/// Process exit code: 0 done, 2 configuration problem (message on stderr).
pub fn run(args: AuthArgs) -> Result<i32> {
    match args.command {
        AuthCmd::Keygen { out: None } => {
            println!("{}", MasterKey::generate_base64());
            Ok(0)
        }
        AuthCmd::Keygen { out: Some(path) } => {
            write_new_key(&path)?;
            eprintln!("Wrote a new master key to {}. Point ADT_MASTER_KEY_FILE at it.", path.display());
            Ok(0)
        }
        AuthCmd::RotateKey => {
            let new = match MasterKey::from_env()? {
                Some(k) => k,
                None => {
                    eprintln!("Set ADT_MASTER_KEY (or ADT_MASTER_KEY_FILE) to the NEW key and ADT_MASTER_KEY_OLD to the old one.");
                    return Ok(2);
                }
            };
            let old = match config::secret("ADT_MASTER_KEY_OLD") {
                Some(v) => MasterKey::from_base64(&v).context("ADT_MASTER_KEY_OLD must be 32 bytes, base64")?,
                None => {
                    eprintln!("Set ADT_MASTER_KEY_OLD (or ADT_MASTER_KEY_OLD_FILE) to the key the connections are encrypted with now.");
                    return Ok(2);
                }
            };
            let path = auth_db_path();
            if !path.exists() {
                eprintln!("No auth database at {}; nothing to rotate.", path.display());
                return Ok(2);
            }
            let n = rotate_db(AuthDb::open(&path)?, new, &old)?;
            println!("Re-encrypted {n} connection(s) under the new master key. Keep only ADT_MASTER_KEY from now on.");
            Ok(0)
        }
    }
}

/// The rotation itself, with keys passed in (tests do not touch the environment).
pub fn rotate_db(db: AuthDb, new: MasterKey, old: &MasterKey) -> Result<usize> {
    Vault::new(db, Some(new)).rotate(old)
}

fn write_new_key(path: &Path) -> Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = match opts.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => bail!("{} already exists; not overwriting it", path.display()),
        Err(e) => return Err(e).with_context(|| format!("cannot create {}", path.display())),
    };
    let key = zeroize::Zeroizing::new(MasterKey::generate_base64());
    f.write_all(key.as_bytes())?;
    f.write_all(b"\n")?;
    f.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::tests::{alpaca_fields, key_copy, setup, test_key};
    use crate::vault::{Env, Provider};

    #[test]
    fn keygen_writes_a_private_file_once() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("adt_master_key");
        write_new_key(&p).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(MasterKey::from_base64(text.trim()).is_ok());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(write_new_key(&p).is_err(), "never overwrites");
        assert_ne!(MasterKey::generate_base64(), MasterKey::generate_base64());
    }

    #[test]
    fn rotate_db_moves_rows_to_the_new_key() {
        let dir = tempfile::tempdir().unwrap();
        let old = test_key();
        let (auth, vault, a, _) = setup(dir.path(), Some(key_copy(&old)));
        vault.save(a, Provider::Alpaca, Env::Paper, &alpaca_fields(), true).unwrap();
        let new = test_key();
        assert_eq!(rotate_db(auth.db.clone(), key_copy(&new), &old).unwrap(), 1);
        let after = Vault::new(auth.db.clone(), Some(new));
        assert!(after.load(a, Provider::Alpaca, Env::Paper).unwrap().is_some());
    }
}
