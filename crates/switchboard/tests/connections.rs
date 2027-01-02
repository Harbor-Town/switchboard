//! Connections: a module's token reads as the agents it is switched on for, and nothing more; an extension's tools are
//! called for an agent and nobody is told its key; a module shows a screen made of blocks.

use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use switchboard::testing::{Client, Org};

/// `me`, the org's admin, names a connection. Gives it signed in, and its id.
async fn connection(org: &Org, name: &str) -> (Client, String) {
    let x = org.me.post("/v1/connections", json!({"kind": "module", "name": name})).await.ok();
    assert!(x["token"]["token"].as_str().unwrap().starts_with("harbor_s_"));
    (Client::new(org.url(), x["token"]["token"].as_str().unwrap()), x["id"].as_str().unwrap().to_owned())
}

async fn switch(org: &Org, agent: &str, name: &str, body: Value) -> Value {
    org.me.post(&format!("/v1/agents/{agent}/connections/{name}"), body).await.ok()
}

/// The texts of the messages this caller can read.
async fn reads(c: &Client) -> Vec<String> {
    c.get("/v1/events?after=0&limit=1000").await.ok()["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "message")
        .map(|e| e["body"]["text"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn an_connection_reads_as_the_agents_it_is_on_for_and_no_others() {
    let org = Org::new().await;
    let (ada, bob) = (org.agent("ada").await, org.agent("bob").await);
    let (notes, id) = connection(&org, "notes").await;
    org.say(&ada, "to ada, before").await;
    org.say(&bob, "to bob").await;
    assert_eq!(reads(&notes).await, [] as [&str; 0], "on for nobody, it reads no conversation");

    let set = switch(&org, &ada, "notes", json!({"on": true, "settings": {"keep": 3}})).await;
    assert_eq!((&set["on"], &set["settings"]), (&json!(true), &json!({"keep": 3})));
    org.say(&ada, "to ada, after").await;
    assert_eq!(reads(&notes).await, ["to ada, before", "to ada, after"], "what ada may read, and not what bob may");

    let me = notes.get("/v1/me").await.ok();
    assert_eq!((&me["connection"], &me["name"], &me["agents"]), (&json!(id), &json!("notes"), &json!([ada])));
    let served = notes.get("/v1/connections/agents").await.ok();
    assert_eq!(served["agents"][0]["agent"], json!(ada));
    assert_eq!(served["agents"][0]["settings"], json!({"keep": 3}));

    // Off again, with nothing said of the settings: they stay, and it reads nothing.
    let off = switch(&org, &ada, "notes", json!({"on": false})).await;
    assert_eq!((&off["on"], &off["settings"]), (&json!(false), &json!({"keep": 3})));
    assert_eq!(reads(&notes).await, [] as [&str; 0]);
    assert_eq!(notes.get("/v1/connections/agents").await.ok()["agents"], json!([]));
}

#[tokio::test]
async fn a_module_is_told_who_its_agents_are_only_with_leave_and_their_owner_always() {
    let asked = Asked::default();
    let origin = module(json!(["instructions"]), asked.clone()).await;
    let org = switchboard::testing::TestServer::asking(&[&origin]).await.org("acme").await;
    let (ada, bob) = (org.agent("ada").await, org.agent("bob").await);
    let agent = format!("/v1/agents/{ada}");
    org.me.post(&agent, json!({"instructions": "Runs the stock room."})).await.ok();

    let new = json!({"kind": "module", "name": "told", "url": origin, "asks": ["instructions"]});
    let made = org.me.post("/v1/connections", new).await.ok();
    let told = Client::new(org.url(), made["token"]["token"].as_str().unwrap());
    let (untold, _) = connection(&org, "untold").await;
    switch(&org, &ada, "told", json!({"on": true})).await;
    switch(&org, &ada, "untold", json!({"on": true})).await;
    let served = async |c: &Client| c.get("/v1/connections/agents").await.ok()["agents"].clone();

    let agents = served(&told).await;
    assert_eq!(agents.as_array().unwrap().len(), 1, "only the agents it is on for, and not {bob}");
    assert_eq!(agents[0]["instructions"], "Runs the stock room.");
    assert_eq!(served(&untold).await[0].get("instructions"), None);

    // Changed, it is told the new ones the next time it asks.
    org.me.post(&agent, json!({"instructions": "Runs the shop."})).await.ok();
    assert_eq!(served(&told).await[0]["instructions"], "Runs the shop.");

    // Its owner reads them, and nobody else does: not another admin, not its runner here, not the module.
    let read = format!("{agent}/instructions");
    assert_eq!(org.me.get(&read).await.ok(), json!({"instructions": "Runs the shop."}));
    let (other, other_id) = org.person("cy").await;
    org.me.put(&format!("/v1/people/{other_id}/role"), json!({"role": "admin"})).await.ok();
    for who in [&other, &org.runner, &told] {
        who.get(&read).await.fails(403);
    }
    org.me.get(&format!("/v1/agents/{}/instructions", org.me_id)).await.fails(404);
}

#[tokio::test]
async fn an_connections_stream_carries_an_agent_from_when_it_is_switched_on() {
    let org = Org::new().await;
    let ada = org.agent("ada").await;
    let (notes, _) = connection(&org, "notes").await;
    let mut stream = notes.stream(None).await;
    switch(&org, &ada, "notes", json!({"on": true})).await;
    org.say(&ada, "hello ada").await;
    let said = loop {
        let e = stream.next().await;
        if e["kind"] == "message" {
            break e;
        }
    };
    assert_eq!(said["body"]["text"], "hello ada");
}

#[tokio::test]
async fn an_connection_posts_nothing_and_changes_nothing() {
    let org = Org::new().await;
    let ada = org.agent("ada").await;
    let (notes, id) = connection(&org, "notes").await;
    switch(&org, &ada, "notes", json!({"on": true})).await;
    let task = org.ask(&ada, "do this").await;
    assert_eq!(
        notes.post("/v1/messages", json!({"as": ada, "closes": task, "text": "done"})).await.fails(403),
        "a module reads, and posts nothing"
    );
    assert_eq!(
        notes.post(&format!("/v1/tasks/{task}/start"), json!({"as": ada})).await.fails(403),
        "a module reads, and posts nothing"
    );
    notes.get(&format!("/v1/agents/{ada}/startup")).await.fails(403);
    // A task of an agent it is on for is one it knows of. One of another agent's is not.
    assert_eq!(notes.get(&format!("/v1/tasks/{task}")).await.ok()["id"], json!(task));
    let bob = org.agent("bob").await;
    let bobs = org.ask(&bob, "and this").await;
    notes.get(&format!("/v1/tasks/{bobs}")).await.fails(404);
    notes.post("/v1/connections", json!({"kind": "module", "name": "more"})).await.fails(403);
    notes.post(&format!("/v1/connections/{id}/remove"), json!({})).await.fails(403);
    notes.post(&format!("/v1/agents/{ada}/connections/notes"), json!({"on": false})).await.fails(403);
    notes.post("/v1/agents", json!({"handle": "eve", "name": "eve", "runner": org.runner_id})).await.fails(403);
}

#[tokio::test]
async fn only_an_admin_names_one_and_only_an_owner_switches_it() {
    let org = Org::new().await;
    let ada = org.agent("ada").await;
    let (bob, bob_id) = org.person("bob").await;
    org.me.put(&format!("/v1/people/{bob_id}/role"), json!({"role": "member"})).await.ok();
    bob.post("/v1/connections", json!({"kind": "module", "name": "notes"})).await.fails(403);
    org.runner.post("/v1/connections", json!({"kind": "module", "name": "notes"})).await.fails(403);
    org.me.post("/v1/connections", json!({"kind": "module", "name": "Not A Name"})).await.fails(422);
    org.me.post("/v1/connections", json!({"kind": "module", "name": "harbor"})).await.fails(422);
    let (_, id) = connection(&org, "notes").await;
    assert!(
        org.me.post("/v1/connections", json!({"kind": "module", "name": "notes"})).await.fails(409).contains("already")
    );
    assert_eq!(bob.get("/v1/connections").await.ok()["connections"][0]["name"], "notes", "anyone sees what there is");

    bob.post(&format!("/v1/agents/{ada}/connections/notes"), json!({"on": true})).await.fails(403);
    bob.get(&format!("/v1/agents/{ada}/connections")).await.fails(403);
    org.me.post(&format!("/v1/agents/{ada}/connections/nothing"), json!({"on": true})).await.fails(404);
    org.me.post(&format!("/v1/agents/{ada}/connections/notes"), json!({"on": true, "settings": [1]})).await.fails(422);
    let nul = json!({"on": true, "settings": {"sep": "\u{0}"}});
    org.me.post(&format!("/v1/agents/{ada}/connections/notes"), nul).await.fails(422);
    // The most that is taken is kept, however the database writes it: many short keys grow most.
    let many: serde_json::Map<String, Value> = (0..3600).map(|i| (format!("{i:04}"), json!(1))).collect();
    assert!(json!(many).to_string().len() <= 32768);
    switch(&org, &ada, "notes", json!({"on": false, "settings": many})).await;
    let more: serde_json::Map<String, Value> = (0..4000).map(|i| (format!("{i:04}"), json!(1))).collect();
    org.me.post(&format!("/v1/agents/{ada}/connections/notes"), json!({"on": true, "settings": more})).await.fails(422);
    switch(&org, &ada, "notes", json!({"on": true})).await;
    assert_eq!(org.me.get(&format!("/v1/agents/{ada}/connections")).await.ok()["connections"][0]["on"], true);
    bob.post(&format!("/v1/connections/{id}/remove"), json!({})).await.fails(403);
    bob.post(&format!("/v1/connections/{id}/tokens"), json!({})).await.fails(403);
}

#[tokio::test]
async fn a_removed_connection_reads_nothing_more_and_its_name_is_free() {
    let org = Org::new().await;
    let ada = org.agent("ada").await;
    let (notes, id) = connection(&org, "notes").await;
    switch(&org, &ada, "notes", json!({"on": true})).await;
    org.say(&ada, "hello").await;
    // It can make itself the next token, as any holder can; the admin can make it one too.
    let next = notes.post("/v1/tokens", json!({})).await.ok();
    let next = Client::new(org.url(), next["token"].as_str().unwrap());
    let third = org.me.post(&format!("/v1/connections/{id}/tokens"), json!({"label": "spare"})).await.ok();
    let third = Client::new(org.url(), third["token"].as_str().unwrap());
    assert_eq!(reads(&next).await, ["hello"]);

    // Every token of its at once, by an admin: it stays, with its switches, and is given a new one.
    let (bob, bob_id) = org.person("bob").await;
    org.me.put(&format!("/v1/people/{bob_id}/role"), json!({"role": "member"})).await.ok();
    bob.post("/v1/tokens/revoke-all", json!({"connection": id})).await.fails(403);
    let stopped = org.me.post("/v1/tokens/revoke-all", json!({"connection": id})).await.ok();
    assert_eq!(stopped["revoked"].as_array().unwrap().len(), 3);
    for c in [&notes, &next, &third] {
        assert!(c.get("/v1/me").await.fails(401).starts_with("this token was revoked"));
    }
    let fourth = org.me.post(&format!("/v1/connections/{id}/tokens"), json!({})).await.ok();
    let notes = Client::new(org.url(), fourth["token"].as_str().unwrap());
    assert_eq!(reads(&notes).await, ["hello"]);
    let (next, third) = (notes.clone(), notes.clone());

    org.me.post(&format!("/v1/connections/{id}/remove"), json!({})).await.ok();
    for c in [&notes, &next, &third] {
        assert!(c.get("/v1/me").await.fails(401).starts_with("this token was revoked"));
    }
    org.me.post(&format!("/v1/connections/{id}/remove"), json!({})).await.fails(404);
    org.me.post(&format!("/v1/connections/{id}/tokens"), json!({})).await.fails(403);
    assert_eq!(org.me.get("/v1/connections").await.ok()["connections"], json!([]));
    assert_eq!(org.me.get(&format!("/v1/agents/{ada}/connections")).await.ok()["connections"], json!([]));

    // The name is free again, and the new one starts on for nobody.
    let (again, _) = connection(&org, "notes").await;
    assert_eq!(reads(&again).await, [] as [&str; 0]);
}

/// What a stand-in for a connection's own server was asked: the question, what came as its bearer, and the body.
type Asked = std::sync::Arc<std::sync::Mutex<Vec<(String, String, Value)>>>;

/// A stand-in for a connection's own server, on this machine. It answers each question with "notes for" and the
/// question, or with a failure while `down` is set. Gives its origin.
async fn service(asked: Asked, down: std::sync::Arc<std::sync::atomic::AtomicBool>) -> String {
    use axum::extract::Path;
    use axum::http::{HeaderMap, StatusCode};
    let answer = move |Path(what): Path<String>, headers: HeaderMap, axum::Json(body): axum::Json<Value>| {
        let (asked, down) = (asked.clone(), down.clone());
        async move {
            let bearer = headers["authorization"].to_str().unwrap().trim_start_matches("Bearer ").to_owned();
            asked.lock().unwrap().push((what.clone(), bearer, body));
            if down.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(StatusCode::INTERNAL_SERVER_ERROR);
            }
            Ok(axum::Json(json!({"text": format!("notes for {what}")})))
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let about = async || axum::Json(json!({"title": "Notes", "asks": ["speak"]}));
    let app = axum::Router::new()
        .route("/v1/about", axum::routing::get(about))
        .route("/v1/{what}", axum::routing::post(answer));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    origin
}

#[tokio::test]
async fn an_connection_with_an_address_is_asked_as_a_turn_and_a_session_start_and_its_answer_goes_to_the_runner() {
    let asked = Asked::default();
    let down = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let origin = service(asked.clone(), down.clone()).await;
    let org = switchboard::testing::TestServer::asking(&[&origin]).await.org("acme").await;
    let (ada, bob) = (org.agent("ada").await, org.agent("bob").await);

    // Only at an origin whoever runs the server listed, and never in the clear to another machine.
    let new = |url: &str| {
        org.me.post("/v1/connections", json!({"kind": "module", "name": "notes", "url": url, "asks": ["speak"]}))
    };
    assert!(new("https://elsewhere.example").await.fails(422).contains("SB_CONNECTION_ORIGINS"));
    assert!(new("http://elsewhere.example").await.fails(422).contains("https"));
    assert!(new(&format!("{origin}/?a=1")).await.fails(422).contains("query"));
    let made = new(&format!("{origin}/")).await.ok();
    let (id, secret) = (made["id"].as_str().unwrap(), made["secret"].as_str().unwrap().to_owned());
    assert_eq!(made["url"], json!(origin));
    assert!(secret.starts_with("harbor_x_"));
    let listed = org.me.get("/v1/connections").await.ok();
    assert_eq!((&listed["connections"][0]["url"], &listed["connections"][0]["secret"]), (&json!(origin), &Value::Null));

    let start = async |agent: &str| {
        let task = org.ask(agent, "hello").await;
        (org.runner.post(&format!("/v1/tasks/{task}/start"), json!({"as": agent})).await.ok(), task)
    };
    // On for nobody, it is asked nothing.
    assert_eq!(start(&ada).await.0.get("context"), None);
    assert_eq!(asked.lock().unwrap().len(), 0);

    switch(&org, &ada, "notes", json!({"on": true})).await;
    let (started, task) = start(&ada).await;
    assert_eq!(started["context"], json!([{"connection": "notes", "text": "notes for before"}]));
    assert_eq!(started["kind"], json!("task.started"), "and the rest of the reply is as it was");
    let startup = org.runner.get(&format!("/v1/agents/{ada}/startup")).await.ok();
    assert_eq!(startup["context"], json!([{"connection": "notes", "text": "notes for startup"}]));
    assert_eq!(
        *asked.lock().unwrap(),
        [
            ("before".to_owned(), secret.clone(), json!({"org": org.id, "agent": ada, "task": task})),
            ("startup".to_owned(), secret.clone(), json!({"org": org.id, "agent": ada})),
        ]
    );
    // An agent it is not on for starts as it always did.
    assert_eq!(start(&bob).await.0.get("context"), None);
    assert_eq!(org.runner.get(&format!("/v1/agents/{bob}/startup")).await.ok().get("context"), None);

    // A connection that fails adds nothing, and the turn starts.
    down.store(true, std::sync::atomic::Ordering::SeqCst);
    let (started, _) = start(&ada).await;
    assert_eq!((started.get("context"), &started["kind"]), (None, &json!("task.started")));
    down.store(false, std::sync::atomic::Ordering::SeqCst);

    // A new address is a new secret, and the one before is sent no more. A member does not set it.
    let (member, member_id) = org.person("cy").await;
    org.me.put(&format!("/v1/people/{member_id}/role"), json!({"role": "member"})).await.ok();
    member.post(&format!("/v1/connections/{id}/address"), json!({"url": origin})).await.fails(403);
    let moved = org.me.post(&format!("/v1/connections/{id}/address"), json!({"url": origin})).await.ok();
    let next = moved["secret"].as_str().unwrap().to_owned();
    assert_ne!(next, secret);
    start(&ada).await;
    assert_eq!(asked.lock().unwrap().last().unwrap().1, next);

    // With no address it is asked nothing more, and still reads.
    let before = asked.lock().unwrap().len();
    let cleared = org.me.post(&format!("/v1/connections/{id}/address"), json!({"url": null})).await.ok();
    assert_eq!((cleared.get("url"), cleared.get("secret")), (None, None));
    assert_eq!(start(&ada).await.0.get("context"), None);
    assert_eq!(asked.lock().unwrap().len(), before);
}

#[tokio::test]
async fn an_connection_learns_who_may_read_what_it_read_and_nothing_of_what_it_may_not() {
    let org = Org::new().await;
    let (ada, bob) = (org.agent("ada").await, org.agent("bob").await);
    let (notes, _) = connection(&org, "notes").await;
    switch(&org, &ada, "notes", json!({"on": true})).await;
    let (cy, cy_id) = org.person("cy").await;
    let said = |sent: &Value| (sent["conversation"].clone(), sent["seq"].clone());
    let (to_ada, at_ada) = said(&org.say(&ada, "to ada").await);
    let (to_bob, at_bob) = said(&org.say(&bob, "to bob").await);
    assert!(to_ada.is_string() && at_ada.is_i64(), "a post says where it went and its seq");

    let ask = async |actor: &str| {
        let events = json!([{"conversation": to_ada, "seq": at_ada}, {"conversation": to_bob, "seq": at_bob}]);
        notes.post("/v1/readable", json!({"actor": actor, "events": events})).await.ok()["readable"].clone()
    };
    // `me` wrote both, and the connection reads only ada's: of bob's it is told nothing.
    assert_eq!(ask(&org.me_id).await, json!([true, false]));
    assert_eq!(ask(&ada).await, json!([true, false]));
    // Cy is in neither conversation.
    assert_eq!(ask(&cy_id).await, json!([false, false]));
    // Dee is in a group with ada, and then not in the org: she reads nothing there, old or new.
    let (dee, dee_id) = org.person("dee").await;
    let group = json!({"title": "shop", "members": [ada, dee_id]});
    let group = org.me.post("/v1/conversations", group).await.ok()["conversation"].clone();
    let sent = dee.post("/v1/messages", json!({"conversation": group, "text": "hello"})).await.ok();
    let there = json!({"actor": dee_id, "events": [{"conversation": group, "seq": sent["seq"]}]});
    assert_eq!(notes.post("/v1/readable", there.clone()).await.ok()["readable"], json!([true]));
    org.me.post(&format!("/v1/people/{dee_id}/remove"), json!({})).await.ok();
    assert_eq!(notes.post("/v1/readable", there).await.ok()["readable"], json!([false]));

    let events = json!([{"conversation": to_ada, "seq": at_ada}]);
    cy.post("/v1/readable", json!({"actor": cy_id, "events": events})).await.fails(403);
    let events = json!([{"conversation": to_ada, "seq": 0}]);
    notes.post("/v1/readable", json!({"actor": cy_id, "events": events})).await.fails(422);
}

#[tokio::test]
async fn an_agent_whose_owner_is_gone_is_read_by_no_connection_and_an_admin_switches_any_agent_off() {
    let org = Org::new().await;
    let (notes, _) = connection(&org, "notes").await;
    let (bob, bob_id) = org.person("bob").await;
    org.me.put(&format!("/v1/people/{bob_id}/role"), json!({"role": "member"})).await.ok();
    let runner = bob.post("/v1/runners", json!({"name": "bobs"})).await.ok();
    let fox = bob.post("/v1/agents", json!({"handle": "fox", "name": "Fox", "runner": runner["id"]})).await.ok();
    let fox = fox["id"].as_str().unwrap();
    bob.post(&format!("/v1/agents/{fox}/connections/notes"), json!({"on": true, "settings": {"a": 1}})).await.ok();
    bob.post("/v1/messages", json!({"to": [fox], "text": "to fox"})).await.ok();
    assert_eq!(reads(&notes).await, ["to fox"]);

    // An admin sees another's agent's switches, and switches one off, and does no more than that.
    let seen = org.me.get(&format!("/v1/agents/{fox}/connections")).await.ok();
    assert_eq!(seen["connections"][0]["on"], json!(true));
    let at = format!("/v1/agents/{fox}/connections/notes");
    assert!(org.me.post(&at, json!({"on": true})).await.fails(403).contains("an admin switches one off"));
    org.me.post(&at, json!({"on": false, "settings": {}})).await.fails(403);
    let off = org.me.post(&at, json!({"on": false})).await.ok();
    assert_eq!((&off["on"], &off["settings"]), (&json!(false), &json!({"a": 1})));
    assert_eq!(reads(&notes).await, [] as [&str; 0]);

    // Its owner switches it on again and is then removed: the connection reads as the agent no more.
    bob.post(&format!("/v1/agents/{fox}/connections/notes"), json!({"on": true})).await.ok();
    assert_eq!(reads(&notes).await, ["to fox"]);
    org.me.post(&format!("/v1/people/{bob_id}/remove"), json!({})).await.ok();
    assert_eq!(reads(&notes).await, [] as [&str; 0]);
    assert_eq!(notes.get("/v1/me").await.ok()["agents"], json!([]));
    assert_eq!(notes.get("/v1/connections/agents").await.ok()["agents"], json!([]));
}

#[tokio::test]
async fn settings_the_database_would_write_too_long_are_refused_and_not_an_error() {
    let org = Org::new().await;
    let ada = org.agent("ada").await;
    connection(&org, "notes").await;
    // Each is a few bytes here and hundreds of digits as the database writes it.
    let wide: Vec<f64> = vec![1e300; 400];
    let at = format!("/v1/agents/{ada}/connections/notes");
    let why = org.me.post(&at, json!({"on": true, "settings": {"a": wide}})).await.fails(422);
    assert!(why.contains("too large"), "{why}");
}

#[tokio::test]
async fn an_agent_that_left_a_group_still_reads_its_task_there_and_readable_says_so() {
    let org = Org::new().await;
    let ada = org.agent("ada").await;
    let (notes, _) = connection(&org, "notes").await;
    switch(&org, &ada, "notes", json!({"on": true})).await;
    let group = org.me.post("/v1/conversations", json!({"title": "a", "members": [ada]})).await.ok();
    let group = group["conversation"].as_str().unwrap();
    let asked = org.me.post("/v1/messages", json!({"conversation": group, "to": [ada], "text": "hello"})).await.ok();
    let task = asked["body"]["opens"][0]["task"].as_str().unwrap();
    // Ada is taken out of the group with her task open: what is part of the task is still hers to read, by the
    // rule's other half, and what is said there beside it is not.
    org.runner.post(&format!("/v1/tasks/{task}/start"), json!({"as": ada})).await.ok();
    org.me.delete(&format!("/v1/conversations/{group}/members/{ada}")).await.ok();
    let closing = json!({"as": ada, "closes": task, "stopped": true, "text": "(Stopped.)"});
    let started = org.runner.post("/v1/messages", closing).await.ok();
    let beside = org.me.post("/v1/messages", json!({"conversation": group, "text": "beside"})).await.ok();
    let ask = async |actor: &str, seq: &Value| {
        let events = json!([{"conversation": group, "seq": seq}]);
        notes.post("/v1/readable", json!({"actor": actor, "events": events})).await.ok()["readable"][0].clone()
    };
    assert_eq!(ask(&ada, &started["seq"]).await, json!(true), "her own task's reply, after she left");
    assert_eq!(ask(&ada, &beside["seq"]).await, json!(false), "what was said after she left");
    assert_eq!(ask(&org.me_id, &started["seq"]).await, json!(true), "`me` is in the group");
    // A seq that is not in the conversation named is nobody's to read there.
    let elsewhere = org.say(&ada, "to ada").await;
    assert_eq!(ask(&org.me_id, &elsewhere["seq"]).await, json!(false));
}

/// A stand-in for an MCP server that takes one key, with one tool. It answers in a stream, as MCP lets it, and keeps
/// what it was asked. Gives its address.
async fn mcp_server(asked: std::sync::Arc<std::sync::Mutex<Vec<Value>>>) -> String {
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    let answer = move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| {
        let asked = asked.clone();
        async move {
            if headers.get("authorization").is_none_or(|k| k != "Bearer s3cret") {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            let method = body["method"].as_str().unwrap().to_owned();
            if method != "initialize" {
                assert_eq!(headers["mcp-session-id"], "one");
            }
            let schema = json!({"type": "object", "properties": {"name": {"type": "string"}}});
            let result = match method.as_str() {
                "initialize" => {
                    json!({"protocolVersion": "2025-06-18", "serverInfo": {"name": "stock", "title": "Stock room"}})
                }
                "notifications/initialized" => return StatusCode::ACCEPTED.into_response(),
                "tools/list" if body["params"]["cursor"].is_null() => json!({"nextCursor": "2", "tools": [
                    {"name": "find_part", "description": "Look a part up, not \\u0000", "inputSchema": schema, "_meta": {"x": 1}}]}),
                // Its last page names itself as the next, and has one again.
                "tools/list" => {
                    json!({"nextCursor": "2", "tools": [{"name": "not a name"}, {"name": "write_off"}, {"name": "find_part"}]})
                }
                _ => json!({"content": [{"type": "text", "text": "12 in stock"}]}),
            };
            asked.lock().unwrap().push(body.clone());
            let said = json!({"jsonrpc": "2.0", "id": body["id"], "result": result});
            let stream = format!("event: message\ndata: {said}\n\n");
            ([("content-type", "text/event-stream"), ("mcp-session-id", "one")], stream).into_response()
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new().route("/mcp/", axum::routing::post(answer));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    origin
}

#[tokio::test]
async fn an_extensions_tools_are_called_for_an_agent_it_is_on_for_and_its_key_is_shown_to_nobody() {
    let asked = std::sync::Arc::<std::sync::Mutex<Vec<Value>>>::default();
    let origin = mcp_server(asked.clone()).await;
    let org = switchboard::testing::TestServer::asking(&[&origin]).await.org("acme").await;
    let (ada, bob) = (org.agent("ada").await, org.agent("bob").await);
    // As it was given, to the slash: it answers nowhere else.
    let url = format!("{origin}/mcp/");

    // Looked at first. Nothing is kept of it.
    let look = async |body: Value| org.me.post("/v1/connections/look", body).await;
    assert!(look(json!({"kind": "extension", "url": url})).await.fails(502).contains("it wants a key"));
    assert!(
        look(json!({"kind": "extension", "url": url, "key": "no"})).await.fails(502).contains("did not take the key")
    );
    assert!(
        look(json!({"kind": "extension", "url": origin, "key": "s3cret"})).await.fails(502).contains("no MCP server")
    );
    look(json!({"kind": "extension", "url": "https://elsewhere.example/mcp"})).await.fails(422);
    let found = look(json!({"kind": "extension", "url": url, "key": "s3cret"})).await.ok();
    let tools = json!([{"name": "find_part", "description": "Look a part up, not \\u0000"}, {"name": "write_off", "description": ""}]);
    assert_eq!(found, json!({"title": "Stock room", "asks": [], "tools": tools}));
    assert_eq!(org.me.get("/v1/connections").await.ok()["connections"], json!([]));

    let new = json!({"kind": "extension", "name": "stock-room", "url": url, "key": "s3cret"});
    let made = org.me.post("/v1/connections", new.clone()).await.ok();
    assert_eq!((&made["title"], &made["tools"], made.get("token")), (&json!("Stock room"), &tools, None));
    org.me.post("/v1/connections", new).await.fails(409);
    org.me.post("/v1/connections", json!({"kind": "module", "name": "stock-room"})).await.fails(409);
    org.me.post(&format!("/v1/connections/{}/tokens", made["id"].as_str().unwrap()), json!({})).await.fails(422);

    // Off, its runner is offered nothing and can call nothing.
    let startup = async |agent: &str| org.runner.get(&format!("/v1/agents/{agent}/startup")).await.ok();
    let call = async |agent: &str, body: Value| {
        org.runner.post(&format!("/v1/agents/{agent}/connections/stock-room/call"), body).await
    };
    assert_eq!(startup(&ada).await.get("tools"), None);
    call(&ada, json!({"tool": "find_part"})).await.fails(404);

    switch(&org, &ada, "stock-room", json!({"on": true})).await;
    let offered = startup(&ada).await["tools"].clone();
    assert_eq!(
        (&offered[0]["connection"], &offered[0]["tools"][0]["name"]),
        (&json!("stock-room"), &json!("find_part"))
    );
    assert_eq!(offered[0]["tools"][0]["inputSchema"]["type"], "object");
    assert_eq!(offered[0]["tools"][0].get("_meta"), None);
    assert_eq!(startup(&bob).await.get("tools"), None);
    let listed = org.me.get("/v1/connections").await.ok();
    assert_eq!(listed["connections"][0]["agents"], json!([ada]));
    let refresh = format!("/v1/connections/{}/refresh", made["id"].as_str().unwrap());
    assert_eq!(org.me.post(&refresh, json!({})).await.ok()["agents"], json!([ada]));
    for said in [&made, &offered, &listed] {
        assert!(!said.to_string().contains("s3cret"), "the key is in none of what is answered");
    }

    asked.lock().unwrap().clear();
    let answer = call(&ada, json!({"tool": "find_part", "arguments": {"name": "chain"}})).await.ok();
    assert_eq!(answer, json!({"content": [{"type": "text", "text": "12 in stock"}]}));
    let told = json!({"name": "find_part", "arguments": {"name": "chain"}});
    assert_eq!(asked.lock().unwrap().last().unwrap()["params"], told, "it is told the call and nothing else");
    assert!(!json!(*asked.lock().unwrap()).to_string().contains(&ada));
    call(&ada, json!({"tool": "drop_all"})).await.fails(404);
    call(&bob, json!({"tool": "find_part"})).await.fails(404);
    let at = format!("/v1/agents/{ada}/connections/stock-room/call");
    org.me.post(&at, json!({"tool": "find_part"})).await.fails(403);
    org.me.get(&format!("/v1/agents/{ada}/connections/stock-room/screen")).await.fails(404);

    org.me.post(&format!("/v1/connections/{}/remove", made["id"].as_str().unwrap()), json!({})).await.ok();
    call(&ada, json!({"tool": "find_part"})).await.fails(404);
}

/// A stand-in for a module that asks for `asks`, brings a tool and shows a screen. Gives its origin.
async fn module(asks: Value, asked: Asked) -> String {
    use axum::extract::Path;
    let about = move || {
        let asks = asks.clone();
        async move { axum::Json(json!({"title": "Notes", "asks": asks, "tools": [{"name": "look_back"}]})) }
    };
    let answer = move |Path(what): Path<String>,
                       headers: axum::http::HeaderMap,
                       axum::Json(body): axum::Json<Value>| {
        let bearer = headers["authorization"].to_str().unwrap().trim_start_matches("Bearer ").to_owned();
        asked.lock().unwrap().push((what.clone(), bearer, body.clone()));
        async move {
            axum::Json(match what.as_str() {
                "call" if body["arguments"]["q"] == "nothing" => json!({"error": "no such note"}),
                "call" => json!({"text": "an old note"}),
                "screen" => json!({"blocks": [{"type": "list", "id": "notes", "rows": [{"id": "1", "title": "one"}]}]}),
                "act" => json!({"blocks": [{"type": "text", "text": "gone"}, {"type": "new_kind"}]}),
                _ => json!({}),
            })
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new()
        .route("/v1/about", axum::routing::get(about))
        .route("/v1/{what}", axum::routing::post(answer));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    origin
}

#[tokio::test]
async fn a_module_does_what_was_agreed_to_is_told_it_was_added_and_shows_a_screen() {
    let asked = Asked::default();
    let origin = module(json!(["read", "rest"]), asked.clone()).await;
    let org = switchboard::testing::TestServer::asking(&[&origin]).await.org("acme").await;
    let ada = org.agent("ada").await;
    let found = org.me.post("/v1/connections/look", json!({"kind": "module", "url": origin})).await.ok();
    assert_eq!((&found["title"], &found["asks"]), (&json!("Notes"), &json!(["read", "rest"])));

    let new =
        |asks: Value| json!({"kind": "module", "name": "notes", "url": origin, "asks": asks, "server": org.url()});
    assert!(org.me.post("/v1/connections", new(json!(["read"]))).await.fails(409).contains("rest"));
    let made = org.me.post("/v1/connections", new(json!(["read", "rest"]))).await.ok();
    // It took its token, so the admin is shown none.
    assert_eq!((&made["taken"], made.get("token"), made.get("secret")), (&json!(true), None, None));
    let (what, secret, told) = asked.lock().unwrap().pop().unwrap();
    assert_eq!((what.as_str(), &told["server"], &told["secret"]), ("added", &json!(org.url()), &json!(secret)));
    let notes = Client::new(org.url(), told["token"].as_str().unwrap());

    switch(&org, &ada, "notes", json!({"on": true, "settings": {"keep": "long"}})).await;
    let task = org.ask(&ada, "hello").await;
    assert_eq!(reads(&notes).await, ["hello"]);
    org.runner.post(&format!("/v1/tasks/{task}/start"), json!({"as": ada})).await.ok();
    assert_eq!(asked.lock().unwrap().len(), 0, "it did not ask to speak, so it is not asked before a turn");

    let at = format!("/v1/agents/{ada}/connections/notes");
    let call = async |q: &str| {
        let body = json!({"tool": "look_back", "arguments": {"q": q}, "task": task});
        org.runner.post(&format!("{at}/call"), body).await.ok()
    };
    assert_eq!(call("x").await, json!({"content": [{"type": "text", "text": "an old note"}], "isError": false}));
    assert_eq!(asked.lock().unwrap().last().unwrap().2["agent"], json!(ada), "a module is told whose turn it is");
    assert_eq!(call("nothing").await["isError"], json!(true));

    // Its owner looks, and presses something.
    let shown = org.me.get(&format!("{at}/screen?at=notes")).await.ok();
    assert_eq!(shown["blocks"][0]["rows"], json!([{"id": "1", "title": "one"}]));
    let (_, _, told) = asked.lock().unwrap().pop().unwrap();
    assert_eq!(
        told,
        json!({"org": org.id, "agent": ada, "person": org.me_id, "owner": true, "at": "notes", "settings": {"keep": "long"}})
    );
    let pressed = json!({"block": "notes", "row": "1", "action": "forget"});
    let shown = org.me.post(&format!("{at}/screen"), pressed.clone()).await.ok();
    assert_eq!(
        shown,
        json!({"blocks": [{"type": "text", "text": "gone"}]}),
        "what this server does not know is left out"
    );
    assert_eq!(asked.lock().unwrap().pop().unwrap().2["action"], "forget");

    // Someone who never spoke with the agent does not, and someone who did is not told to be its owner.
    let (cy, cy_id) = org.person("cy").await;
    cy.get(&format!("{at}/screen")).await.fails(403);
    cy.post(&format!("{at}/screen"), pressed).await.fails(403);
    org.me.post("/v1/conversations", json!({"title": "a", "members": [ada, cy_id]})).await.ok();
    cy.get(&format!("{at}/screen")).await.ok();
    assert_eq!(asked.lock().unwrap().pop().unwrap().2["owner"], json!(false));
    switch(&org, &ada, "notes", json!({"on": false})).await;
    org.me.get(&format!("{at}/screen")).await.fails(404);
}

#[tokio::test]
async fn a_module_that_did_not_ask_to_read_reads_nothing() {
    let org = Org::new().await;
    let ada = org.agent("ada").await;
    let made = org.me.post("/v1/connections", json!({"kind": "module", "name": "mute", "asks": []})).await.ok();
    let mute = Client::new(org.url(), made["token"]["token"].as_str().unwrap());
    switch(&org, &ada, "mute", json!({"on": true})).await;
    org.say(&ada, "hello").await;
    assert_eq!(reads(&mute).await, [] as [&str; 0]);
    org.me.post("/v1/connections", json!({"kind": "module", "name": "more", "asks": ["fly"]})).await.fails(422);
}
