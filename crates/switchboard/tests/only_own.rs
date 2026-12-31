//! A pause that leaves each person their agents on their own computers (migrations/0016_only_own_computers.sql).

use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use switchboard::issuer::{AUDIENCE, Issuer};
use switchboard::testing::{Client, Org, TestServer, opened};

const WHY: &str = "this space is paused, except for you and the agents on your own computers: pay at harbor.test";

/// Pause all but own computers, with these runners told to be nobody's own.
async fn only_own(org: &Org, hosted: &[&str]) -> Value {
    asks(org, json!({"paused": true, "only_own": true, "hosted": hosted, "reason": "pay at harbor.test"})).await
}

async fn asks(org: &Org, body: Value) -> Value {
    org.server.admin().post(&format!("/v1/admin/orgs/{}/asks", org.id), body).await.ok()
}

/// A runner of this person's, made by the admin, and an agent of theirs on it.
async fn agent_of(org: &Org, (person, id): (&Client, &str), handle: &str, shared: bool) -> (Client, String, String) {
    let made = json!({"name": handle, "owner": id, "open_to_org": shared});
    let runner = org.server.admin().post(&format!("/v1/admin/orgs/{}/runners", org.id), made).await.ok();
    let (id, token) = (runner["id"].as_str().unwrap().to_owned(), runner["token"].as_str().unwrap());
    let agent = person.post("/v1/agents", json!({"handle": handle, "name": handle, "runner": id})).await.ok();
    (Client::new(org.url(), token), id, agent["id"].as_str().unwrap().to_owned())
}

async fn tell(who: &Client, to: &str) -> switchboard::testing::Reply {
    who.post("/v1/messages", json!({"to": [to], "text": "hello"})).await
}

#[tokio::test]
async fn each_persons_own_computer_goes_on_and_the_rest_stops() {
    let org = Org::new().await;
    let (sam, sam_id) = org.person("sam").await;
    let me = (&org.me, org.me_id.as_str());
    let fox = org.agent("fox").await;
    let (_, _, owl) = agent_of(&org, (&sam, &sam_id), "owl", false).await;
    let (cloud, cloud_id, cat) = agent_of(&org, me, "cat", false).await;
    let (_, _, bee) = agent_of(&org, me, "bee", true).await;
    let owed = opened(&tell(&org.me, &cat).await.ok());

    let paused = only_own(&org, &[&cloud_id]).await;
    assert_eq!((&paused["only_own"], &paused["asks_paused_reason"]), (&json!(true), &json!("pay at harbor.test")));

    // Each asks the agent on their own computer.
    tell(&org.me, &fox).await.ok();
    tell(&sam, &owl).await.ok();
    let before = org.log().await.len();
    // One in the cloud, one that is shared, and another person: none of them, and nothing is stored.
    for to in [&cat, &bee, &sam_id] {
        assert_eq!(tell(&org.me, to).await.fails(423), WHY);
    }
    assert_eq!(org.me.post("/v1/invites", json!({"email": "new@example.test"})).await.fails(423), WHY);
    assert_eq!(org.log().await.len(), before);
    let theirs = sam.get("/v1/conversations").await.ok();
    let mine = org.me.get("/v1/conversations").await.ok();
    let mine = mine["conversations"].as_array().unwrap();
    assert!(mine.iter().all(|c| !c["members"].as_array().unwrap().contains(&json!(bee))), "{mine:?}");
    let with = &theirs["conversations"].as_array().unwrap().iter().map(|c| &c["members"]).collect::<Vec<_>>();
    assert_eq!(with.len(), 1, "their agent's alone, and no empty one is left by what was refused: {with:?}");

    // What was asked before is still answered.
    cloud.post("/v1/messages", json!({"as": cat, "closes": owed, "text": "done"})).await.ok();

    // Paid for, it is all there again.
    assert_eq!(asks(&org, json!({"paused": false})).await["only_own"], json!(false));
    for to in [&cat, &bee, &sam_id] {
        tell(&org.me, to).await.ok();
    }
    org.me.post("/v1/invites", json!({"email": "new@example.test"})).await.ok();
}

