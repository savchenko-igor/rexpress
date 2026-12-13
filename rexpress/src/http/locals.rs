use std::{
    any::{Any, TypeId, type_name},
    collections::HashMap,
    fmt,
    sync::Arc,
};

#[derive(Default)]
pub struct Locals(Vec<Local>);

struct Local {
    name: String,
    type_name: &'static str,
    value: Box<dyn Any + Send + Sync>,
}

impl Local {
    fn new<T: Any + Send + Sync>(name: String, value: T) -> Self {
        Self { name, type_name: type_name::<T>(), value: Box::new(value) }
    }

    fn mismatch<T>(&self) -> ! {
        panic!("req.locals: {:?} holds a value of type {}, not {}", self.name, self.type_name, type_name::<T>())
    }
}

impl Locals {
    pub fn insert<T: Any + Send + Sync>(&mut self, name: impl Into<String>, value: T) {
        let name = name.into();
        let local = match (&value as &dyn Any).downcast_ref::<&'static str>() {
            Some(text) => Local::new(name, (*text).to_owned()),
            None => Local::new(name, value),
        };
        match self.0.iter_mut().find(|existing| existing.name == local.name) {
            Some(existing) => *existing = local,
            None => self.0.push(local),
        }
    }

    pub fn get<T: Any>(&self, name: &str) -> Option<&T> {
        let local = self.0.iter().find(|local| local.name == name)?;
        Some(local.value.downcast_ref().unwrap_or_else(|| local.mismatch::<T>()))
    }

    pub fn get_mut<T: Any>(&mut self, name: &str) -> Option<&mut T> {
        let local = self.0.iter_mut().find(|local| local.name == name)?;
        if !local.value.is::<T>() {
            local.mismatch::<T>();
        }
        local.value.downcast_mut()
    }
}

impl fmt::Debug for Locals {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        struct TypeName(&'static str);
        impl fmt::Debug for TypeName {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.0)
            }
        }
        f.debug_map().entries(self.0.iter().map(|local| (&local.name, TypeName(local.type_name)))).finish()
    }
}

#[derive(Default)]
pub(crate) struct AppState(HashMap<TypeId, Arc<dyn Any + Send + Sync>>);

impl AppState {
    pub fn insert<T: Any + Send + Sync>(&mut self, value: T) {
        self.0.insert(TypeId::of::<T>(), Arc::new(value));
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn expect<T: Any + Send + Sync>(state: Option<&Self>, caller: &str) -> Arc<T> {
        let value = state.and_then(|state| state.0.get(&TypeId::of::<T>())).map(Arc::clone);
        value.and_then(|value| value.downcast().ok()).unwrap_or_else(|| {
            panic!("{caller}: the app has no state of type {}; add it with server.set_state(value)", type_name::<T>())
        })
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{self, AssertUnwindSafe};

    use super::*;

    #[derive(Debug, PartialEq)]
    struct User {
        login: String,
    }

    #[test]
    fn values_of_any_type_are_kept_by_name() {
        let mut locals = Locals::default();
        locals.insert("user", User { login: "alice".to_owned() });
        locals.insert("login", "alice".to_owned());
        locals.insert("role", "admin");
        locals.insert("visits", 3_u64);

        assert_eq!(locals.get::<User>("user"), Some(&User { login: "alice".to_owned() }));
        assert_eq!(locals.get::<String>("login").map(String::as_str), Some("alice"));
        assert_eq!(locals.get::<String>("role").map(String::as_str), Some("admin"), "a literal is a String");
        assert_eq!(locals.get::<u64>("visits"), Some(&3));
        assert_eq!(locals.get::<String>("missing"), None);

        *locals.get_mut::<u64>("visits").unwrap() += 1;
        assert_eq!(locals.get::<u64>("visits"), Some(&4));
        locals.insert("visits", "many");
        assert_eq!(locals.get::<String>("visits").map(String::as_str), Some("many"), "a name holds one value");

        let debug = format!("{locals:?}");
        let expected = r#"{"user": rexpress::http::locals::tests::User, "login": alloc::string::String"#;
        assert!(debug.starts_with(expected), "{debug}");
    }

    #[test]
    fn a_value_asked_for_with_another_type_panics_with_both_types() {
        let mut locals = Locals::default();
        locals.insert("visits", 3_u64);
        let caught = panic::catch_unwind(AssertUnwindSafe(|| locals.get::<String>("visits").cloned())).unwrap_err();
        let message = r#"req.locals: "visits" holds a value of type u64, not alloc::string::String"#;
        assert_eq!(caught.downcast_ref::<String>().unwrap(), message);
        assert!(panic::catch_unwind(AssertUnwindSafe(|| locals.get_mut::<i32>("visits").is_some())).is_err());
    }

    #[test]
    fn the_state_has_one_value_of_each_type() {
        let mut state = AppState::default();
        assert!(state.is_empty());
        state.insert(User { login: "first".to_owned() });
        state.insert(User { login: "second".to_owned() });
        state.insert(7_u32);
        assert_eq!(AppState::expect::<User>(Some(&state), "req.state").login, "second");
        assert_eq!(*AppState::expect::<u32>(Some(&state), "req.state"), 7);

        let missing = AssertUnwindSafe(|| AppState::expect::<u64>(Some(&state), "req.state"));
        let caught = panic::catch_unwind(missing).unwrap_err();
        assert_eq!(
            caught.downcast_ref::<String>().unwrap(),
            "req.state: the app has no state of type u64; add it with server.set_state(value)"
        );
        assert!(panic::catch_unwind(|| AppState::expect::<u32>(None, "ws.state")).is_err());
    }
}
