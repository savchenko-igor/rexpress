#![cfg(feature = "serde")]

use std::collections::{BTreeMap, HashMap};

use rexpress::{HttpServer, json, testing::TestClient};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Todo {
    id: u64,
    title: String,
    done: bool,
}

#[derive(Deserialize)]
struct NewTodo {
    title: String,
}

#[derive(Deserialize, Serialize, Debug, PartialEq)]
struct Filter {
    done: Option<bool>,
    page: Option<u32>,
}

fn server() -> HttpServer {
    HttpServer::new("127.0.0.1:0")
}

#[test]
fn res_json_sends_any_serialize_value() {
    let mut server = server();
    server.get("/todo", |_req, res| res.json(&Todo { id: 1, title: "Buy \"milk\"".into(), done: false }));
    server.get("/list", |_req, res| res.json(&[1, 2, 3]));
    server.get("/map", |_req, res| res.json(&BTreeMap::from([("b", 2), ("a", 1)])));
    server.get("/value", |_req, res| res.json(&json::parse(r#"{"n":2,"x":[true,null]}"#).unwrap()));
    server.get("/text", |_req, res| res.json_text(r#"{"ok":true}"#));
    let client = TestClient::new(server);

    let todo = client.get("/todo").send();
    todo.expect_status(200).expect_header("content-type", "application/json");
    assert_eq!(todo.text(), r#"{"id":1,"title":"Buy \"milk\"","done":false}"#);
    assert_eq!(client.get("/list").send().text(), "[1,2,3]");
    assert_eq!(client.get("/map").send().text(), r#"{"a":1,"b":2}"#);
    assert_eq!(client.get("/value").send().text(), r#"{"n":2,"x":[true,null]}"#);
    assert_eq!(client.get("/text").send().text(), r#"{"ok":true}"#);
}

#[test]
fn a_value_that_is_not_json_gives_500() {
    let mut server = server();
    server.get("/bad", |_req, res| res.json(&HashMap::from([((1, 2), 3)])));
    server.on_error(|err, _req, res| res.status(err.status()).text(err.to_string()));
    let res = TestClient::new(server).get("/bad").send();
    res.expect_status(500);
    assert_eq!(res.text(), "panicked: res.json: the value is not JSON: key must be a string");
}

#[test]
fn req_json_reads_the_body_into_a_struct() {
    let mut server = server();
    server.post("/todos", |req, res| {
        let new: NewTodo = req.json()?;
        res.status(201).json(&Todo { id: 7, title: new.title, done: false });
        Ok(())
    });
    let client = TestClient::new(server);

    let created = client.post("/todos").json_text(r#"{"title":"Buy milk"}"#).send();
    created.expect_status(201);
    assert_eq!(created.json_as::<Todo>(), Todo { id: 7, title: "Buy milk".into(), done: false });

    let typed = client.post("/todos").header("Content-Type", "application/json; charset=utf-8");
    typed.json_text(r#"{"title":"x"}"#).send().expect_status(201);
    let patch_type = client.post("/todos").header("Content-Type", "application/merge-patch+json");
    patch_type.json_text(r#"{"title":"x"}"#).send().expect_status(201);
}

#[test]
fn a_bad_body_gives_400_and_a_body_of_another_type_gives_415() {
    let mut server = server();
    server.post("/todos", |req, res| {
        let new: NewTodo = req.json()?;
        res.text(new.title);
        Ok(())
    });
    let client = TestClient::new(server);

    for (body, error) in [
        ("not json", "invalid JSON body: expected ident at line 1 column 2"),
        ("", "invalid JSON body: EOF while parsing a value at line 1 column 0"),
        (r#"{"title":5}"#, "invalid JSON body: invalid type: integer `5`, expected a string at line 1 column 10"),
        ("{}", "invalid JSON body: missing field `title` at line 1 column 2"),
    ] {
        let res = client.post("/todos").json_text(body).send();
        res.expect_status(400);
        assert_eq!(res.json().get("error").and_then(|v| v.as_str()), Some(error), "{body:?}");
    }

    let form = client.post("/todos").form([("title", "x")]).send();
    form.expect_status(415);
    assert_eq!(form.text(), r#"{"error":"expected a JSON body with Content-Type: application/json"}"#);
    client.post("/todos").body(r#"{"title":"x"}"#).send().expect_status(415);
}

#[test]
fn query_as_reads_the_query_string_into_a_struct() {
    let mut server = server();
    server.get("/todos", |req, res| {
        let filter: Filter = req.query_as()?;
        res.json(&filter);
        Ok(())
    });
    let client = TestClient::new(server);

    assert_eq!(client.get("/todos?done=true&page=2").send().json_as::<Filter>(), Filter {
        done: Some(true),
        page: Some(2)
    });
    assert_eq!(client.get("/todos").send().json_as::<Filter>(), Filter { done: None, page: None });

    let bad = client.get("/todos?page=two").send();
    bad.expect_status(400);
    assert_eq!(bad.json().get("error").and_then(|v| v.as_str()), Some("invalid query string: invalid digit found in string"));
}

#[test]
fn the_test_client_sends_and_reads_structs() {
    let mut server = server();
    server.post("/echo", |req, res| {
        let todo: Todo = req.json()?;
        res.json(&todo);
        Ok(())
    });
    let client = TestClient::new(server);

    let todo = Todo { id: 3, title: "Ж and \"quotes\"".into(), done: true };
    let res = client.post("/echo").json(&todo).send();
    res.expect_status(200);
    assert_eq!(res.json_as::<Todo>(), todo);
}

#[test]
#[should_panic(expected = "GET /todo: the body does not fit the type (missing field `done`")]
fn json_as_explains_a_body_that_does_not_fit() {
    let mut server = server();
    server.get("/todo", |_req, res| res.json_text(r#"{"id":1,"title":"x"}"#));
    TestClient::new(server).get("/todo").send().json_as::<Todo>();
}