#[tokio::test]
async fn a_group_goes_on_while_nobody_else_is_in_it() {
    let org = Org::new().await;
    let (sam, sam_id) = org.person("sam").await;
    let fox = org.agent("fox").await;
    let group = async |title: &str, members: Value| {
        let made = org.me.post("/v1/conversations", json!({"title": title, "members": members})).await.ok();
        made["conversation"].as_str().unwrap().to_owned()
    };
    let (alone, with_sam) = (group("a", json!([fox])).await, group("b", json!([fox, sam_id])).await);
    only_own(&org, &[]).await;
    let ask = |conversation: &str| json!({"conversation": conversation, "to": [fox], "text": "hello"});
    let say = |conversation: &str| json!({"conversation": conversation, "text": "hello"});
    org.me.post("/v1/messages", ask(&alone)).await.ok();
    org.me.post("/v1/messages", say(&alone)).await.ok();
    // Asking an agent there would be a message to Sam all the same.
    assert_eq!(org.me.post("/v1/messages", ask(&with_sam)).await.fails(423), WHY);
    assert_eq!(org.me.post("/v1/messages", say(&with_sam)).await.fails(423), WHY);
    sam.get(&format!("/v1/events?conversation={with_sam}")).await.ok();
    let add = json!({"actor": sam_id});
    let into = format!("/v1/conversations/{alone}/members");
    assert_eq!(org.me.post(&into, add).await.fails(423), WHY);
    let made = json!({"title": "c", "members": [fox, sam_id]});
    assert_eq!(org.me.post("/v1/conversations", made).await.fails(423), WHY);
    org.me.post("/v1/conversations", json!({"title": "d", "members": [fox]})).await.ok();
    let owl = org.agent("owl").await;
    org.me.post(&into, json!({"actor": owl})).await.ok();
    // Sam leaves, and it is theirs alone.
    sam.delete(&format!("/v1/conversations/{with_sam}/members/{sam_id}")).await.ok();
    org.me.post("/v1/messages", ask(&with_sam)).await.ok();
}

#[tokio::test]
async fn an_agent_asks_only_those_on_its_persons_own_computers() {
    let org = Org::new().await;
    let (fox, owl) = (org.agent("fox").await, org.agent("owl").await);
    let (cloud, cloud_id, cat) = agent_of(&org, (&org.me, &org.me_id), "cat", false).await;
    let (task, clouds) = (org.ask(&fox, "ask owl").await, org.ask(&cat, "ask fox").await);
    only_own(&org, &[&cloud_id]).await;
    let ask = |from: &str, to: &str, task: &str| json!({"as": from, "to": [to], "text": "hello", "task": task});
    org.runner.post("/v1/messages", ask(&fox, &owl, &task)).await.ok();
    assert_eq!(org.runner.post("/v1/messages", ask(&fox, &cat, &task)).await.fails(423), WHY);
    assert_eq!(cloud.post("/v1/messages", ask(&cat, &fox, &clouds)).await.fails(423), WHY);
    // Nor in the reply that closes its task, which stays owed.
    let reply = json!({"as": cat, "closes": clouds, "to": [fox], "text": "fox?"});
    assert_eq!(cloud.post("/v1/messages", reply).await.fails(423), WHY);
    assert_eq!(org.task(&clouds).await["state"], "open");
}

#[tokio::test]
async fn nobody_new_gets_in_with_an_invite_from_before() {
    let org = Org::new().await;
    let invited = org.me.post("/v1/invites", json!({"email": "ann@example.test"})).await.ok();
    let join = || Client::new(org.url(), "");
    let body = json!({"invite": invited["code"], "handle": "ann"});
    only_own(&org, &[]).await;
    assert_eq!(join().post("/v1/sign-in", body.clone()).await.fails(423), WHY);
    let again = org.me.post("/v1/invites", json!({"email": "ann@example.test"})).await;
    assert_eq!(again.fails(423), WHY, "a new code would let nobody in, and end the one they have");
    asks(&org, json!({"paused": false})).await;
    join().post("/v1/sign-in", body).await.ok();
    let refused = org.me.get("/v1/audit?action=sign_in.refused").await.ok();
    assert_eq!(refused["entries"][0]["detail"]["why"], "org_paused");
}

