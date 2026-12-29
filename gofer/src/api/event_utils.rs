use crate::{
    api::{epoch_milli, extensions, runs, task_executions},
    storage,
};
use anyhow::{Context, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use strum::{Display, EnumDiscriminants, EnumIter, EnumString};
use tokio::sync::{broadcast, mpsc};
use tracing::{error, info, trace, warn};
use uuid::Uuid;

#[derive(
    Debug,
    PartialEq,
    Eq,
    EnumIter,
    EnumString,
    EnumDiscriminants,
    Display,
    Serialize,
    Deserialize,
    Clone,
    JsonSchema,
)]
#[strum_discriminants(derive(EnumString, Display, Hash))]
#[strum_discriminants(strum(serialize_all = "snake_case"))]
#[strum(serialize_all = "snake_case")]
#[strum(ascii_case_insensitive)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// The Any kind is a special event kind that denotes the caller wants to listen for any event.
    /// It should not be used as a normal event type(for example do not publish anything with it).
    /// It is internal only and not passed back on event streaming.
    Any,

    // Namespace events
    CreatedNamespace {
        namespace_id: String,
    },
    DeletedNamespace {
        namespace_id: String,
    },

    // Pipeline events
    DisabledPipeline {
        namespace_id: String,
        pipeline_id: String,
    },
    EnabledPipeline {
        namespace_id: String,
        pipeline_id: String,
    },
    CreatedPipeline {
        namespace_id: String,
        pipeline_id: String,
    },
    DeletedPipeline {
        namespace_id: String,
        pipeline_id: String,
    },

    // Deployment events
    StartedDeployment {
        namespace_id: String,
        pipeline_id: String,
        start_version: u64,
        end_version: u64,
    },
    CompletedDeployment {
        namespace_id: String,
        pipeline_id: String,
        start_version: u64,
        end_version: u64,
    },

    // Run events
    QueuedRun {
        namespace_id: String,
        pipeline_id: String,
        run_id: u64,
    },
    StartedRun {
        namespace_id: String,
        pipeline_id: String,
        run_id: u64,
    },
    CompletedRun {
        namespace_id: String,
        pipeline_id: String,
        run_id: u64,
        status: runs::Status,
    },
    StartedRunCancellation {
        namespace_id: String,
        pipeline_id: String,
        run_id: u64,
        /// Why the run is being cancelled. The run ends with this as its status reason.
        reason: runs::StatusReason,
    },

    // Task execution events
    CreatedTaskExecution {
        namespace_id: String,
        pipeline_id: String,
        run_id: u64,
        task_execution_id: String,
    },
    StartedTaskExecution {
        namespace_id: String,
        pipeline_id: String,
        run_id: u64,
        task_execution_id: String,
    },
    CompletedTaskExecution {
        namespace_id: String,
        pipeline_id: String,
        run_id: u64,
        task_execution_id: String,
        status: task_executions::Status,
    },
    StartedTaskExecutionCancellation {
        namespace_id: String,
        pipeline_id: String,
        run_id: u64,
        task_execution_id: String,
        timeout: u64,
    },

    // Extension events
    /// An extension started, stopped, failed, or stopped answering health checks. Reason says why, when there is one.
    ExtensionStateChanged {
        extension_id: String,
        state: extensions::State,
        reason: String,
    },

    // Subscriptions
    PipelineExtensionSubscriptionRegistered {
        namespace_id: String,
        pipeline_id: String,
        extension_id: String,
        subscription_id: String,
    },
    PipelineExtensionSubscriptionUnregistered {
        namespace_id: String,
        pipeline_id: String,
        extension_id: String,
        subscription_id: String,
    },

    // Permissioning eventss
    CreatedRole {
        role_id: String,
    },
    DeletedRole {
        role_id: String,
    },
}

/// A single event
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
pub struct Event {
    /// Unique identifier for event.
    pub id: String,

    /// The type of event it is.
    pub kind: Kind,

