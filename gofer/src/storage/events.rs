use crate::storage::{StorageError, map_sqlx_error};
use futures::TryFutureExt;
use sqlx::{FromRow, SqliteConnection};

#[derive(Clone, Debug, Default, FromRow)]
pub struct Event {
    pub id: String,
    pub kind: String,
    pub details: String,
    pub emitted: String,
}

pub async fn insert(conn: &mut SqliteConnection, event: &Event) -> Result<(), StorageError> {
    let sql = "INSERT INTO events (id, kind, details, emitted) VALUES (?, ?, ?, ?);";

    let query = sqlx::query(sql)
        .bind(&event.id)
        .bind(&event.kind)
        .bind(&event.details)
        .bind(&event.emitted);

    query
        .execute(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await?;

    Ok(())
}

pub async fn list(
    conn: &mut SqliteConnection,
    offset: i64,
    limit: i64,
    reverse: bool,
) -> Result<Vec<Event>, StorageError> {
    let sql = if reverse {
        "SELECT id, kind, details, emitted FROM events ORDER BY id DESC LIMIT ? OFFSET ?;"
    } else {
        "SELECT id, kind, details, emitted FROM events ORDER BY id ASC LIMIT ? OFFSET ?;"
    };

    let query = sqlx::query_as::<_, Event>(sql).bind(limit).bind(offset);

    query
        .fetch_all(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

/// Lists the events that come after `id`, oldest first. The id doesn't have to belong to an event.
pub async fn list_after(
    conn: &mut SqliteConnection,
    id: &str,
    limit: i64,
) -> Result<Vec<Event>, StorageError> {
    let sql = "SELECT id, kind, details, emitted FROM events WHERE id > ? ORDER BY id LIMIT ?;";

    let query = sqlx::query_as::<_, Event>(sql).bind(id).bind(limit);

    query
        .fetch_all(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

pub async fn get(conn: &mut SqliteConnection, id: &str) -> Result<Event, StorageError> {
    let sql = "SELECT id, kind, details, emitted FROM events WHERE id = ?;";

    let query = sqlx::query_as::<_, Event>(sql).bind(id);

    query
        .fetch_one(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

pub async fn delete(conn: &mut SqliteConnection, id: &str) -> Result<(), StorageError> {
    let sql = "DELETE FROM events WHERE id = ?;";

    let query = sqlx::query(sql).bind(id);

    query
        .execute(conn)
        .map_ok(|_| ())
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

/// Deletes up to `limit` of the oldest events whose id sorts before `id`, and returns how many it deleted. Event ids
/// are UUIDv7, which sort by when they were created, so this removes events created before the time `id` holds.
pub async fn delete_before(
    conn: &mut SqliteConnection,
    id: &str,
    limit: i64,
) -> Result<u64, StorageError> {
    let sql =
        "DELETE FROM events WHERE id IN (SELECT id FROM events WHERE id < ? ORDER BY id LIMIT ?);";

    let query = sqlx::query(sql).bind(id).bind(limit);

    query
        .execute(conn)
        .map_ok(|result| result.rows_affected())
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TestHarness;
    use sqlx::{Sqlite, pool::PoolConnection};

    async fn setup() -> Result<(TestHarness, PoolConnection<Sqlite>), Box<dyn std::error::Error>> {
        let harness = TestHarness::new_events().await;
        let mut conn = harness.write_conn().await.unwrap();

        let event = Event {
            id: "some_id".into(),
            kind: "some_kind".into(),
            details: "some_details".into(),
            emitted: "some_time".into(),
        };

        let event2 = Event {
            id: "some_id_2".into(),
            kind: "some_kind".into(),
            details: "some_details".into(),
            emitted: "some_time".into(),
        };

        insert(&mut conn, &event).await?;
        insert(&mut conn, &event2).await?;

        Ok((harness, conn))
    }

    #[tokio::test]
    async fn test_list_events() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");

        let events = list(&mut conn, 0, 10, false)
            .await
            .expect("Failed to list events");

        assert_eq!(events.len(), 2);

        let events = list(&mut conn, 1, 1, false)
            .await
            .expect("Failed to list events with limit and offset");
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].id, "some_id_2",
            "The event id should match the second inserted event."
        );

        let events_reverse = list(&mut conn, 0, 2, false)
            .await
            .expect("Failed to list events in order");

        assert_eq!(events_reverse.len(), 2, "Should fetch two events.");
        assert_eq!(
            events_reverse[0].id, "some_id",
            "The first event should be the first one inserted."
        );
        assert_eq!(
            events_reverse[1].id, "some_id_2",
            "The second event should be the second one inserted."
        );

        let events_reverse = list(&mut conn, 0, 2, true)
            .await
            .expect("Failed to list events in reverse order");

        assert_eq!(events_reverse.len(), 2, "Should fetch two events.");
        assert_eq!(
            events_reverse[0].id, "some_id_2",
            "The first event in reverse order should be the last one inserted."
        );
        assert_eq!(
            events_reverse[1].id, "some_id",
            "The second event in reverse order should be the second one inserted."
        );
    }

    #[tokio::test]
    async fn test_get_event() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");

        let event = get(&mut conn, "some_id")
            .await
            .expect("Failed to get event");

        assert_eq!(event.id, "some_id");
        assert_eq!(event.kind, "some_kind");
        assert_eq!(event.details, "some_details");
        assert_eq!(event.emitted, "some_time");

        assert!(
            get(&mut conn, "non_existent_id").await.is_err(),
            "Should not have found an event"
        );
    }

    #[tokio::test]
    async fn test_delete_event() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");

        delete(&mut conn, "some_id")
            .await
            .expect("Failed to delete event");

        assert!(
            get(&mut conn, "some_id").await.is_err(),
            "Event should have been deleted"
        );
    }

    #[tokio::test]
    async fn test_delete_events_before() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");

        // "some_id" sorts before "some_id_2", which sorts before "some_id_3".
        let deleted = delete_before(&mut conn, "some_id_3", 1)
            .await
            .expect("Failed to delete events");
        assert_eq!(deleted, 1, "Should stop at the limit");
        assert!(
            get(&mut conn, "some_id").await.is_err(),
            "The oldest event should go first"
        );

        let deleted = delete_before(&mut conn, "some_id_3", 10)
            .await
            .expect("Failed to delete events");
        assert_eq!(deleted, 1);

        let deleted = delete_before(&mut conn, "some_id_3", 10)
            .await
            .expect("Failed to delete events");
        assert_eq!(deleted, 0, "Nothing should be left before the cutoff");
    }
}