#[tokio::test]
async fn someone_removed_from_the_org_stands_in_nobodys_way() {
    let org = Org::new().await;
    let (_, sam_id) = org.person("sam").await;
    let fox = org.agent("fox").await;
    let group = json!({"title": "a", "members": [fox, sam_id]});
    let group = org.me.post("/v1/conversations", group).await.ok()["conversation"].clone();
    org.me.post(&format!("/v1/people/{sam_id}/remove"), json!({})).await.ok();
    only_own(&org, &[]).await;
    org.me.post("/v1/messages", json!({"conversation": group, "to": [fox], "text": "hello"})).await.ok();
}

#[tokio::test]
async fn an_email_that_has_a_place_is_allowed_again() {
    let issuer = Issuer::start();
    let org = TestServer::with_oidc(&issuer.url, AUDIENCE, None, &[]).await.org("acme").await;
    let at = format!("/v1/admin/orgs/{}/allowed", org.id);
    let allow = async |email: &str| org.server.admin().post(&at, json!({"emails": [email]})).await;
    allow("ann@example.test").await.ok();
    only_own(&org, &[]).await;
    allow("ann@example.test").await.ok();
    assert_eq!(allow("bob@example.test").await.fails(423), WHY);
}

#[tokio::test]
async fn a_pause_of_all_agents_is_not_loosened() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    asks(&org, json!({"paused": true, "reason": "by hand"})).await;
    let still = only_own(&org, &[]).await;
    assert_eq!((&still["only_own"], &still["asks_paused_reason"]), (&json!(false), &json!("by hand")));
    tell(&org.me, &fox).await.fails(423);
}

#[tokio::test]
async fn naming_another_hosted_runner_is_in_the_log_and_an_unknown_one_is_refused() {
    let org = Org::new().await;
    only_own(&org, &[]).await;
    only_own(&org, &[&org.runner_id]).await;
    only_own(&org, &[&org.runner_id]).await;
    let log = org.me.get("/v1/audit?action=org.asks_paused").await.ok();
    let named: Vec<&Value> = log["entries"].as_array().unwrap().iter().map(|e| &e["detail"]["hosted"]).collect();
    assert_eq!(named.len(), 2);
    assert!(named.contains(&&json!([org.runner_id])));
    let nobodys = json!({"paused": true, "only_own": true, "hosted": [org.me_id]});
    org.server.admin().post(&format!("/v1/admin/orgs/{}/asks", org.id), nobodys).await.fails(422);
}

#[tokio::test]
async fn me_says_that_the_org_is_paused_and_nothing_when_it_is_not() {
    let org = Org::new().await;
    let paused = async || org.me.get("/v1/me").await.ok().get("asks_paused").cloned();
    assert_eq!(paused().await, None);
    let since = only_own(&org, &[]).await["asks_paused_since"].clone();
    let own = json!({"since": since, "reason": "pay at harbor.test", "only_own": true});
    assert_eq!(paused().await, Some(own));
    // A pause of the other kind takes its place, and keeps when it began.
    asks(&org, json!({"paused": true})).await;
    assert_eq!(paused().await, Some(json!({"since": since, "reason": null, "only_own": false})));
    let fox = org.agent("fox").await;
    tell(&org.me, &fox).await.fails(423);
    asks(&org, json!({"paused": false})).await;
    assert_eq!(paused().await, None);
}

#[tokio::test]
async fn own_computers_are_told_only_with_a_pause() {
    let org = Org::new().await;
    let at = format!("/v1/admin/orgs/{}/asks", org.id);
    for body in [json!({"paused": false, "only_own": true}), json!({"paused": true, "hosted": [org.runner_id]})] {
        org.server.admin().post(&at, body).await.fails(422);
    }
}