    /// Time event was performed in epoch milliseconds.
    pub emitted: u64,
}

impl TryFrom<storage::events::Event> for Event {
    type Error = anyhow::Error;

    fn try_from(value: storage::events::Event) -> Result<Self> {
        let emitted = value.emitted.parse::<u64>().with_context(|| {
            format!(
                "Could not parse field 'emitted' from storage value '{}'",
                value.emitted
            )
        })?;

        let kind: Kind = serde_json::from_str(&value.kind).with_context(|| {
            format!(
                "Could not parse field 'kind' from storage value '{}'",
                value.kind
            )
        })?;

        Ok(Event {
            id: value.id,
            kind,
            emitted,
        })
    }
}

impl TryFrom<Event> for storage::events::Event {
    type Error = anyhow::Error;

    fn try_from(value: Event) -> Result<Self> {
        let kind = serde_json::to_string(&value.kind).with_context(|| {
            format!(
                "Could not parse field 'kind' to storage value '{:#?}'",
                value.kind
            )
        })?;

        Ok(Self {
            id: value.id,
            kind,
            details: "test".into(),
            emitted: value.emitted.to_string(),
        })
    }
}

impl Event {
    pub fn new(kind: Kind) -> Self {
        Self {
            id: Uuid::now_v7().to_string(),
            kind,
            emitted: epoch_milli(),
        }
    }
}

/// A position in the event log that every event published so far comes before, and every later one comes after. Event
/// ids sort by when they were made, so a new id is all it takes; it doesn't belong to any event.
pub fn position_now() -> String {
    Uuid::now_v7().to_string()
}

/// How many events a listener reads from the database at a time while it's catching up.
const CATCH_UP_BATCH_SIZE: i64 = 50;

/// How long a listener waits before trying again when it can't read from the database.
const CATCH_UP_RETRY_DELAY: Duration = Duration::from_secs(1);

/// Hands out every event after a certain point, in order and without skipping any.
///
/// Events normally come from the broadcast channel, which is all in memory. The channel only holds so many though, and
/// drops the oldest ones on a listener that's too far behind. A run that missed one of its tasks finishing would wait
/// for it forever, so a listener that falls behind reads what it missed from the database and then goes back to the
/// channel. Listeners that start in the past catch up the same way.
pub struct EventListener {
    storage: storage::Db,
    channel: broadcast::Receiver<Event>,

    /// The id of the last event handed out, or the position to start after.
    position: String,

    /// Whether there might be events after `position` that can only be found in the database.
    catching_up: bool,

    /// Events read from the database that haven't been handed out yet.
    backlog: VecDeque<storage::events::Event>,
}

impl EventListener {
    /// Waits for the next event. It only returns an error once nothing can be published anymore.
    ///
    /// This gets used in `tokio::select!`, which drops it partway whenever another branch finishes first. That can't
    /// lose events, since nothing is taken out of the channel or the database without being kept in `self`.
    pub async fn next(&mut self) -> Result<Event> {
        loop {
            while let Some(stored) = self.backlog.pop_front() {
                self.position = stored.id.clone();

                // Events saved by an older version of Gofer might not parse anymore. Stopping on one would keep the
                // listener from ever getting to the events after it.
                match Event::try_from(stored) {
                    Ok(event) => return Ok(event),
                    Err(err) => {
                        warn!(id = self.position, error = %format!("{err:#}"), "Skipping event that can't be read");
                    }
                }
            }

            if self.catching_up {
                match self.read_backlog().await {
                    Ok(events) => {
                        // Events are saved before they're sent to the channel, so once a read comes up short,
                        // everything newer is either in the channel already or on its way there.
                        self.catching_up = events.len() as i64 == CATCH_UP_BATCH_SIZE;
                        self.backlog = events.into();
                    }
                    Err(err) => {
                        error!(error = %err, "Could not read events from database; trying again");
                        tokio::time::sleep(CATCH_UP_RETRY_DELAY).await;
                    }
                }

                continue;
            }

            match self.channel.recv().await {
                // The channel can still hold events that were already read from the database.
                Ok(event) if event.id <= self.position => {}
                Ok(event) => {
                    self.position = event.id.clone();
                    return Ok(event);
                }
                Err(broadcast::error::RecvError::Lagged(_)) => self.catching_up = true,
                Err(err @ broadcast::error::RecvError::Closed) => {
                    return Err(err).context("Could not receive event");
                }
            }
        }
    }

