use std::hash::Hash;
use std::{future::Future, sync::Arc};

use hashbrown::{Equivalent, HashMap, hash_map::EntryRef};
use parking_lot::Mutex;
use tokio::sync::broadcast;

type InFlightMap<K, V> = HashMap<K, broadcast::Sender<V>>;

/// Coordinates in-flight execution of asynchronous operations, ensuring that
/// concurrent requests for the same key share a single execution.
///
/// If the "leading" execution gets cancelled, one of the followers is
/// guaranteed to take over and continue the operation.
pub struct SingleFlight<K, V> {
    in_flight: Arc<Mutex<InFlightMap<K, V>>>,
}

impl<K, V> Default for SingleFlight<K, V> {
    fn default() -> Self {
        Self {
            in_flight: Arc::default(),
        }
    }
}

impl<K, V> SingleFlight<K, V>
where
    K: Eq + Hash + Clone + Send + 'static,
    V: Clone + Send + 'static,
{
    pub async fn execute<Q, Fut>(&self, key: &Q, operation: impl FnOnce() -> Fut) -> V
    where
        Q: ?Sized + Hash + Equivalent<K> + ToOwned<Owned = K>,
        Fut: Future<Output = V> + Send + 'static,
    {
        let mut operation = Some(operation);
        loop {
            let mut rx = {
                let mut map = self.in_flight.lock();
                match map.entry_ref(key) {
                    EntryRef::Occupied(entry) => entry.get().subscribe(),
                    EntryRef::Vacant(entry) => {
                        let (tx, rx) = broadcast::channel(1);
                        entry.insert(tx.clone());

                        let key_owned = key.to_owned();
                        let in_flight_map = self.in_flight.clone();

                        let operation = operation
                            .take()
                            .expect("Snix bug: closure must not be executed more than once");
                        let op_future = operation();

                        tokio::spawn(async move {
                            let _guard = InFlightGuard {
                                in_flight_map,
                                key: key_owned,
                            };
                            tokio::select! {
                                _ = tx.closed() => {
                                    // No one is waiting anymore
                                }
                                res = op_future => {
                                    let _ = tx.send(res);
                            }
                                    }
                        });

                        rx
                    }
                }
            };

            match rx.recv().await {
                Ok(val) => return val,
                Err(_) => {
                    // Followers retry if they entered before singleflight got removed by a cancelling leader.
                    if operation.is_some() {
                        continue;
                    }
                    panic!("Snix bug: operation did not produce a result");
                }
            }
        }
    }

    /// Returns the number of followers currently waiting on the in-flight operation for `key`.
    #[cfg(test)]
    pub fn follower_count<Q>(&self, key: &Q) -> usize
    where
        Q: ?Sized + Hash + Equivalent<K>,
    {
        self.in_flight
            .lock()
            .get(key)
            .map(|tx| tx.receiver_count().saturating_sub(1))
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub(crate) fn in_flight_len(&self) -> usize {
        self.in_flight.lock().len()
    }
}

/// RAII guard that unregisters an in-flight execution upon cancellation.
struct InFlightGuard<K: Eq + Hash, V: Clone> {
    in_flight_map: Arc<Mutex<InFlightMap<K, V>>>,
    key: K,
}

impl<K: Eq + Hash, V: Clone> Drop for InFlightGuard<K, V> {
    fn drop(&mut self) {
        self.in_flight_map.lock().remove(&self.key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::sync::Notify;

    #[tokio::test]
    async fn test_in_flight_cancellation_takeover() {
        let single_flight: Arc<SingleFlight<String, u32>> = Arc::new(SingleFlight::default());

        let leader_started = Arc::new(Notify::new());
        let leader_started_clone = leader_started.clone();

        let release_leader = Arc::new(Notify::new());
        let release_leader_clone = release_leader.clone();

        let sf1 = single_flight.clone();
        let leader_handle = tokio::spawn(async move {
            sf1.execute("key", || async move {
                leader_started_clone.notify_one();

                release_leader_clone.notified().await;
                42
            })
            .await
        });

        // Wait until leader has started
        leader_started.notified().await;
        assert_eq!(single_flight.in_flight_len(), 1);

        // Spawn a concurrent follower waiting for the same key
        let sf2 = single_flight.clone();
        let follower_handle =
            tokio::spawn(async move { sf2.clone().execute("key", || async { 999 }).await });

        // Cancel the leader task
        leader_handle.abort();
        let _ = leader_handle.await;

        release_leader.notify_one();

        // Verify the follower takes over and succeeds with cancelled leader's result
        let follower_res = follower_handle.await.unwrap();
        assert_eq!(follower_res, 42);

        // Verify guard cleaned up the map after follower completed
        assert_eq!(single_flight.in_flight_len(), 0);

        // Verify key can now be executed cleanly without being stuck or deadlocking
        let res = single_flight.execute("key", || async { 100 }).await;
        assert_eq!(res, 100);
    }

    #[tokio::test]
    async fn test_concurrent_deduplication_with_preexisting_leader() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let single_flight: Arc<SingleFlight<String, u32>> = Arc::new(SingleFlight::default());
        let execution_count = Arc::new(AtomicUsize::new(0));

        let leader_started = Arc::new(Notify::new());
        let release_leader = Arc::new(Notify::new());

        let mut handles = Vec::new();

        // Spawn leader task
        {
            let sf = single_flight.clone();
            let count = execution_count.clone();
            let leader_started = leader_started.clone();
            let release_leader = release_leader.clone();
            handles.push(tokio::spawn(async move {
                sf.execute("shared_key", || async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    leader_started.notify_one();
                    release_leader.notified().await;
                    42
                })
                .await
            }));
        }

        // Wait until leader has started
        leader_started.notified().await;
        assert_eq!(single_flight.in_flight_len(), 1);

        // Spawn followers
        for _ in 0..9 {
            let sf = single_flight.clone();
            let count = execution_count.clone();
            handles.push(tokio::spawn(async move {
                sf.execute("shared_key", || async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    999
                })
                .await
            }));
        }

        // Wait until all 9 followers have joined the in-flight operation
        while single_flight.follower_count("shared_key") < 9 {
            tokio::task::yield_now().await;
        }

        // Release the leader to complete and broadcast to followers
        release_leader.notify_one();

        for handle in handles {
            let res = handle.await.unwrap();
            assert_eq!(res, 42);
        }

        // Must have only executed once across all 10 concurrent requests
        assert_eq!(execution_count.load(Ordering::SeqCst), 1);
        assert_eq!(single_flight.in_flight_len(), 0);
    }

    #[tokio::test]
    async fn test_concurrent_deduplication_all_competing_for_leadership() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let single_flight: Arc<SingleFlight<String, u32>> = Arc::new(SingleFlight::default());
        let execution_count = Arc::new(AtomicUsize::new(0));

        let leader_started = Arc::new(Notify::new());
        let release_leader = Arc::new(Notify::new());

        let mut handles = Vec::new();
        // Spawn followers
        for _ in 0..10 {
            let sf = single_flight.clone();
            let count = execution_count.clone();
            let leader_started = leader_started.clone();
            let release_leader = release_leader.clone();
            handles.push(tokio::spawn(async move {
                sf.execute("shared_key", || async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    leader_started.notify_one();
                    release_leader.notified().await;
                    42
                })
                .await
            }));
        }

        // Wait until leader has started
        leader_started.notified().await;
        assert_eq!(single_flight.in_flight_len(), 1);

        // Wait until all 9 followers have joined the in-flight operation
        while single_flight.follower_count("shared_key") < 9 {
            tokio::task::yield_now().await;
        }

        // Release the leader to complete and broadcast to followers
        release_leader.notify_one();

        for handle in handles {
            let res = handle.await.unwrap();
            assert_eq!(res, 42);
        }

        // Must have only executed once across all 10 concurrent requests
        assert_eq!(execution_count.load(Ordering::SeqCst), 1);
        assert_eq!(single_flight.in_flight_len(), 0);
    }
}
