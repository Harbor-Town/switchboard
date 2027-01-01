//! Extensions: an outside service's token reads as the agents it is switched on for, and nothing more.

use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use switchboard::testing::{Client, Org};

/// `me`, the org's admin, names an extension. Gives it signed in, and its id.
async fn extension(org: &Org, name: &str) -> (Client, String) {
    let x = org.me.post("/v1/extensions", json!({"name": name})).await.ok();
    assert!(x["token"]["token"].as_str().unwrap().starts_with("harbor_s_"));
    (Client::new(org.url(), x["token"]["token"].as_str().unwrap()), x["id"].as_str().unwrap().to_owned())
}

async fn switch(org: &Org, agent: &str, name: &str, body: Value) -> Value {
    org.me.post(&format!("/v1/agents/{agent}/extensions/{name}"), body).await.ok()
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
async fn an_extension_reads_as_the_agents_it_is_on_for_and_no_others() {
    let org = Org::new().await;
    let (ada, bob) = (org.agent("ada").await, org.agent("bob").await);
    let (notes, id) = extension(&org, "notes").await;
    org.say(&ada, "to ada, before").await;
    org.say(&bob, "to bob").await;
    assert_eq!(reads(&notes).await, [] as [&str; 0], "on for nobody, it reads no conversation");

    let set = switch(&org, &ada, "notes", json!({"on": true, "settings": {"keep": 3}})).await;
    assert_eq!((&set["on"], &set["settings"]), (&json!(true), &json!({"keep": 3})));
    org.say(&ada, "to ada, after").await;
    assert_eq!(reads(&notes).await, ["to ada, before", "to ada, after"], "what ada may read, and not what bob may");

    let me = notes.get("/v1/me").await.ok();
    assert_eq!((&me["extension"], &me["name"], &me["agents"]), (&json!(id), &json!("notes"), &json!([ada])));
    let served = notes.get("/v1/extensions/agents").await.ok();
    assert_eq!(served["agents"][0]["agent"], json!(ada));
    assert_eq!(served["agents"][0]["settings"], json!({"keep": 3}));

    // Off again, with nothing said of the settings: they stay, and it reads nothing.
    let off = switch(&org, &ada, "notes", json!({"on": false})).await;
    assert_eq!((&off["on"], &off["settings"]), (&json!(false), &json!({"keep": 3})));
    assert_eq!(reads(&notes).await, [] as [&str; 0]);
    assert_eq!(notes.get("/v1/extensions/agents").await.ok()["agents"], json!([]));
}

#[tokio::test]
async fn an_extensions_stream_carries_an_agent_from_when_it_is_switched_on() {
    let org = Org::new().await;
    let ada = org.agent("ada").await;
    let (notes, _) = extension(&org, "notes").await;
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
async fn an_extension_posts_nothing_and_changes_nothing() {
    let org = Org::new().await;
    let ada = org.agent("ada").await;
    let (notes, id) = extension(&org, "notes").await;
    switch(&org, &ada, "notes", json!({"on": true})).await;
    let task = org.ask(&ada, "do this").await;
    assert_eq!(
        notes.post("/v1/messages", json!({"as": ada, "closes": task, "text": "done"})).await.fails(403),
        "an extension reads, and posts nothing"
    );
    assert_eq!(
        notes.post(&format!("/v1/tasks/{task}/start"), json!({"as": ada})).await.fails(403),
        "an extension reads, and posts nothing"
    );
    notes.get(&format!("/v1/agents/{ada}/startup")).await.fails(403);
    // A task of an agent it is on for is one it knows of. One of another agent's is not.
    assert_eq!(notes.get(&format!("/v1/tasks/{task}")).await.ok()["id"], json!(task));
    let bob = org.agent("bob").await;
    let bobs = org.ask(&bob, "and this").await;
    notes.get(&format!("/v1/tasks/{bobs}")).await.fails(404);
    notes.post("/v1/extensions", json!({"name": "more"})).await.fails(403);
    notes.post(&format!("/v1/extensions/{id}/remove"), json!({})).await.fails(403);
    notes.post(&format!("/v1/agents/{ada}/extensions/notes"), json!({"on": false})).await.fails(403);
    notes.post("/v1/agents", json!({"handle": "eve", "name": "eve", "runner": org.runner_id})).await.fails(403);
}

#[tokio::test]
async fn only_an_admin_names_one_and_only_an_owner_switches_it() {
    let org = Org::new().await;
    let ada = org.agent("ada").await;
    let (bob, bob_id) = org.person("bob").await;
    org.me.put(&format!("/v1/people/{bob_id}/role"), json!({"role": "member"})).await.ok();
    bob.post("/v1/extensions", json!({"name": "notes"})).await.fails(403);
    org.runner.post("/v1/extensions", json!({"name": "notes"})).await.fails(403);
    org.me.post("/v1/extensions", json!({"name": "Not A Name"})).await.fails(422);
    let (_, id) = extension(&org, "notes").await;
    assert!(org.me.post("/v1/extensions", json!({"name": "notes"})).await.fails(409).contains("already"));
    assert_eq!(bob.get("/v1/extensions").await.ok()["extensions"][0]["name"], "notes", "anyone sees what there is");

    bob.post(&format!("/v1/agents/{ada}/extensions/notes"), json!({"on": true})).await.fails(403);
    bob.get(&format!("/v1/agents/{ada}/extensions")).await.fails(403);
    org.me.post(&format!("/v1/agents/{ada}/extensions/nothing"), json!({"on": true})).await.fails(404);
    org.me.post(&format!("/v1/agents/{ada}/extensions/notes"), json!({"on": true, "settings": [1]})).await.fails(422);
    let nul = json!({"on": true, "settings": {"sep": "\u{0}"}});
    org.me.post(&format!("/v1/agents/{ada}/extensions/notes"), nul).await.fails(422);
    // The most that is taken is kept, however the database writes it: many short keys grow most.
    let many: serde_json::Map<String, Value> = (0..3600).map(|i| (format!("{i:04}"), json!(1))).collect();
    assert!(json!(many).to_string().len() <= 32768);
    switch(&org, &ada, "notes", json!({"on": false, "settings": many})).await;
    let more: serde_json::Map<String, Value> = (0..4000).map(|i| (format!("{i:04}"), json!(1))).collect();
    org.me.post(&format!("/v1/agents/{ada}/extensions/notes"), json!({"on": true, "settings": more})).await.fails(422);
    switch(&org, &ada, "notes", json!({"on": true})).await;
    assert_eq!(org.me.get(&format!("/v1/agents/{ada}/extensions")).await.ok()["extensions"][0]["on"], true);
    bob.post(&format!("/v1/extensions/{id}/remove"), json!({})).await.fails(403);
    bob.post(&format!("/v1/extensions/{id}/tokens"), json!({})).await.fails(403);
}

#[tokio::test]
async fn a_removed_extension_reads_nothing_more_and_its_name_is_free() {
    let org = Org::new().await;
    let ada = org.agent("ada").await;
    let (notes, id) = extension(&org, "notes").await;
    switch(&org, &ada, "notes", json!({"on": true})).await;
    org.say(&ada, "hello").await;
    // It can make itself the next token, as any holder can; the admin can make it one too.
    let next = notes.post("/v1/tokens", json!({})).await.ok();
    let next = Client::new(org.url(), next["token"].as_str().unwrap());
    let third = org.me.post(&format!("/v1/extensions/{id}/tokens"), json!({"label": "spare"})).await.ok();
    let third = Client::new(org.url(), third["token"].as_str().unwrap());
    assert_eq!(reads(&next).await, ["hello"]);

    // Every token of its at once, by an admin: it stays, with its switches, and is given a new one.
    let (bob, bob_id) = org.person("bob").await;
    org.me.put(&format!("/v1/people/{bob_id}/role"), json!({"role": "member"})).await.ok();
    bob.post("/v1/tokens/revoke-all", json!({"extension": id})).await.fails(403);
    let stopped = org.me.post("/v1/tokens/revoke-all", json!({"extension": id})).await.ok();
    assert_eq!(stopped["revoked"].as_array().unwrap().len(), 3);
    for c in [&notes, &next, &third] {
        assert!(c.get("/v1/me").await.fails(401).starts_with("this token was revoked"));
    }
    let fourth = org.me.post(&format!("/v1/extensions/{id}/tokens"), json!({})).await.ok();
    let notes = Client::new(org.url(), fourth["token"].as_str().unwrap());
    assert_eq!(reads(&notes).await, ["hello"]);
    let (next, third) = (notes.clone(), notes.clone());

    org.me.post(&format!("/v1/extensions/{id}/remove"), json!({})).await.ok();
    for c in [&notes, &next, &third] {
        assert!(c.get("/v1/me").await.fails(401).starts_with("this token was revoked"));
    }
    org.me.post(&format!("/v1/extensions/{id}/remove"), json!({})).await.fails(404);
    org.me.post(&format!("/v1/extensions/{id}/tokens"), json!({})).await.fails(403);
    assert_eq!(org.me.get("/v1/extensions").await.ok()["extensions"], json!([]));
    assert_eq!(org.me.get(&format!("/v1/agents/{ada}/extensions")).await.ok()["extensions"], json!([]));

    // The name is free again, and the new one starts on for nobody.
    let (again, _) = extension(&org, "notes").await;
    assert_eq!(reads(&again).await, [] as [&str; 0]);
}

/// What a stand-in for an extension's own server was asked: the question, what came as its bearer, and the body.
type Asked = std::sync::Arc<std::sync::Mutex<Vec<(String, String, Value)>>>;

/// A stand-in for an extension's own server, on this machine. It answers each question with "notes for" and the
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
    let app = axum::Router::new().route("/v1/{what}", axum::routing::post(answer));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    origin
}

#[tokio::test]
async fn an_extension_with_an_address_is_asked_as_a_turn_and_a_session_start_and_its_answer_goes_to_the_runner() {
    let asked = Asked::default();
    let down = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let origin = service(asked.clone(), down.clone()).await;
    let org = switchboard::testing::TestServer::asking(&[&origin]).await.org("acme").await;
    let (ada, bob) = (org.agent("ada").await, org.agent("bob").await);

    // Only at an origin whoever runs the server listed, and never in the clear to another machine.
    let new = |url: &str| org.me.post("/v1/extensions", json!({"name": "notes", "url": url}));
    assert!(new("https://elsewhere.example").await.fails(422).contains("SB_EXTENSION_ORIGINS"));
    assert!(new("http://elsewhere.example").await.fails(422).contains("https"));
    assert!(new(&format!("{origin}/?a=1")).await.fails(422).contains("query"));
    let made = new(&format!("{origin}/")).await.ok();
    let (id, secret) = (made["id"].as_str().unwrap(), made["secret"].as_str().unwrap().to_owned());
    assert_eq!(made["url"], json!(origin));
    assert!(secret.starts_with("harbor_x_"));
    let listed = org.me.get("/v1/extensions").await.ok();
    assert_eq!((&listed["extensions"][0]["url"], &listed["extensions"][0]["secret"]), (&json!(origin), &Value::Null));

    let start = async |agent: &str| {
        let task = org.ask(agent, "hello").await;
        (org.runner.post(&format!("/v1/tasks/{task}/start"), json!({"as": agent})).await.ok(), task)
    };
    // On for nobody, it is asked nothing.
    assert_eq!(start(&ada).await.0.get("context"), None);
    assert_eq!(asked.lock().unwrap().len(), 0);

    switch(&org, &ada, "notes", json!({"on": true})).await;
    let (started, task) = start(&ada).await;
    assert_eq!(started["context"], json!([{"extension": "notes", "text": "notes for before"}]));
    assert_eq!(started["kind"], json!("task.started"), "and the rest of the reply is as it was");
    let startup = org.runner.get(&format!("/v1/agents/{ada}/startup")).await.ok();
    assert_eq!(startup["context"], json!([{"extension": "notes", "text": "notes for startup"}]));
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

    // An extension that fails adds nothing, and the turn starts.
    down.store(true, std::sync::atomic::Ordering::SeqCst);
    let (started, _) = start(&ada).await;
    assert_eq!((started.get("context"), &started["kind"]), (None, &json!("task.started")));
    down.store(false, std::sync::atomic::Ordering::SeqCst);

    // A new address is a new secret, and the one before is sent no more. A member does not set it.
    let (member, member_id) = org.person("cy").await;
    org.me.put(&format!("/v1/people/{member_id}/role"), json!({"role": "member"})).await.ok();
    member.post(&format!("/v1/extensions/{id}/address"), json!({"url": origin})).await.fails(403);
    let moved = org.me.post(&format!("/v1/extensions/{id}/address"), json!({"url": origin})).await.ok();
    let next = moved["secret"].as_str().unwrap().to_owned();
    assert_ne!(next, secret);
    start(&ada).await;
    assert_eq!(asked.lock().unwrap().last().unwrap().1, next);

    // With no address it is asked nothing more, and still reads.
    let before = asked.lock().unwrap().len();
    let cleared = org.me.post(&format!("/v1/extensions/{id}/address"), json!({"url": null})).await.ok();
    assert_eq!((cleared.get("url"), cleared.get("secret")), (None, None));
    assert_eq!(start(&ada).await.0.get("context"), None);
    assert_eq!(asked.lock().unwrap().len(), before);
}

#[tokio::test]
async fn an_extension_learns_who_may_read_what_it_read_and_nothing_of_what_it_may_not() {
    let org = Org::new().await;
    let (ada, bob) = (org.agent("ada").await, org.agent("bob").await);
    let (notes, _) = extension(&org, "notes").await;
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
    // `me` wrote both, and the extension reads only ada's: of bob's it is told nothing.
    assert_eq!(ask(&org.me_id).await, json!([true, false]));
    assert_eq!(ask(&ada).await, json!([true, false]));
    // Cy is in neither conversation.
    assert_eq!(ask(&cy_id).await, json!([false, false]));

    let events = json!([{"conversation": to_ada, "seq": at_ada}]);
    cy.post("/v1/readable", json!({"actor": cy_id, "events": events})).await.fails(403);
    let events = json!([{"conversation": to_ada, "seq": 0}]);
    notes.post("/v1/readable", json!({"actor": cy_id, "events": events})).await.fails(422);
}

#[tokio::test]
async fn an_agent_whose_owner_is_gone_is_read_by_no_extension_and_an_admin_switches_any_agent_off() {
    let org = Org::new().await;
    let (notes, _) = extension(&org, "notes").await;
    let (bob, bob_id) = org.person("bob").await;
    org.me.put(&format!("/v1/people/{bob_id}/role"), json!({"role": "member"})).await.ok();
    let runner = bob.post("/v1/runners", json!({"name": "bobs"})).await.ok();
    let fox = bob.post("/v1/agents", json!({"handle": "fox", "name": "Fox", "runner": runner["id"]})).await.ok();
    let fox = fox["id"].as_str().unwrap();
    bob.post(&format!("/v1/agents/{fox}/extensions/notes"), json!({"on": true, "settings": {"a": 1}})).await.ok();
    bob.post("/v1/messages", json!({"to": [fox], "text": "to fox"})).await.ok();
    assert_eq!(reads(&notes).await, ["to fox"]);

    // An admin sees another's agent's switches, and switches one off, and does no more than that.
    let seen = org.me.get(&format!("/v1/agents/{fox}/extensions")).await.ok();
    assert_eq!(seen["extensions"][0]["on"], json!(true));
    let at = format!("/v1/agents/{fox}/extensions/notes");
    assert!(org.me.post(&at, json!({"on": true})).await.fails(403).contains("an admin switches one off"));
    org.me.post(&at, json!({"on": false, "settings": {}})).await.fails(403);
    let off = org.me.post(&at, json!({"on": false})).await.ok();
    assert_eq!((&off["on"], &off["settings"]), (&json!(false), &json!({"a": 1})));
    assert_eq!(reads(&notes).await, [] as [&str; 0]);

    // Its owner switches it on again and is then removed: the extension reads as the agent no more.
    bob.post(&format!("/v1/agents/{fox}/extensions/notes"), json!({"on": true})).await.ok();
    assert_eq!(reads(&notes).await, ["to fox"]);
    org.me.post(&format!("/v1/people/{bob_id}/remove"), json!({})).await.ok();
    assert_eq!(reads(&notes).await, [] as [&str; 0]);
    assert_eq!(notes.get("/v1/me").await.ok()["agents"], json!([]));
}

#[tokio::test]
async fn settings_the_database_would_write_too_long_are_refused_and_not_an_error() {
    let org = Org::new().await;
    let ada = org.agent("ada").await;
    extension(&org, "notes").await;
    // Each is a few bytes here and hundreds of digits as the database writes it.
    let wide: Vec<f64> = vec![1e300; 400];
    let at = format!("/v1/agents/{ada}/extensions/notes");
    let why = org.me.post(&at, json!({"on": true, "settings": {"a": wide}})).await.fails(422);
    assert!(why.contains("too large"), "{why}");
}

#[tokio::test]
async fn an_agent_that_left_a_group_still_reads_its_task_there_and_readable_says_so() {
    let org = Org::new().await;
    let ada = org.agent("ada").await;
    let (notes, _) = extension(&org, "notes").await;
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