    async fn read_backlog(&self) -> Result<Vec<storage::events::Event>, storage::StorageError> {
        let mut conn = self.storage.read_conn().await?;
        storage::events::list_after(&mut conn, &self.position, CATCH_UP_BATCH_SIZE).await
    }
}

/// The event bus is a central handler for all things related to events with the application.
/// It allows a subscriber to listen to events and a sender to emit events.
/// This is useful as it provides an internal interface for functions to listen for events.
/// But it's even more powerful when you think of the outside applications that can be written on top.
///
/// Published events go into a queue, and a single task takes them out one at a time, saving each one before sending it
/// to listeners. Everything in Gofer relies on that: runs only move forward when they hear their events, and after a
/// restart they're recovered from the saved ones. So an event that can't be saved is retried until it can be, instead
/// of being dropped, and the events behind it wait their turn.
#[derive(Debug, Clone)]
pub struct EventBus {
    storage: storage::Db,
    broadcast_channel: broadcast::Sender<Event>,

    /// Locked while an event gets its id and goes into the queue, so events are always saved and sent in id order.
    /// Listeners use the ids to know where they are, so one that came late would look like it was already handled.
    queue: Arc<Mutex<mpsc::UnboundedSender<Event>>>,
}

impl EventBus {
    /// `storage` has to be the events database.
    pub fn new(storage: storage::Db, retention: u64, prune_interval: u64) -> Self {
        let (broadcast_channel, _) = broadcast::channel(100);
        let (queue, queued_events) = mpsc::unbounded_channel();

        tokio::spawn(save_and_send_events(
            storage.clone(),
            queued_events,
            broadcast_channel.clone(),
        ));

        let event_bus = Self {
            storage: storage.clone(),
            broadcast_channel,
            queue: Arc::new(Mutex::new(queue)),
        };

        tokio::spawn(async move {
            loop {
                match prune_events(&storage, retention).await {
                    Ok(_) => (),
                    Err(e) => {
                        error!(error = %e, "encountered an error during attempt to prune old events")
                    }
                };

                tokio::time::sleep(Duration::from_secs(prune_interval)).await;
            }
        });

        event_bus
    }

    /// Listens for events published from now on.
    pub fn subscribe_live(&self) -> EventListener {
        EventListener {
            storage: self.storage.clone(),
            channel: self.broadcast_channel.subscribe(),
            position: position_now(),
            catching_up: false,
            backlog: VecDeque::new(),
        }
    }

    /// Listens for every event after the given position, which is an event's id or something from [`position_now`]. It
    /// starts with the ones that already happened, then continues with new ones as they're published.
    pub fn subscribe_after(&self, position: &str) -> EventListener {
        EventListener {
            storage: self.storage.clone(),
            channel: self.broadcast_channel.subscribe(),
            position: position.to_string(),
            catching_up: true,
            backlog: VecDeque::new(),
        }
    }

    /// Emits a new event. It returns right away; the event is saved and sent to listeners in the background.
    ///
    /// Events live in a different database than what they're about, so publish them only after that's committed.
    pub fn publish(&self, kind: Kind) -> Event {
        let queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);

        let event = Event::new(kind);
        if queue.send(event.clone()).is_err() {
            error!(id = event.id, kind = %event.kind, "Could not publish event; nothing is saving events anymore");
        }

        event
    }
}

