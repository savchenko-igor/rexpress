use std::{
    collections::VecDeque,
    mem,
    panic::{self, AssertUnwindSafe},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread,
};

use mio::Token;

use super::Shared;
use crate::http::{Request, Response};

pub(super) struct Job {
    pub worker: usize,
    pub token: Token,
    pub request: Request,
}

pub(super) struct Done {
    pub token: Token,
    pub response: Response,
}

pub(super) struct HandlerPool {
    queue: Mutex<Queue>,
    job_ready: Condvar,
    done: Vec<Mutex<Vec<Done>>>,
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    idle: usize,
    closed: bool,
}

impl HandlerPool {
    pub fn start(threads: usize, shared: Arc<Shared>) -> Arc<Self> {
        let pool = Arc::new(Self {
            queue: Mutex::default(),
            job_ready: Condvar::new(),
            done: shared.delivery.wakers.iter().map(|_| Mutex::default()).collect(),
        });
        for i in 0..threads {
            let (pool, shared) = (Arc::clone(&pool), Arc::clone(&shared));
            thread::Builder::new()
                .name(format!("handler-{i}"))
                .spawn(move || pool.serve(&shared))
                .expect("cannot spawn a handler thread");
        }
        pool
    }

    pub fn submit(&self, job: Job) {
        let mut queue = self.queue();
        queue.jobs.push_back(job);
        let wake = queue.idle > 0;
        drop(queue);
        if wake {
            self.job_ready.notify_one();
        }
    }

    pub fn take_done(&self, worker: usize) -> Vec<Done> {
        mem::take(&mut *self.done[worker].lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn close(&self) {
        let mut queue = self.queue();
        queue.closed = true;
        queue.jobs.clear();
        drop(queue);
        self.job_ready.notify_all();
    }

    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn next_job(&self) -> Option<Job> {
        let mut queue = self.queue();
        loop {
            if queue.closed {
                return None;
            }
            if let Some(job) = queue.jobs.pop_front() {
                return Some(job);
            }
            queue.idle += 1;
            queue = self.job_ready.wait(queue).unwrap_or_else(PoisonError::into_inner);
            queue.idle -= 1;
        }
    }

    fn serve(&self, shared: &Shared) {
        while let Some(Job { worker, token, request }) = self.next_job() {
            let response =
                panic::catch_unwind(AssertUnwindSafe(|| shared.dispatch(worker, request))).unwrap_or_else(|_| {
                    eprintln!("[w{worker}] a request panicked outside its handler -> 500");
                    Response::with_json(500, r#"{"error":"internal server error"}"#)
                });

            let mut done = self.done[worker].lock().unwrap_or_else(PoisonError::into_inner);
            let wake = done.is_empty();
            done.push(Done { token, response });
            drop(done);
            if wake {
                let _ = shared.delivery.wakers[worker].wake();
            }
        }
    }
}
