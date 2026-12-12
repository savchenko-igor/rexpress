use std::{
    error::Error,
    fmt,
    sync::{Condvar, Mutex, PoisonError},
    thread,
    time::Duration,
};

use serde::{Deserialize, Serialize};

const USERS: [(u32, &str); 3] = [(1, "alice"), (2, "bob"), (3, "carol")];

const WAIT_FOR_CONNECTION: Duration = Duration::from_secs(30);

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct User {
    pub id: u32,
    pub name: String,
}

pub struct Db {
    free: Mutex<usize>,
    returned: Condvar,
    latency: Duration,
}

impl Db {
    pub fn new(connections: usize, latency: Duration) -> Self {
        Self { free: Mutex::new(connections), returned: Condvar::new(), latency }
    }

    pub fn get(&self) -> Result<Conn<'_>, DbError> {
        let free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut free, _) = self
            .returned
            .wait_timeout_while(free, WAIT_FOR_CONNECTION, |free| *free == 0)
            .unwrap_or_else(PoisonError::into_inner);
        if *free == 0 {
            return Err(DbError(format!("no free connection within {WAIT_FOR_CONNECTION:?}")));
        }
        *free -= 1;
        Ok(Conn { db: self })
    }
}

pub struct Conn<'a> {
    db: &'a Db,
}

impl Conn<'_> {
    pub fn find_user(&self, id: u32) -> Result<Option<User>, DbError> {
        thread::sleep(self.db.latency);
        Ok(USERS.iter().find(|(user_id, _)| *user_id == id).map(|&(id, name)| User { id, name: name.to_owned() }))
    }
}

impl Drop for Conn<'_> {
    fn drop(&mut self) {
        *self.db.free.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.db.returned.notify_one();
    }
}

#[derive(Debug)]
pub struct DbError(String);

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "database: {}", self.0)
    }
}

impl Error for DbError {}