/// Saves each queued event and then sends it to listeners, until every [`EventBus`] is gone.
async fn save_and_send_events(
    storage: storage::Db,
    mut queued_events: mpsc::UnboundedReceiver<Event>,
    broadcast_channel: broadcast::Sender<Event>,
) {
    while let Some(event) = queued_events.recv().await {
        let stored: storage::events::Event = match event.clone().try_into() {
            Ok(stored) => stored,
            // Trying again wouldn't help here, and would hold up every event behind it.
            Err(err) => {
                error!(error = %err, kind = %event.kind, "Could not publish event; Serialization error;");
                continue;
            }
        };

        save_event(&storage, &stored).await;

        trace!(id = event.id, kind = %event.kind, emitted = event.emitted, "new event");

        // This only fails when nobody is listening, which is fine.
        _ = broadcast_channel.send(event);
    }
}

/// Saves an event, however many tries it takes. Failing here means something like a full disk, which nothing else in
/// Gofer gets past either, and once it's fixed runs carry on from where they were.
async fn save_event(storage: &storage::Db, event: &storage::events::Event) {
    let mut delay = Duration::from_millis(100);

    loop {
        let result = match storage.write_conn().await {
            Ok(mut conn) => storage::events::insert(&mut conn, event).await,
            Err(err) => Err(err),
        };

        match result {
            // It already exists if an earlier try was saved but still came back with an error.
            Ok(()) | Err(storage::StorageError::Exists) => return,
            Err(err) => {
                error!(error = %err, id = event.id, retry_in = ?delay,
                    "Could not save event; runs can't make progress until it's saved");
            }
        }

        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(10));
    }
}

/// How many events pruning deletes before handing the write connection back.
const PRUNE_BATCH_SIZE: i64 = 1000;

/// Deletes events older than the retention period. Publishing needs the same write connection, so this works in batches
/// and gives the connection back between them instead of holding it for the whole prune.
async fn prune_events(storage: &storage::Db, retention: u64) -> Result<(), storage::StorageError> {
    let cutoff = epoch_milli().saturating_sub(retention.saturating_mul(1000));
    let cutoff_id = earliest_event_id_at(cutoff);
    let mut total_pruned = 0;

    loop {
        let mut conn = storage.write_conn().await?;
        let pruned =
            storage::events::delete_before(&mut conn, &cutoff_id, PRUNE_BATCH_SIZE).await?;
        drop(conn);

        total_pruned += pruned;

        if pruned < PRUNE_BATCH_SIZE as u64 {
            break;
        }
    }

    if total_pruned > 0 {
        info!(retention, total_pruned, "pruned old events");
    }

    Ok(())
}

