use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
};

use mio::Waker;

use crate::websocket::Message;

pub(crate) enum Outgoing {
    Broadcast { path: String, message: Message },
    Send { id: u64, message: Message },
    Close { id: u64 },
}

pub(crate) struct Delivery {
    pub(crate) outboxes: Vec<Mutex<Vec<Outgoing>>>,
    pub(crate) wakers: Vec<Waker>,
    registry: Mutex<HashMap<u64, usize>>,
}

impl Delivery {
    pub(crate) fn new(wakers: Vec<Waker>) -> Self {
        Self { outboxes: wakers.iter().map(|_| Mutex::default()).collect(), wakers, registry: Mutex::default() }
    }

    pub(crate) fn broadcast(&self, path: &str, message: &Message) {
        for (outbox, waker) in self.outboxes.iter().zip(&self.wakers) {
            lock(outbox).push(Outgoing::Broadcast { path: path.to_owned(), message: message.clone() });
            let _ = waker.wake();
        }
    }

    pub(crate) fn register(&self, id: u64, worker: usize) {
        lock(&self.registry).insert(id, worker);
    }

    pub(crate) fn unregister(&self, id: u64) {
        lock(&self.registry).remove(&id);
    }

    pub(crate) fn unregister_all(&self) {
        lock(&self.registry).clear();
    }

    fn deliver(&self, id: u64, outgoing: Outgoing) -> bool {
        let mut registry = lock(&self.registry);
        let worker = match outgoing {
            Outgoing::Close { .. } => registry.remove(&id),
            _ => registry.get(&id).copied(),
        };
        let Some((outbox, waker)) = worker.and_then(|w| self.outboxes.get(w).zip(self.wakers.get(w))) else {
            return false;
        };
        lock(outbox).push(outgoing);
        drop(registry);
        let _ = waker.wake();
        true
    }
}

#[derive(Clone)]
pub struct Sockets {
    delivery: Arc<OnceLock<Arc<Delivery>>>,
}

impl Sockets {
    pub(crate) fn new() -> Self {
        Self { delivery: Arc::default() }
    }

    pub(crate) fn start(&self, delivery: Arc<Delivery>) {
        let _ = self.delivery.set(delivery);
    }

    pub fn send(&self, id: u64, message: impl Into<Message>) -> bool {
        let message = message.into();
        self.delivery.get().is_some_and(|delivery| delivery.deliver(id, Outgoing::Send { id, message }))
    }

    pub fn close(&self, id: u64) -> bool {
        self.delivery.get().is_some_and(|delivery| delivery.deliver(id, Outgoing::Close { id }))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
