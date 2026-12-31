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
