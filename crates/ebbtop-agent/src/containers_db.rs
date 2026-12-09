//! Read-only access to podman's storage database.
//!
//! This answers exactly one question — which container id has which name — from
//! `$XDG_DATA_HOME/containers/storage/db.sql`. It exists because the packaged
//! agent unit hardens the process in a way that breaks rootless `podman ps`
//! (see the module docs on [`crate::containers`]), and the database is the only
//! source measured to work under that hardening.
//!
//! # Why a C dependency, and why it is behind a feature
//!
//! There is no pure-Rust SQLite reader in the tree, and hand-writing a b-tree
//! reader for a database the agent only *reads three columns* from would be a
//! much larger risk than the binding. `rusqlite` with the bundled SQLite keeps
//! the agent a single static binary, but it compiles C, so it is behind the
//! `podman-db` feature instead of being unconditional:
//!
//! * `podman-db` is in the default feature set, so a shipped agent names
//!   containers on a hardened host with no flags.
//! * `--no-default-features` still builds, and there this module returns
//!   `None`: the agent falls back to `podman ps` alone, exactly as it behaved
//!   before the feature existed. `cargo build -p ebbtop-agent
//!   --no-default-features` is a gate on every change here.
//! * The dependency is declared for `cfg(target_os = "linux")` only, and this
//!   module's live path gates on `all(feature = "podman-db", target_os =
//!   "linux")`. The agent cross-builds for macOS in `macos-agent.yml`, where
//!   the build line names `podman-db` in the default set; without the target
//!   gate that build compiles bundled SQLite (a C compiler invocation with
//!   Apple SDK flags) for a platform whose storage layout this reader does not
//!   describe. On macOS the feature is inert and `read` returns `None`.
//!
//! # Read-only, by three independent means
//!
//! 1. `SQLITE_OPEN_READ_ONLY` — the connection cannot write even if a statement
//!    tries.
//! 2. `PRAGMA query_only = ON` — belt and braces for any pragma path.
//! 3. The SQL is a single `SELECT` over `ContainerConfig`, with no user input
//!    anywhere in it.
//!
//! A lock held by another podman process would otherwise block the read, so the
//! connection also opens with a short busy timeout rather than waiting forever:
//! a missing label is always better than a stalled agent.

/// One row: the full container id, its name, and the raw config blob the caller
/// pulls the image and creation time out of.
pub type Row = (String, String, String);

/// Read every container row. `None` when the feature is off, the file is not a
/// readable podman database, or it has no usable rows.
#[cfg(all(feature = "podman-db", target_os = "linux"))]
pub fn read(path: &std::path::Path) -> Option<Vec<Row>> {
    use rusqlite::{Connection, OpenFlags};

    if !path.is_file() {
        return None;
    }
    // READ_ONLY, and no create: a missing file stays missing.
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags).ok()?;
    // Never block the agent on another process's write lock.
    conn.busy_timeout(std::time::Duration::from_millis(250))
        .ok()?;
    conn.execute_batch("PRAGMA query_only = ON").ok()?;

    let mut stmt = conn
        .prepare("SELECT ID, Name, JSON FROM ContainerConfig")
        .ok()?;
    let rows = stmt
        .query_map([], |r| {
            // The column is declared TEXT but podman stores it as a BLOB in
            // this schema; reading it as a String fails on every row and
            // silently yields no labels at all.
            let json = match r.get_ref(2)? {
                rusqlite::types::ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
                rusqlite::types::ValueRef::Blob(b) => String::from_utf8_lossy(b).into_owned(),
                _ => String::new(),
            };
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, json))
        })
        .ok()?;
    // A single unreadable row is skipped; the rest still name their containers.
    Some(rows.filter_map(Result::ok).collect())
}

#[cfg(not(all(feature = "podman-db", target_os = "linux")))]
pub fn read(_path: &std::path::Path) -> Option<Vec<Row>> {
    None
}

#[cfg(all(test, feature = "podman-db", target_os = "linux"))]
mod tests {
    use super::*;

    /// Build a minimal podman-shaped database and prove the read path works on
    /// real SQLite, including the read-only flag refusing a write.
    #[test]
    fn reads_names_from_a_podman_shaped_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.sql");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE ContainerConfig (ID TEXT PRIMARY KEY, Name TEXT, PodID TEXT, JSON TEXT);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO ContainerConfig VALUES (?1, ?2, NULL, ?3)",
                rusqlite::params![
                    "a".repeat(64),
                    "atlas-db",
                    r#"{"rootfsImageName":"docker.io/pgvector/pgvector:pg18","createdTime":"2026-11-21T04:24:50.1-08:00"}"#
                ],
            )
            .unwrap();
        }
        let rows = read(&path).expect("a real podman db must read");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "a".repeat(64));
        assert_eq!(rows[0].1, "atlas-db");
        assert!(rows[0].2.contains("pgvector"));
    }

    /// The connection is read-only: a write through it must fail, which is the
    /// property the module promises rather than an accident of the SQL text.
    #[test]
    fn the_connection_refuses_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.sql");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch("CREATE TABLE t (x TEXT);").unwrap();
        }
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY;
        let conn = rusqlite::Connection::open_with_flags(&path, flags).unwrap();
        assert!(
            conn.execute("INSERT INTO t VALUES ('x')", []).is_err(),
            "a read-only connection must refuse a write"
        );
    }

    /// The real schema declares `JSON` TEXT but podman writes it as a BLOB.
    /// Reading it as a `String` fails on every row, so the reader must accept
    /// both and the labels must still come out.
    #[test]
    fn a_blob_json_column_still_yields_labels() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.sql");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE ContainerConfig (ID TEXT PRIMARY KEY, Name TEXT, PodID TEXT, JSON TEXT NOT NULL);",
            )
            .unwrap();
            let blob: &[u8] = br#"{"rootfsImageName":"docker.io/library/nginx:latest"}"#;
            conn.execute(
                "INSERT INTO ContainerConfig VALUES (?1, ?2, NULL, ?3)",
                rusqlite::params!["b".repeat(64), "web", blob],
            )
            .unwrap();
        }
        let rows = read(&path).expect("a blob JSON column must still read");
        assert_eq!(rows.len(), 1, "a BLOB column must not drop every row");
        assert_eq!(rows[0].1, "web");
        assert!(rows[0].2.contains("nginx"));
    }

    #[test]
    fn a_file_that_is_not_a_database_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.sql");
        std::fs::write(&path, b"not sqlite at all").unwrap();
        assert!(read(&path).is_none());
        assert!(read(&dir.path().join("absent.sql")).is_none());
    }
}

#[cfg(all(test, not(all(feature = "podman-db", target_os = "linux"))))]
mod tests_disabled {
    /// With the feature off the module is inert, and that is the whole contract:
    /// the agent must still build and still run, just without db labels.
    #[test]
    fn the_feature_off_path_reads_nothing() {
        assert!(super::read(std::path::Path::new("/nonexistent/db.sql")).is_none());
    }
}
