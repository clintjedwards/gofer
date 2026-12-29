//! Contains the data storage interface in which Gofer stores all internal data.
//!
//! As a special concession made we use String to keep epoch millisecond time due to Sqlite's limitation
//! in using only i64. We want most epoch millisecond representations to instead just be u64
//!
//! ## Transactions
//!
//! Transactions are handled by calling `open_tx` like so:
//!
//! ```ignore
//! let mut tx = storage.open_tx().await;
//! let some_db_call(&mut tx).await;
//! let some_other_db_call(&mut tx).await;
//! tx.commit() // Make sure you call commit or changes made inside the transaction wont be changed.
//! ```
//! Sqlite optimizations started from: https://kerkour.com/sqlite-for-servers
//!
//! ## Two databases
//!
//! Events live in their own database file, next to the main one. Sqlite only allows one write at a time per database,
//! and runs can't move forward until their events are saved, so sharing would leave them waiting behind every other
//! write. A connection only reaches the tables of the database it came from: [`events`] needs one from
//! [`Db::new_events`], and everything else needs one from [`Db::new`].
pub mod deployments;
pub mod events;
pub mod extension_images;
pub mod extension_registrations;
pub mod extension_subscriptions;
pub mod image_blobs;
pub mod namespaces;
pub mod object_store_extension_keys;
pub mod object_store_pipeline_keys;
pub mod pipeline_configs;
pub mod pipeline_metadata;
pub mod roles;
pub mod runs;
pub mod secret_store_global_keys;
pub mod secret_store_pipeline_keys;
pub mod system;
pub mod task_executions;
pub mod tasks;
pub mod tokens;

use anyhow::{Context, Result};
use sqlx::{
    Pool, Sqlite, Transaction, migrate, migrate::Migrator, pool::PoolConnection,
    sqlite::SqliteConnectOptions, sqlite::SqlitePoolOptions,
};
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{
    fs::{File, create_dir_all},
    io,
    ops::Deref,
    path::Path,
};

#[derive(thiserror::Error, Debug, PartialEq, Eq)]
pub enum StorageError {
    #[error("could not establish connection to database; {0}")]
    Connection(String),

    #[error("requested entity not found")]
    NotFound,

    #[error("entity already exists")]
    Exists,

    #[error("request did not update any fields")]
    NoFieldsUpdated,

    #[error("did not find required foreign key for query; {0}")]
    ForeignKeyViolation(String),

    #[error(
        "unexpected storage error occurred; code: {code:?}; message: {message}; query: {query}"
    )]
    GenericDBError {
        code: Option<String>,
        message: String,
        query: String,
    },
}

/// Sqlite Errors are determined by database error code. We map these to the specific code so that
/// when we come back with a database error we can detect which one happened.
/// See the codes here: https://www.sqlite.org/rescode.html
fn map_sqlx_error(e: sqlx::Error, query: impl AsRef<str>) -> StorageError {
    let query = query.as_ref();
    match e {
        sqlx::Error::RowNotFound => StorageError::NotFound,
        sqlx::Error::Database(database_err) => {
            if let Some(err_code) = database_err.code() {
                match err_code.deref() {
                    "1555" => StorageError::Exists,
                    "787" => StorageError::ForeignKeyViolation(database_err.to_string()),
                    _ => StorageError::GenericDBError {
                        code: Some(err_code.to_string()),
                        message: format!("Unmapped error occurred; {}", database_err),
                        query: query.into(),
                    },
                }
            } else {
                StorageError::GenericDBError {
                    code: None,
                    message: database_err.to_string(),
                    query: query.into(),
                }
            }
        }
        _ => StorageError::GenericDBError {
            code: None,
            message: e.to_string(),
            query: query.into(),
        },
    }
}

#[derive(Debug, Clone)]
pub struct Db {
    write_pool: Pool<Sqlite>,
    read_pool: Pool<Sqlite>,
}

// Create file, and the directory it's in, if not exists.
fn touch_file(path: &Path) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        create_dir_all(dir)?;
    }

    if !path.exists() {
        File::create(path)?;
    }

    Ok(())
}

/// Where the events database goes for a main database at `storage_path`: beside it, so `/var/lib/gofer/gofer.db` gets
/// `/var/lib/gofer/gofer_events.db`. It isn't its own setting because its default would be in `/tmp`, and anyone who
/// missed it while upgrading would lose their events on the next reboot.
pub fn events_path(storage_path: &str) -> String {
    let path = Path::new(storage_path);

    let mut name = path.file_stem().unwrap_or_default().to_os_string();
    name.push("_events");

    let mut events_path = path.with_file_name(name).into_os_string();
    if let Some(extension) = path.extension() {
        events_path.push(".");
        events_path.push(extension);
    }

    events_path.to_string_lossy().into_owned()
}

