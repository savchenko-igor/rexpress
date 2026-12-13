use rexpress::testing::TestClient;
use todo_api::{NewTodo, Todo, TodoChanges, app};

fn create(client: &TestClient, title: &str) -> Todo {
    let res = client.post("/todos").json(&NewTodo { title: title.into() }).send();
    res.expect_status(201);
    res.json_as()
}

#[test]
fn a_todo_is_created_read_changed_and_deleted() {
    let client = TestClient::new(app());

    let res = client.post("/todos").json(&NewTodo { title: "  Buy milk ".into() }).send();
    res.expect_status(201).expect_header("location", "/todos/1");
    assert_eq!(res.json_as::<Todo>(), Todo { id: 1, title: "Buy milk".into(), done: false });

    let done = client.patch("/todos/1").json(&TodoChanges { done: Some(true), ..Default::default() }).send();
    done.expect_status(200);
    assert_eq!(done.json_as::<Todo>(), Todo { id: 1, title: "Buy milk".into(), done: true });
    assert!(client.get("/todos/1").send().json_as::<Todo>().done);

    let res = client.delete("/todos/1").send();
    res.expect_status(204);
    assert!(res.body().is_empty());
    client.get("/todos/1").send().expect_status(404);
}

#[test]
fn the_list_can_be_filtered_by_done() {
    let client = TestClient::new(app());
    for title in ["a", "b", "c"] {
        create(&client, title);
    }
    client.patch("/todos/2").json_text(r#"{"done":true}"#).send().expect_status(200);

    let titles = |query: &str| -> Vec<String> {
        let res = client.get(&format!("/todos{query}")).send();
        res.expect_status(200).expect_header("content-type", "application/json");
        res.json_as::<Vec<Todo>>().into_iter().map(|todo| todo.title).collect()
    };
    assert_eq!(titles(""), ["a", "b", "c"]);
    assert_eq!(titles("?done=true"), ["b"]);
    assert_eq!(titles("?done=false"), ["a", "c"]);

    let bad = client.get("/todos?done=maybe").send();
    bad.expect_status(400);
    assert_eq!(bad.text(), r#"{"error":"invalid query string: provided string was not `true` or `false`"}"#);
}

#[test]
fn bad_input_gets_400_415_or_422() {
    let client = TestClient::new(app());
    create(&client, "a");

    let not_json = client.post("/todos").json_text("{title:").send();
    not_json.expect_status(400);
    assert_eq!(not_json.text(), r#"{"error":"invalid JSON body: key must be a string at line 1 column 2"}"#);

    let wrong_type = client.patch("/todos/1").json_text(r#"{"done":"yes"}"#).send();
    wrong_type.expect_status(400);
    assert_eq!(
        wrong_type.text(),
        r#"{"error":"invalid JSON body: invalid type: string \"yes\", expected a boolean at line 1 column 13"}"#
    );

    client.post("/todos").form([("title", "a")]).send().expect_status(415);

    let empty = client.post("/todos").json(&NewTodo { title: "  ".into() }).send();
    empty.expect_status(422);
    assert_eq!(empty.text(), r#"{"error":"the title is empty"}"#);
    let emptied = client.patch("/todos/1").json(&TodoChanges { title: Some(String::new()), done: Some(true) }).send();
    emptied.expect_status(422);
    assert!(!client.get("/todos/1").send().json_as::<Todo>().done, "a failed change changes nothing");
}

#[test]
fn a_missing_todo_is_404_and_a_missing_method_is_405() {
    let client = TestClient::new(app());

    for res in [client.get("/todos/7").send(), client.delete("/todos/7").send(), client.get("/todos/abc").send()] {
        res.expect_status(404);
    }
    assert_eq!(client.patch("/todos/7").json_text("{}").send().text(), r#"{"error":"no todo 7"}"#);

    client.put("/todos/1").send().expect_status(405).expect_header("allow", "DELETE, GET, HEAD, OPTIONS, PATCH");
    client.delete("/todos").send().expect_status(405).expect_header("allow", "GET, HEAD, OPTIONS, POST");
}

#[test]
fn a_page_from_the_frontend_dev_server_may_call_the_api() {
    let client = TestClient::new(app());
    let frontend = "http://localhost:5173";
    client.get("/todos").header("Origin", frontend).send().expect_header("access-control-allow-origin", frontend);
    client
        .options("/todos")
        .header("Origin", frontend)
        .header("Access-Control-Request-Method", "POST")
        .header("Access-Control-Request-Headers", "content-type")
        .send()
        .expect_status(204)
        .expect_header("access-control-allow-origin", frontend)
        .expect_header("access-control-allow-headers", "content-type")
        .expect_header("access-control-max-age", "600");

    let created = client.post("/todos").header("Origin", frontend).json(&NewTodo { title: "Buy milk".into() }).send();
    created
        .expect_status(201)
        .expect_header("location", "/todos/1")
        .expect_header("access-control-expose-headers", "Location");

    let other = client.get("/todos").header("Origin", "https://evil.example").send();
    assert_eq!(other.header("access-control-allow-origin"), None);
}
