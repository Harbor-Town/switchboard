//! What a client that shows conversations reads: the listing, one conversation's past, and the org's open tasks.

use pretty_assertions::assert_eq;
use serde_json::json;
use switchboard::testing::Org;

#[tokio::test]
async fn a_group_conversation_is_listed_with_its_title_and_members() {
    let org = Org::new().await;
    let (fox, owl) = (org.agent("fox").await, org.agent("owl").await);
    let made = org.me.post("/v1/conversations", json!({"title": "plan", "members": [fox, owl]})).await.ok()["conversation"].clone();
    let listed = org.me.get("/v1/conversations").await.ok()["conversations"].as_array().unwrap().clone();
    assert_eq!(listed.len(), 1);
    assert_eq!((&listed[0]["id"], &listed[0]["kind"], &listed[0]["title"]), (&made, &json!("group"), &json!("plan")));
    assert_eq!(listed[0]["members"], json!([org.me_id, fox, owl]), "the maker is a member too, first");
}

#[tokio::test]
async fn a_first_direct_message_makes_the_conversation_once_and_stores_nothing_but_the_message() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let before = org.log().await.len();
    let sent = org.say(&fox, "hi").await;
    org.say(&fox, "again").await;
    assert_eq!(org.log().await.len(), before + 2, "making a conversation is not an event");
    let listed = org.me.get("/v1/conversations").await.ok()["conversations"].as_array().unwrap().clone();
    assert_eq!((listed.len(), &listed[0]["id"], &listed[0]["kind"], &listed[0]["members"]), (1, &sent["conversation"], &json!("dm"), &json!([org.me_id, fox])));
    assert_eq!(listed[0].get("title"), None, "a direct conversation has no title; it is shown by who is in it");
}

#[tokio::test]
async fn a_conversation_is_read_backwards_a_page_at_a_time() {
    let org = Org::new().await;
    let (fox, owl) = (org.agent("fox").await, org.agent("owl").await);
    let mut said = vec![];
    for i in 0..5 {
        said.push(org.say(&fox, &format!("{i}")).await);
        org.say(&owl, "elsewhere").await;
    }
    let conversation = said[0]["conversation"].as_str().unwrap();
    let (me, conversation) = (&org.me, conversation.to_owned());
    let page = async |q: String| { me.get(&format!("/v1/events?conversation={conversation}{q}")).await.ok()["events"].as_array().unwrap().clone() };
    let newest = page("&before=9999&limit=2".into()).await;
    assert_eq!(newest, said[3..], "the newest two, oldest first, and nothing of the other conversation");
    let older = page(format!("&before={}&limit=2", newest[0]["seq"])).await;
    assert_eq!(older, said[1..3]);
    assert_eq!(page(format!("&after={}", said[2]["seq"])).await, said[3..], "and forwards from a seq, as the whole log is read");
    assert_eq!(org.me.get("/v1/events?before=5").await.status, 422, "reading backwards is for one conversation");
}

#[tokio::test]
async fn the_orgs_open_tasks_are_listed_without_an_owner() {
    let org = Org::new().await;
    let (fox, owl) = (org.agent("fox").await, org.agent("owl").await);
    let (first, second) = (org.ask(&fox, "one").await, org.ask(&owl, "two").await);
    let tasks = org.me.get("/v1/tasks").await.ok()["tasks"].as_array().unwrap().clone();
    assert_eq!(tasks.iter().map(|t| t["id"].as_str().unwrap()).collect::<Vec<_>>(), [first, second]);
    let foxes = org.me.get(&format!("/v1/tasks?owner={fox}")).await.ok()["tasks"].as_array().unwrap().clone();
    assert_eq!(foxes.len(), 1);
}

#[tokio::test]
async fn me_names_the_org() {
    let org = Org::new().await;
    let me = org.me.get("/v1/me").await.ok();
    assert_eq!((&me["org"], &me["org_slug"], &me["org_name"]), (&json!(org.id), &json!("acme"), &json!("acme")));
}