impl Db {
    /// Opens the main database, which holds everything except events.
    pub async fn new(path: &str) -> Result<Self> {
        Self::open(path, migrate!("src/storage/migrations")).await
    }

    /// Opens the events database.
    pub async fn new_events(path: &str) -> Result<Self> {
        Self::open(path, migrate!("src/storage/event_migrations")).await
    }

    async fn open(path: &str, migrator: Migrator) -> Result<Self> {
        touch_file(Path::new(path))
            .with_context(|| format!("Could not create database file at '{path}'"))?;

        // We create two different pools of connections. The read pool has many connections and is high concurrency.
        // The write pool is essentially a single connection in which only one write can be made at a time.
        // Not using this paradigm may result in sqlite "database is locked(error: 5)" errors because of the
        // manner in which sqlite handles transactions.
        let connect_options = SqliteConnectOptions::from_str(&format!("sqlite://{}", path))
            .with_context(|| format!("Could not parse database path '{path}'"))?
            // * journal_mode: Turns on WAL mode which increases concurrency and reliability.
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            // * synchronous: Tells sqlite to not sync to disk as often and specifically only focus on syncing at critcal
            //   junctures. This makes sqlite speedier and also has no downside because we have WAL mode.
            .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
            // * foreign_keys: Turns on relational style foreign keys. A must have.
            .foreign_keys(true)
            // * busy_timeout: How long should a sqlite query try before it returns an error. Very helpful to avoid
            .busy_timeout(std::time::Duration::from_secs(5));

        let read_pool = SqlitePoolOptions::new()
            .max_connections(10)
            .connect_with(connect_options.clone())
            .await
            .with_context(|| format!("Could not open database at '{path}'"))?;
        let write_pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(connect_options)
            .await
            .with_context(|| format!("Could not open database at '{path}'"))?;

        migrator
            .run(&write_pool)
            .await
            .context("Could not apply database migrations")?;

        Ok(Db {
            write_pool,
            read_pool,
        })
    }

    pub async fn write_conn(&self) -> Result<PoolConnection<Sqlite>, StorageError> {
        self.write_pool
            .acquire()
            .await
            .map_err(|e| StorageError::Connection(format!("{:?}", e)))
    }

    pub async fn read_conn(&self) -> Result<PoolConnection<Sqlite>, StorageError> {
        self.read_pool
            .acquire()
            .await
            .map_err(|e| StorageError::Connection(format!("{:?}", e)))
    }

    pub async fn open_tx(&self) -> Result<Transaction<'_, Sqlite>, StorageError> {
        // Sqlite opens transactions as DEFERRED by default, which means no lock is taken until the first write.
        // If another write lands in between, our transaction fails with "database is busy" when it tries to
        // upgrade. IMMEDIATE grabs the write lock up front so that can't happen.
        self.write_pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| StorageError::Connection(format!("{:?}", e)))
    }
}

/// Return the current epoch time in milliseconds.
pub fn epoch_milli() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::ops::Deref;

    pub struct TestHarness {
        pub db: Db,
        pub storage_path: String,
    }

    impl TestHarness {
        pub async fn new() -> Self {
            // Tests run at the same time, so each one needs a name that no other test will pick.
            let storage_path = format!(
                "/tmp/gofer_tests_storage{}.db",
                uuid::Uuid::now_v7().simple()
            );

            let db = Db::new(&storage_path).await.unwrap();

            Self { db, storage_path }
        }

        pub async fn new_events() -> Self {
            let storage_path = format!(
                "/tmp/gofer_tests_events{}.db",
                uuid::Uuid::now_v7().simple()
            );

            let db = Db::new_events(&storage_path).await.unwrap();

            Self { db, storage_path }
        }
    }

    impl Deref for TestHarness {
        type Target = Db;

        fn deref(&self) -> &Self::Target {
            &self.db
        }
    }

    #[tokio::test]
    async fn creates_missing_directories() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("some/dir/gofer.db");

        Db::new(&path.to_string_lossy()).await.unwrap();

        assert!(path.exists());
    }

    #[test]
    fn events_path_is_beside_the_main_database() {
        assert_eq!(events_path("/tmp/gofer.db"), "/tmp/gofer_events.db");
        assert_eq!(events_path("/srv/v1.2/data"), "/srv/v1.2/data_events");
        assert_eq!(events_path("gofer.db"), "gofer_events.db");
    }

    impl Drop for TestHarness {
        fn drop(&mut self) {
            std::fs::remove_file(&self.storage_path).unwrap();
            std::fs::remove_file(format!("{}{}", self.storage_path, "-shm")).unwrap();
            std::fs::remove_file(format!("{}{}", self.storage_path, "-wal")).unwrap();
        }
    }
}