/// The lowest event id that can be created at the given epoch millisecond. Event ids are UUIDv7, which begin with the
/// millisecond they were created in, so every event created before then has an id that sorts lower than this one.
fn earliest_event_id_at(millis: u64) -> String {
    uuid::Builder::from_unix_timestamp_millis(millis, &[0; 10])
        .into_uuid()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TestHarness;

    #[test]
    fn earliest_event_id_sorts_between_neighboring_milliseconds() {
        let cutoff = 1_795_000_000_000;
        let cutoff_id = earliest_event_id_at(cutoff);

        let just_before = uuid::Builder::from_unix_timestamp_millis(cutoff - 1, &[0xff; 10])
            .into_uuid()
            .to_string();
        let at_cutoff = uuid::Builder::from_unix_timestamp_millis(cutoff, &[0x01; 10])
            .into_uuid()
            .to_string();

        assert!(just_before < cutoff_id);
        assert!(cutoff_id < at_cutoff);
    }

    #[test]
    fn new_event_ids_sort_after_an_earlier_cutoff() {
        let cutoff_id = earliest_event_id_at(epoch_milli() - 1);
        let event = Event::new(Kind::Any);

        assert!(cutoff_id < event.id);
    }

    const DAY_SECONDS: u64 = 24 * 60 * 60;

    async fn setup() -> (TestHarness, EventBus) {
        let harness = TestHarness::new_events().await;
        let event_bus = EventBus::new(harness.db.clone(), DAY_SECONDS, DAY_SECONDS);

        (harness, event_bus)
    }

    fn publish(event_bus: &EventBus, amount: usize) -> Vec<String> {
        (0..amount)
            .map(|i| {
                event_bus
                    .publish(Kind::CreatedNamespace {
                        namespace_id: i.to_string(),
                    })
                    .id
            })
            .collect()
    }

    /// Reads as many events as were expected and then makes sure there are no more.
    async fn assert_receives(listener: &mut EventListener, expected: &[String]) {
        let mut received = vec![];
        for _ in expected {
            let event = tokio::time::timeout(Duration::from_secs(20), listener.next())
                .await
                .expect("Should not have to wait for an event that was published")
                .unwrap();
            received.push(event.id);
        }
        assert_eq!(received, expected);

        let extra = tokio::time::timeout(Duration::from_millis(50), listener.next()).await;
        assert!(extra.is_err(), "Got an event twice: {extra:?}");
    }

    #[tokio::test]
    async fn listeners_that_fall_behind_miss_nothing() {
        let (_harness, event_bus) = setup().await;
        let mut slow = event_bus.subscribe_live();
        let mut fast = event_bus.subscribe_live();

        // Far more than the channel holds. Once `fast` has them all, `slow` has lost most of them.
        let published = publish(&event_bus, 350);
        assert_receives(&mut fast, &published).await;
        assert_receives(&mut slow, &published).await;

        // It's back on the channel now, and still hears about new ones.
        let published = publish(&event_bus, 3);
        assert_receives(&mut slow, &published).await;
    }

    #[tokio::test]
    async fn listeners_can_start_in_the_past() {
        let (_harness, event_bus) = setup().await;
        let mut live = event_bus.subscribe_live();

        // More than one batch, so it has to keep its place between them.
        let mut published = publish(&event_bus, 120);
        assert_receives(&mut live, &published).await;

        let mut from_the_tenth = event_bus.subscribe_after(&published[9]);
        published.extend(publish(&event_bus, 5));
        assert_receives(&mut from_the_tenth, &published[10..]).await;

        let mut from_now = event_bus.subscribe_after(&position_now());
        let published = publish(&event_bus, 2);
        assert_receives(&mut from_now, &published).await;
    }

    #[tokio::test]
    async fn unreadable_events_are_skipped() {
        let (harness, event_bus) = setup().await;

        let unreadable = storage::events::Event {
            id: position_now(),
            kind: r#"{"no_longer_a_kind":{}}"#.into(),
            details: String::new(),
            emitted: "0".into(),
        };
        let mut conn = harness.write_conn().await.unwrap();
        storage::events::insert(&mut conn, &unreadable)
            .await
            .unwrap();
        drop(conn);

        let published = publish(&event_bus, 1);
        assert_receives(&mut event_bus.subscribe_after(""), &published).await;
    }

    #[tokio::test]
    async fn events_that_cannot_be_saved_are_retried() {
        let (harness, event_bus) = setup().await;
        let mut listener = event_bus.subscribe_live();

        let mut conn = harness.write_conn().await.unwrap();
        sqlx::query("ALTER TABLE events RENAME TO broken;")
            .execute(&mut *conn)
            .await
            .unwrap();
        drop(conn);

        let published = publish(&event_bus, 3);
        let early = tokio::time::timeout(Duration::from_millis(300), listener.next()).await;
        assert!(
            early.is_err(),
            "Events shouldn't be sent before they're saved"
        );

        let mut conn = harness.write_conn().await.unwrap();
        sqlx::query("ALTER TABLE broken RENAME TO events;")
            .execute(&mut *conn)
            .await
            .unwrap();
        drop(conn);

        assert_receives(&mut listener, &published).await;

        let mut conn = harness.read_conn().await.unwrap();
        let saved = storage::events::list(&mut conn, 0, 10, false)
            .await
            .unwrap();
        assert_eq!(saved.len(), 3);
    }
}
