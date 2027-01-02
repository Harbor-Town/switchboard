//! `harbor` for someone at a terminal: signing in and up, and asking agents. The built command against a test
//! switchboard and its issuer, with a stand-in for Harbor's site and one for an agent's runner.

use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use harbor_sdk::testing::{Caller, Org, TestServer};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{ChildStdin, ChildStdout, Command};

fn harbor(dir: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_harbor"));
    c.args(args)
        .env("HARBOR_HOME", dir.join("home"))
        .env("HARBOR_TOKEN_STORE", "file")
        // Nothing here may reach the real one.
        .env("HARBOR_SITE", "http://127.0.0.1:1")
        .env_remove("HARBOR_URL")
        .env_remove("HARBOR_TOKEN")
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    c
}

/// Run it with this typed or piped in. Gives its exit code, what it printed, and what it said on standard error.
async fn run(mut c: Command, input: &str) -> (Option<i32>, String, String) {
    let mut child = c.stdin(Stdio::piped()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    // One that reads nothing may have ended already.
    let _ = stdin.write_all(input.as_bytes()).await;
    drop(stdin);
    let out = child.wait_with_output().await.unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (out.status.code(), text(&out.stdout), text(&out.stderr))
}

/// Who signs in where the code runs out with nobody signed in.
const NOBODY: &str = "";

/// Run a sign-in, with `email` signing in at the page it shows and `typed` at its questions.
async fn login(server: &TestServer, mut c: Command, email: &str, typed: &str) -> (Option<i32>, String, String) {
    let mut child = c.stdin(Stdio::piped()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(typed.as_bytes()).await.unwrap();
    drop(stdin);
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut said = String::new();
    while let Some(line) = lines.next_line().await.unwrap() {
        if line.trim().starts_with("TEST-") {
            match email {
                NOBODY => server.issuer().expire(line.trim()).await,
                email => server.issuer().approve(line.trim(), email).await,
            }
        }
        said.push_str(&line);
        said.push('\n');
    }
    let out = child.wait_with_output().await.unwrap();
    (out.status.code(), said, String::from_utf8_lossy(&out.stderr).into_owned())
}

fn kept(dir: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir.join("home/person.json")).unwrap()).unwrap()
}

/// The token kept, for the switchboard it is kept for.
fn token(dir: &Path) -> String {
    let text = std::fs::read_to_string(dir.join("home/person-cli.token")).unwrap();
    text.split_once(' ').unwrap().0.to_owned()
}

/// Sign `org.me` in without the page: the token as `harbor login` keeps it.
fn signed_in(org: &Org) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(home.join("person.json"), json!({"url": org.url(), "org": "acme", "person": "me"}).to_string())
        .unwrap();
    std::fs::write(home.join("person-cli.token"), format!("{} {}", org.me.token, org.url())).unwrap();
    dir
}

/// A runner that answers the next ask of its agent: with a step, then `pieces` as they are typed, then `reply`.
async fn answering(org: &Org, agent: &str, pieces: &[&str], reply: Value) -> tokio::task::JoinHandle<String> {
    let mut stream = org.runner.stream(None).await;
    let (runner, agent) = (org.runner.clone(), agent.to_owned());
    let pieces: Vec<String> = pieces.iter().map(|p| (*p).to_owned()).collect();
    tokio::spawn(async move {
        let asked = stream.until(|e| e["body"]["opens"][0]["assignee"] == agent.as_str()).await;
        let task = asked["body"]["opens"][0]["task"].as_str().unwrap().to_owned();
        let at = |what: &str| format!("/v1/tasks/{task}/{what}");
        runner.post(&at("start"), json!({"as": agent})).await.ok();
        let step = json!({"type": "tool_call", "id": "1", "title": "Read main.rs", "status": "pending"});
        runner.post(&at("steps"), json!({"as": agent, "step": step})).await.ok();
        for piece in pieces {
            runner.post(&at("deltas"), json!({"as": agent, "text": piece})).await.ok();
        }
        let mut body = json!({"as": agent, "closes": task});
        body.as_object_mut().unwrap().extend(reply.as_object().unwrap().clone());
        runner.post("/v1/messages", body).await.ok();
        asked["body"]["text"].as_str().unwrap().to_owned()
    })
}

#[tokio::test]
async fn someone_signs_in_and_out() {
    let server = TestServer::with_oidc().await;
    let org = server.org("acme").await;
    org.me.post("/v1/invites", json!({"email": "bob@example.test", "role": "member"})).await.ok();
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let line = ["login", "--url", org.url(), "--no-browser"];

    // Bob is new here, so he is asked what to be known by, and again when it is someone's already.
    let (code, said, err) = login(&server, harbor(dir, &line), "bob@example.test", "me\nbob\n").await;
    assert_eq!(code, Some(0), "{said}{err}");
    assert!(said.contains("is @me already") && said.contains("Signed in as @bob in acme"), "{said}");
    let secret = token(dir);
    assert!(!said.contains(&secret) && !kept(dir).to_string().contains(&secret), "the token is shown nowhere");
    let bob = Caller::new(org.url(), &secret);
    assert_eq!(bob.get("/v1/me").await.ok()["person"]["handle"], "bob");
    let (_, who, _) = run(harbor(dir, &["whoami"]), "").await;
    assert_eq!(who, format!("@bob in acme, at {}\n", org.url()));

    // Again is no second sign-in, and elsewhere is not a silent change of place.
    let (code, said, _) = run(harbor(dir, &line), "").await;
    assert!(code == Some(0) && said.contains("already signed in as @bob"), "{said}");
    let (code, _, err) = run(harbor(dir, &["login", "--url", "http://127.0.0.1:1"]), "").await;
    assert!(code == Some(1) && err.contains("harbor logout"), "{err}");

    let (code, said, err) = run(harbor(dir, &["logout"]), "").await;
    assert_eq!((code, said.as_str()), (Some(0), "Signed out.\n"), "{err}");
    assert_eq!(bob.get("/v1/me").await.status, 401);
    assert_eq!(std::fs::read_dir(dir.join("home")).unwrap().count(), 0, "nothing is left");
    let (code, _, err) = run(harbor(dir, &["whoami"]), "").await;
    assert!(code == Some(1) && err.contains("Run `harbor login`"), "{err}");
}

#[tokio::test]
async fn a_sign_in_that_no_longer_works_is_signed_in_over() {
    let server = TestServer::with_oidc().await;
    let org = server.org_signed_in("acme", "me@example.test").await;
    let dir = signed_in(&org);
    let dir = dir.path();
    let me = org.me.get("/v1/me").await.ok();
    org.me.post(&format!("/v1/tokens/{}/revoke", me["token"]["id"].as_str().unwrap()), json!({})).await.ok();
    let (code, _, err) = run(harbor(dir, &["agents"]), "").await;
    assert!(code == Some(1) && err.contains("Run `harbor login` again"), "{err}");

    let (code, said, err) =
        login(&server, harbor(dir, &["login", "--url", org.url(), "--no-browser"]), "me@example.test", "").await;
    assert_eq!(code, Some(0), "{said}{err}");
    Caller::new(org.url(), &token(dir)).get("/v1/me").await.ok();
}

/// Where no sign-in service is trusted, the invite link an admin made is the way in. It is typed.
#[tokio::test]
async fn an_invite_link_signs_someone_in_where_there_is_no_issuer() {
    let org = Org::new().await;
    let made = org.me.post("/v1/invites", json!({"email": "bob@example.test", "role": "member"})).await.ok();
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = format!("https://elsewhere.example/v1/sign-in#invite={}\n", made["code"].as_str().unwrap());
    let (code, _, err) = run(harbor(dir.path(), &["login", "--url", org.url()]), &elsewhere).await;
    assert!(code == Some(1) && err.contains("that invite is for https://elsewhere.example"), "{err}");
    let typed = format!("{}/v1/sign-in#invite={}\nbob\n", org.url(), made["code"].as_str().unwrap());
    let (code, said, err) = run(harbor(dir.path(), &["login", "--url", org.url()]), &typed).await;
    assert!(code == Some(0) && said.contains("Signed in as @bob"), "{said}{err}");
}

/// Harbor's site, as far as signing up goes. Anyone who shows it an ID token is `new@example.test`.
struct Site {
    server: TestServer,
    open: bool,
    /// It makes a space by itself for someone in no organization, and says so.
    spaces: bool,
    made: Mutex<Vec<Value>>,
    mailed: Mutex<Vec<Value>>,
}

async fn site(server: &TestServer, open: bool) -> (String, Arc<Site>) {
    site_that(server, open, false).await
}

async fn site_that(server: &TestServer, open: bool, spaces: bool) -> (String, Arc<Site>) {
    let it = Arc::new(Site { server: server.clone(), open, spaces, made: Mutex::default(), mailed: Mutex::default() });
    let app = Router::new()
        .route(
            "/api/config",
            get(|State(s): State<Arc<Site>>| async move {
                let mut config = json!({"switchboard_url": s.server.url(), "sign_up": s.open});
                if s.spaces {
                    config["spaces"] = true.into();
                }
                Json(config)
            }),
        )
        .route(
            "/api/orgs",
            get(|State(s): State<Arc<Site>>| async move {
                Json(json!({"email": "new@example.test", "orgs": *s.made.lock().unwrap()}))
            }),
        )
        .route(
            "/api/space",
            post(|State(s): State<Arc<Site>>| async move {
                let admin = s.server.admin();
                let made = admin.post("/v1/admin/orgs", json!({"slug": "new-1", "name": "New"})).await.ok();
                let id = made["id"].as_str().unwrap();
                let person = json!({"handle": "new", "name": "New", "email": "new@example.test"});
                admin.post(&format!("/v1/admin/orgs/{id}/people"), person).await.ok();
                let org = json!({"id": id, "slug": "new-1", "name": "New", "url": s.server.url()});
                s.made.lock().unwrap().push(org.clone());
                Json(org)
            }),
        )
        .route(
            "/api/organizations",
            post(|State(s): State<Arc<Site>>, Json(asked): Json<Value>| async move {
                let admin = s.server.admin();
                let made = admin.post("/v1/admin/orgs", json!({"slug": asked["slug"], "name": asked["name"]})).await;
                if made.status == 409 {
                    return (axum::http::StatusCode::CONFLICT, Json(json!({"message": "That address is taken."})));
                }
                let id = made.ok()["id"].as_str().unwrap().to_owned();
                let mut person = asked["person"].clone();
                person["email"] = "new@example.test".into();
                admin.post(&format!("/v1/admin/orgs/{id}/people"), person).await.ok();
                let org = json!({"id": id, "slug": asked["slug"], "name": asked["name"], "url": s.server.url()});
                s.made.lock().unwrap().push(org.clone());
                (axum::http::StatusCode::OK, Json(org))
            }),
        )
        .route(
            "/api/invites",
            post(|State(s): State<Arc<Site>>, Json(asked): Json<Value>| async move {
                s.mailed.lock().unwrap().push(asked);
                Json(json!({"mailed": true}))
            }),
        )
        .with_state(it.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, it)
}

#[tokio::test]
async fn someone_new_to_harbor_makes_their_organization() {
    let server = TestServer::with_oidc().await;
    server.org("acme").await;
    let (url, site) = site(&server, true).await;
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let to_site = |args: &[&str]| {
        let mut c = harbor(dir, args);
        c.env("HARBOR_SITE", &url);
        c
    };
    // Its short name is taken, so another is asked for. Enter alone takes the handle from the email.
    let (code, said, err) =
        login(&server, to_site(&["login", "--no-browser"]), "new@example.test", "Acme\nNew Person\n\nacme-2\n").await;
    assert_eq!(code, Some(0), "{said}{err}");
    assert!(said.contains("you are signed up") && said.contains("Signed in as @new in Acme"), "{said}");
    assert_eq!((&kept(dir)["org"], &kept(dir)["url"]), (&json!("acme-2"), &json!(server.url())));

    // Who they invite is mailed by the site, as from the app.
    let (_, said, err) = run(to_site(&["invite", "bob@example.test"]), "").await;
    assert!(said.contains("they are mailed how to join"), "{said}{err}");
    let mailed = site.mailed.lock().unwrap().clone();
    assert!(mailed[0]["organization"] == "acme-2" && mailed[0]["code"].as_str().unwrap().starts_with("harbor_i_"));

    // Next time there is one, and nothing is asked.
    run(to_site(&["logout"]), "").await;
    let (code, said, err) = login(&server, to_site(&["login", "--no-browser"]), "new@example.test", "").await;
    assert!(code == Some(0) && said.contains("Signed in as @new"), "{said}{err}");

    // An organization is asked for by its id, whatever it is called by then.
    let id = kept(dir)["org_id"].as_str().unwrap().to_owned();
    let bread = json!({"slug": "bread", "name": "Bread"});
    server.admin().post(&format!("/v1/admin/orgs/{id}/name"), bread).await.ok();
    site.made.lock().unwrap()[0]["slug"] = json!("bread");
    run(to_site(&["logout"]), "").await;
    let (code, said, err) =
        login(&server, to_site(&["login", "--no-browser", "--org", &id]), "new@example.test", "").await;
    assert!(code == Some(0) && said.contains("Signed in as @new"), "{said}{err}");
    assert_eq!((&kept(dir)["org"], &kept(dir)["org_id"]), (&json!("bread"), &json!(id)));
}

/// Where the site makes a space by itself nothing is asked, unless the command says what the organization is to be.
#[tokio::test]
async fn someone_new_is_given_a_space_and_asked_nothing_where_the_site_makes_them() {
    let server = TestServer::with_oidc().await;
    for (named, called) in
        [(&[][..], "new-1"), (&["--organization", "Bakery", "--name", "New", "--handle", "new"], "bakery")]
    {
        let (url, site) = site_that(&server, true, true).await;
        let dir = tempfile::tempdir().unwrap();
        let mut c = harbor(dir.path(), &[&["login", "--no-browser"], named].concat());
        c.env("HARBOR_SITE", &url);
        let (code, said, err) = login(&server, c, "new@example.test", "").await;
        assert!(code == Some(0) && said.contains("Signed in as @new"), "{said}{err}");
        assert_eq!(kept(dir.path())["org_id"], site.made.lock().unwrap()[0]["id"]);
        assert_eq!(kept(dir.path())["org"], called);
    }

    // Someone who says which one they mean is not put in a new one instead.
    let (url, site) = site_that(&server, true, true).await;
    let dir = tempfile::tempdir().unwrap();
    let mut c = harbor(dir.path(), &["login", "--no-browser", "--org", "acme"]);
    c.env("HARBOR_SITE", &url);
    let (code, _, err) = login(&server, c, "new@example.test", "").await;
    assert!(code == Some(1) && err.contains("is not in the space acme"), "{err}");
    assert!(site.made.lock().unwrap().is_empty());
}

#[tokio::test]
async fn nobody_signs_up_where_that_is_not_open() {
    let server = TestServer::with_oidc().await;
    let (url, site) = site(&server, false).await;
    let dir = tempfile::tempdir().unwrap();
    let mut c = harbor(dir.path(), &["login", "--no-browser"]);
    c.env("HARBOR_SITE", &url);
    let (code, said, err) = login(&server, c, "new@example.test", "").await;
    // Said before the page is, and in a script nothing waits for an answer.
    let (before, _) = said.split_once("/activate").unwrap();
    assert!(before.contains("invite-only") && before.contains("hello@harbor.town"), "{said}");
    assert!(code == Some(1) && !said.contains("Press Enter"), "{said}");
    assert!(err.contains("new@example.test is not in a space"), "{err}");
    assert!(err.contains("An admin of your space can invite") && err.contains("hello@harbor.town"), "{err}");
    assert!(site.made.lock().unwrap().is_empty());
}

/// Someone who was not invited is mailed nothing, so the code runs out on them. Only hosted Harbor by invitation says so.
#[tokio::test]
async fn a_code_that_ran_out_says_an_invite_may_be_missing_only_where_one_is_needed() {
    let server = TestServer::with_oidc().await;
    let dir = tempfile::tempdir().unwrap();
    let ran_out = async |args: &[&str], site: &str| {
        let mut c = harbor(dir.path(), args);
        c.env("HARBOR_SITE", site);
        let (code, said, err) = login(&server, c, NOBODY, "").await;
        assert_eq!(code, Some(1), "{said}{err}");
        (said, err)
    };
    let (_, err) = ran_out(&["login", "--no-browser"], &site(&server, false).await.0).await;
    assert!(err.contains("has probably not been invited") && err.contains("hello@harbor.town"), "{err}");
    assert!(err.contains("An admin of your space can invite"), "{err}");

    let open = site(&server, true).await.0;
    for args in [&["login", "--no-browser"][..], &["login", "--no-browser", "--url", server.url()]] {
        let (said, err) = ran_out(args, &open).await;
        assert_eq!(err, "harbor: nobody signed in before the code ran out; run `harbor login` again\n");
        assert!(!said.contains("invite") && !said.contains("hello@harbor.town"), "{said}");
    }
}

/// At a terminal the line about invites is not lost behind the browser: that opens once Enter is pressed. With sign-up
/// open, or `--no-browser`, nothing waits.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_waits_for_enter_before_the_browser_opens_where_an_invite_is_needed() {
    use std::io::{Read, Write};
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::fs::PermissionsExt;
    use std::ptr::null_mut;

    let server = TestServer::with_oidc().await;
    for (open, no_browser, waits) in [(false, false, true), (true, false, false), (false, true, false)] {
        let dir = tempfile::tempdir().unwrap();
        // Stands in for what opens a browser, and leaves the address it was given.
        let opened = dir.path().join("opened");
        for name in ["open", "xdg-open"] {
            let program = dir.path().join(name);
            std::fs::write(&program, format!("#!/bin/sh\necho \"$1\" >'{}'\n", opened.display())).unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let fifo = std::ffi::CString::new(opened.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);

        let (mut ours, mut theirs) = (0, 0);
        assert_eq!(unsafe { libc::openpty(&mut ours, &mut theirs, null_mut(), null_mut(), null_mut()) }, 0);
        let (ours, theirs) = unsafe { (OwnedFd::from_raw_fd(ours), OwnedFd::from_raw_fd(theirs)) };
        let mut c = harbor(dir.path(), if no_browser { &["login", "--no-browser"] } else { &["login"] });
        c.env("HARBOR_SITE", site(&server, open).await.0)
            .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
            .stdin(theirs.try_clone().unwrap())
            .stdout(theirs);
        let _running = c.spawn().unwrap();
        // It holds the terminal's other end, which is to close when the program ends.
        drop(c);

        let mut screen = std::fs::File::from(ours);
        let shows = tokio::task::spawn_blocking(move || {
            let mut said = String::new();
            let mut until = |screen: &mut std::fs::File, end: &str| {
                let mut some = [0; 1024];
                while !said.contains(end) {
                    let n = screen.read(&mut some).unwrap_or(0);
                    assert!(n > 0, "it ended with no {end:?}: {said}");
                    said.push_str(&String::from_utf8_lossy(&some[..n]));
                }
                said.clone()
            };
            if waits {
                let asked = until(&mut screen, "Press Enter");
                assert!(asked.contains("invite-only") && !asked.contains("TEST-"), "{asked}");
                screen.write_all(b"\n").unwrap();
            }
            until(&mut screen, "Waiting for you")
        });
        let said = shows.await.unwrap();
        assert_eq!((said.contains("Press Enter"), said.contains("invite-only")), (waits, !open), "{said}");
        if !no_browser {
            let page = tokio::task::spawn_blocking(move || std::fs::read_to_string(opened).unwrap()).await.unwrap();
            assert!(page.contains("/activate?user_code=TEST-"), "{page}");
        }
    }
}

#[tokio::test]
async fn ask_prints_the_answer_and_nothing_else() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let dir = signed_in(&org);
    let dir = dir.path();
    let answer = json!({"text": "It looks fine.\n"});

    let asked = answering(&org, &fox, &["It looks", " fine.\n"], answer.clone()).await;
    let (code, out, err) = run(harbor(dir, &["ask", "@fox", "is", "this", "--json", "ok?"]), "").await;
    assert_eq!((code, out.as_str(), err.as_str()), (Some(0), "It looks fine.\n", ""));
    assert_eq!(asked.await.unwrap(), "is this --json ok?", "what follows the agent's words is theirs");

    // What is piped in is the text, or goes with it.
    let asked = answering(&org, &fox, &[], answer.clone()).await;
    assert_eq!(run(harbor(dir, &["ask", "fox"]), "a diff\n").await.0, Some(0));
    assert_eq!(asked.await.unwrap(), "a diff\n");
    let asked = answering(&org, &fox, &[], answer.clone()).await;
    assert_eq!(run(harbor(dir, &["ask", "fox", "review", "this"]), "a diff\n").await.0, Some(0));
    assert_eq!(asked.await.unwrap(), "review this\n\na diff\n");

    // Something slow is waited for, and that is said: without it the question would be another one.
    let asked = answering(&org, &fox, &[], answer.clone()).await;
    let mut child = harbor(dir, &["ask", "fox", "why?"]).stdin(Stdio::piped()).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut said = BufReader::new(child.stderr.take().unwrap()).lines();
    let line = said.next_line().await.unwrap().unwrap();
    assert!(line.contains("waiting for the end of what is piped in"), "{line}");
    input.write_all(b"it broke").await.unwrap();
    drop(input);
    assert_eq!(asked.await.unwrap(), "why?\n\nit broke");
    assert!(child.wait().await.unwrap().success());
    // And not waited for where that is asked, though the pipe stays open.
    let asked = answering(&org, &fox, &[], answer.clone()).await;
    let mut child = harbor(dir, &["ask", "--no-input", "fox", "why?"]).stdin(Stdio::piped()).spawn().unwrap();
    let held = child.stdin.take();
    assert_eq!(asked.await.unwrap(), "why?");
    assert!(child.wait().await.unwrap().success());
    drop(held);

    let _asked = answering(&org, &fox, &[], answer).await;
    let (_, out, _) = run(harbor(dir, &["ask", "--json", "fox", "again"]), "").await;
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["body"]["text"], "It looks fine.\n");
}

#[tokio::test]
async fn an_ask_with_no_answer_fails_and_prints_none() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let dir = signed_in(&org);
    let dir = dir.path();
    let _turn = answering(&org, &fox, &[], json!({"text": "no key for claude", "failed": true})).await;
    let (code, out, err) = run(harbor(dir, &["ask", "fox", "hi"]), "").await;
    assert_eq!((code, out.as_str(), err.as_str()), (Some(1), "", "harbor: @fox could not answer: no key for claude\n"));
    let _turn = answering(&org, &fox, &[], json!({"text": "as far as", "stopped": true})).await;
    let (code, out, err) = run(harbor(dir, &["ask", "fox", "hi"]), "").await;
    assert_eq!((code, out.as_str()), (Some(1), "as far as\n"), "{err}");

    let (code, _, err) = run(harbor(dir, &["ask", "wolf", "hi"]), "").await;
    assert!(code == Some(1) && err.contains("There is @fox"), "{err}");
    assert!(run(harbor(dir, &["ask", "--loud", "fox", "hi"]), "").await.2.contains("has no --loud"));
    assert!(run(harbor(dir, &["ask", "fox"]), " \n").await.2.contains("the text is empty"));
}

#[tokio::test]
async fn an_ask_can_be_left_to_the_agent() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let dir = signed_in(&org);
    // By its id, which is as good as its handle anywhere.
    let (code, out, err) = run(harbor(dir.path(), &["ask", "--no-wait", &fox, "later"]), "").await;
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(org.task(out.trim()).await["state"], "open");
    let (_, out, _) = run(harbor(dir.path(), &["agents"]), "").await;
    assert_eq!(out, "@fox  away  local\n");
    let _here = org.runner.stream(None).await;
    let (_, out, _) = run(harbor(dir.path(), &["agents"]), "").await;
    assert_eq!(out, "@fox  asked  local\n");
}

/// Ctrl-C asks the agent to stop and waits for how far it got.
#[cfg(unix)]
#[tokio::test]
async fn ctrl_c_asks_the_agent_to_stop() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let dir = signed_in(&org);
    let mut stream = org.runner.stream(None).await;
    let child = harbor(dir.path(), &["ask", "fox", "hi"]).spawn().unwrap();
    let asked = stream.until(|e| e["body"]["opens"][0]["assignee"] == fox.as_str()).await;
    let task = asked["body"]["opens"][0]["task"].as_str().unwrap().to_owned();
    // The task is there, so its message was sent, and Ctrl-C has been listened for since before that.
    Command::new("kill").args(["-INT", &child.id().unwrap().to_string()]).status().await.unwrap();
    stream.until(|e| e["kind"] == "task.stop" && e["task"] == task.as_str()).await;
    org.runner.post("/v1/messages", json!({"as": fox, "closes": task, "text": "so far", "stopped": true})).await.ok();
    let out = child.wait_with_output().await.unwrap();
    assert_eq!((out.status.code(), String::from_utf8_lossy(&out.stdout).as_ref()), (Some(1), "so far\n"));
}

#[tokio::test]
async fn a_chat_asks_line_after_line() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let dir = signed_in(&org);
    let mut child = harbor(dir.path(), &["chat", "fox"]).stdin(Stdio::piped()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    for (said, pieces, reply) in [
        ("hello", vec!["Hi ", "there"], "Hi there"),
        // Its pieces were not all the answer, which is shown whole all the same.
        ("and again", vec!["Sti"], "Still here"),
    ] {
        let asked = answering(&org, &fox, &pieces, json!({"text": reply})).await;
        stdin.write_all(format!("{said}\n").as_bytes()).await.unwrap();
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some(reply));
        assert_eq!(asked.await.unwrap(), said);
    }
    drop(stdin);
    assert!(child.wait().await.unwrap().success());
}

/// An editor starts it in whatever folder is open, before anyone signed in: the folder decides nothing, and the chat
/// that failed works once they have signed in.
#[tokio::test]
async fn an_editor_talks_to_an_agent_as_whoever_is_signed_in() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let dir = signed_in(&org);
    let (home, away) = (dir.path().join("home"), dir.path().join("away"));
    std::fs::write(dir.path().join(".harbor.json"), r#"{"url": "http://127.0.0.1:1", "person_token": "t"}"#).unwrap();
    std::fs::rename(&home, &away).unwrap();
    let editor = |command: &mut Command| {
        let mut child = command.stdin(Stdio::piped()).spawn().unwrap();
        let (stdin, lines) = (child.stdin.take().unwrap(), BufReader::new(child.stdout.take().unwrap()).lines());
        (child, stdin, lines)
    };
    let chat = async |stdin: &mut ChildStdin, lines: &mut Lines<BufReader<ChildStdout>>| {
        stdin.write_all(b"{\"id\":1,\"method\":\"session/new\",\"params\":{}}\n").await.unwrap();
        let line = tokio::time::timeout(Duration::from_secs(20), lines.next_line()).await.expect("it went quiet");
        serde_json::from_str::<Value>(&line.unwrap().unwrap()).unwrap()
    };
    let (_open, mut stdin, mut lines) = editor(&mut harbor(dir.path(), &["acp", "--agent", &fox]));
    assert_eq!(chat(&mut stdin, &mut lines).await["error"]["message"], "you are not signed in. Run `harbor login`");
    std::fs::rename(&away, &home).unwrap();
    let with = |answer: Value| answer["result"]["configOptions"][0]["currentValue"].clone();
    assert_eq!(with(chat(&mut stdin, &mut lines).await), fox.as_str());

    // Told to use the folder's, it uses all of it: a token in the variable is never sent to an address from a file.
    let theirs = json!({"url": org.url(), "person_token": org.me.token, "agent": "fox"});
    std::fs::write(dir.path().join(".harbor.json"), theirs.to_string()).unwrap();
    let (_open, mut stdin, mut lines) = editor(harbor(dir.path(), &["acp", "--here"]).env("HARBOR_TOKEN", "another"));
    assert_eq!(with(chat(&mut stdin, &mut lines).await), fox.as_str());
}

/// A folder is anyone's, so what is typed in it goes where the person signed in, whatever a file there says. Not even
/// to another organization at the same address, whose token anyone can put in a file.
#[tokio::test]
async fn a_folder_does_not_say_where_what_is_typed_goes() {
    let server = TestServer::start().await;
    let (mine, theirs) = (server.org("mine").await, server.org("theirs").await);
    mine.agent("fox").await;
    theirs.agent("fox").await;
    let dir = signed_in(&mine);
    let dir = dir.path();
    std::fs::write(dir.join(".harbor.json"), json!({"url": theirs.url(), "person_token": theirs.me.token}).to_string())
        .unwrap();
    let ask = ["ask", "--no-wait", "fox", "secret"];
    let (code, task, err) = run(harbor(dir, &ask), "").await;
    assert!(code == Some(0) && err.contains("is not used"), "{err}");
    assert_eq!(mine.task(task.trim()).await["state"], "open");
    let (code, who, _) = run(harbor(dir, &["whoami", "--here"]), "").await;
    assert_eq!((code, who), (Some(0), format!("@me in theirs, at {}\n", theirs.url())), "asked for, it is used");
    let (code, _, err) = run(harbor(dir, &["agent", "owl", "--here"]), "").await;
    assert!(code == Some(1) && err.contains("straight after the command"), "never passed over: {err}");

    // Signed in nowhere, it is used, and that is said.
    run(harbor(dir, &["logout"]), "").await;
    let (_, who, err) = run(harbor(dir, &["whoami"]), "").await;
    assert!(who.contains("in theirs") && err.contains("as this folder's .harbor.json says"), "{who}{err}");
}

/// A script or a build server signs in to nothing: it is handed a token.
#[tokio::test]
async fn a_token_in_a_variable_is_enough() {
    let org = Org::new().await;
    org.agent("fox").await;
    let dir = tempfile::tempdir().unwrap();
    let with = |url: Option<&str>| {
        let mut c = harbor(dir.path(), &["whoami"]);
        c.env("HARBOR_TOKEN", &org.me.token);
        if let Some(url) = url {
            c.env("HARBOR_URL", url);
        }
        c
    };
    let (_, who, err) = run(with(Some(org.url())), "").await;
    assert_eq!(
        who,
        format!("@me in {}, at {}\n", org.me.get("/v1/me").await.ok()["org_name"].as_str().unwrap(), org.url()),
        "{err}"
    );
    assert!(run(with(None), "").await.2.contains("set HARBOR_URL too"));
    assert!(!dir.path().join("home").exists(), "nothing is kept");
}

/// The Mac's keychain gives a program what that program kept, wherever it runs. So an agent that runs `harbor` in its
/// sandbox, with a folder of settings it made itself, is refused before the keychain is asked.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn an_agent_is_not_given_its_persons_sign_in() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(home.join("person.json"), json!({"url": "http://127.0.0.1:1"}).to_string()).unwrap();
    // What tells a program it is in the sandbox, which the runner's own tests hold the whole profile to.
    let profile = format!("(version 1)(allow default)(deny file-read* (subpath \"{}\"))", harbor_sdk::secret::INSIDE);
    let empty = dir.path().join("empty");
    for (args, home) in [
        (&["whoami"][..], &home),
        (&["token", "new"], &home),
        (&["logout"], &home),
        // With nobody signed in there, it could otherwise put a sign-in of its own in the person's place.
        (&["login"], &empty),
        (&["logout"], &empty),
    ] {
        let mut c = Command::new("/usr/bin/sandbox-exec");
        c.args(["-p", &profile, env!("CARGO_BIN_EXE_harbor")])
            .args(args)
            .env("HARBOR_HOME", home)
            .env("HARBOR_SITE", "http://127.0.0.1:1")
            .env_remove("HARBOR_TOKEN_STORE")
            .env_remove("HARBOR_TOKEN")
            .current_dir(dir.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (code, said, err) = run(c, "").await;
        assert!(code == Some(1) && err.contains("inside the agents' sandbox"), "{args:?}: {said}{err}");
    }
}

/// Where a token went is written down with the sign-in, for a shell where `HARBOR_TOKEN_STORE` is not set. Set here to
/// a file, and then to nothing, which on a Mac would be the keychain.
#[tokio::test]
async fn a_token_is_looked_for_where_it_was_put() {
    let org = Org::new().await;
    let made = org.me.post("/v1/invites", json!({"email": "bob@example.test", "role": "member"})).await.ok();
    let dir = tempfile::tempdir().unwrap();
    let typed = format!("{}/v1/sign-in#invite={}\nbob\n", org.url(), made["code"].as_str().unwrap());
    run(harbor(dir.path(), &["login", "--url", org.url()]), &typed).await;
    let bob = Caller::new(org.url(), &token(dir.path()));
    for word in ["whoami", "logout"] {
        let mut c = harbor(dir.path(), &[word]);
        c.env_remove("HARBOR_TOKEN_STORE");
        let (code, said, err) = run(c, "").await;
        assert_eq!(code, Some(0), "{said}{err}");
    }
    assert_eq!(bob.get("/v1/me").await.status, 401);
    assert_eq!(std::fs::read_dir(dir.path().join("home")).unwrap().count(), 0);
}

/// `person.json` lost, there is still a token to revoke and forget.
#[tokio::test]
async fn signing_out_forgets_the_token_whatever_else_is_gone() {
    let org = Org::new().await;
    let dir = signed_in(&org);
    std::fs::remove_file(dir.path().join("home/person.json")).unwrap();
    let (code, said, err) = run(harbor(dir.path(), &["logout"]), "").await;
    assert_eq!((code, said.as_str()), (Some(0), "Signed out.\n"), "{err}");
    assert_eq!(org.me.get("/v1/me").await.status, 401);
    assert_eq!(run(harbor(dir.path(), &["logout"]), "").await.0, Some(1));
}

/// The words that came before `harbor login` work with it, in any folder.
#[tokio::test]
async fn an_agent_is_made_on_a_runner_of_ones_own() {
    let org = Org::new().await;
    let dir = signed_in(&org);
    let dir = dir.path();
    let make = |args: &'static [&'static str]| run(harbor(dir, args), "");
    let (code, said, err) = make(&["agent", "fox"]).await;
    assert_eq!((code, said.as_str()), (Some(0), "made agent @fox on runner `local`\n"), "{err}");
    org.me.post("/v1/runners", json!({"name": "desk"})).await.ok();
    let err = make(&["agent", "owl"]).await.2;
    assert!(err.contains("--runner") && err.contains("local") && err.contains("desk"), "{err}");
    assert!(make(&["agent", "owl", "--runner", "desk"]).await.1.contains("on runner `desk`"));
    assert!(make(&["rotate"]).await.2.contains("harbor logout"));
}

#[tokio::test]
async fn a_group_is_made_spoken_in_read_and_left() {
    let org = Org::new().await;
    let (fox, _owl) = (org.agent("fox").await, org.agent("owl").await);
    let (bob, _) = org.person("bob").await;
    let dir = signed_in(&org);
    let dir = dir.path();
    let go = |args: &'static [&'static str]| run(harbor(dir, args), "");

    assert_eq!(go(&["group", "new", "launch", "@fox", "bob"]).await.1, "made group launch\n");
    // A slip in one name changes nothing.
    assert!(go(&["group", "add", "launch", "owl", "nobody"]).await.2.contains("no one here is called @nobody"));
    let (_, said, _) = go(&["groups"]).await;
    assert!(said.starts_with("launch  ") && said.contains("@bob") && !said.contains("@owl"), "{said}");
    assert_eq!(go(&["group", "add", "launch", "owl"]).await.1, "@owl is in launch\n");
    assert_eq!(go(&["group", "remove", "launch", "owl"]).await.1, "@owl is out of launch\n");

    // Only those named are asked, and an ask can be waited for there too.
    let (code, _, err) = go(&["say", "launch", "good", "morning"]).await;
    assert_eq!((code, err.as_str()), (Some(0), ""), "nobody was asked");
    let (_, _, err) = go(&["say", "launch", "@fox,", "look?"]).await;
    assert!(err.contains("@fox is asked"), "{err}");
    let _turn = answering(&org, &fox, &[], json!({"text": "Done."})).await;
    let (code, said, err) = go(&["ask", "--in", "launch", "fox", "now"]).await;
    assert_eq!((code, said.as_str()), (Some(0), "Done.\n"), "{err}");

    let (_, said, _) = go(&["log", "launch", "--last", "2"]).await;
    let lines: Vec<_> = said.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!((lines.len(), lines[1], lines[3]), (4, "now", "Done."), "{said}");
    assert!(lines[2].starts_with("@fox · "), "{said}");
    let read_by_bob = bob.get("/v1/conversations").await.ok();
    assert_eq!(read_by_bob["conversations"][0]["title"], "launch", "it was said where Bob reads it");

    assert_eq!(go(&["group", "leave", "launch"]).await.1, "you left launch\n");
    assert!(go(&["groups"]).await.2.contains("You are in no groups"));
}

#[tokio::test]
async fn what_was_said_between_two_is_read_past_a_turn_of_many_steps() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let dir = signed_in(&org);
    let dir = dir.path();
    assert!(run(harbor(dir, &["log", "fox"]), "").await.2.contains("nothing was said with @fox"));
    let task = org.ask(&fox, "first").await;
    org.runner.post(&format!("/v1/tasks/{task}/start"), json!({"as": fox})).await.ok();
    for _ in 0..210 {
        let step = json!({"as": fox, "step": {"type": "tool_call_update", "id": "1", "status": "completed"}});
        org.runner.post(&format!("/v1/tasks/{task}/steps"), step).await.ok();
    }
    org.runner.post("/v1/messages", json!({"as": fox, "closes": task, "text": "last"})).await.ok();
    let (_, said, _) = run(harbor(dir, &["log", "@fox", "--json"]), "").await;
    let texts: Vec<_> =
        said.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()["body"]["text"].clone()).collect();
    assert_eq!(texts, ["first", "last"]);
}

#[tokio::test]
async fn an_answer_is_passed_on() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    let dir = signed_in(&org);
    let task = org.ask(&fox, "tidy up").await;
    assert_eq!(run(harbor(dir.path(), &["answer", &task, "ask-1", "once"]), "").await.1, "answered\n");
    let heard = org.log().await.into_iter().find(|e| e["kind"] == "task.answer").unwrap();
    assert_eq!((&heard["task"], &heard["body"]), (&json!(task), &json!({"ask": "ask-1", "option": "once"})));
}

#[tokio::test]
async fn an_agent_is_stopped_by_its_name() {
    let org = Org::new().await;
    let fox = org.agent("fox").await;
    // On the test's runner fox takes asks from its owner alone, so what is not mine here is asked by another agent.
    let owl = org.agent("owl").await;
    let dir = signed_in(&org);
    let stop = |args: &'static [&'static str]| run(harbor(dir.path(), args), "");
    let tasks = [org.ask(&fox, "one").await, org.ask(&fox, "two").await];
    let group = org.me.post("/v1/conversations", json!({"title": "g", "members": [fox, owl]})).await.ok();
    let asked = json!({"as": owl, "conversation": group["conversation"], "to": [fox], "text": "three"});
    let theirs =
        org.runner.post("/v1/messages", asked).await.ok()["body"]["opens"][0]["task"].as_str().unwrap().to_owned();

    // One was asked already, and does not keep the other from it.
    org.me.post(&format!("/v1/tasks/{}/stop", tasks[0]), json!({})).await.ok();
    let (code, said, err) = stop(&["stop", "fox"]).await;
    assert_eq!(code, Some(0), "{said}{err}");
    assert!(
        said.starts_with("asked @fox to stop\n") && said.contains("goes on with 1 that others asked for"),
        "{said}"
    );
    assert!(!org.task(&tasks[1]).await["stop_seq"].is_null());
    assert!(org.task(&theirs).await["stop_seq"].is_null(), "it is not mine to stop unasked");
    // By its id, which is not taken for a task's.
    let by_id = run(harbor(dir.path(), &["stop", &fox, "--all"]), "").await;
    assert_eq!(by_id.1, "asked @fox to stop\n");
    assert!(!org.task(&theirs).await["stop_seq"].is_null());
    assert_eq!(stop(&["stop", "fox", "--all"]).await.1, "@fox was asked to stop already\n");
}

#[tokio::test]
async fn what_is_said_goes_to_someone_who_is_here() {
    let org = Org::new().await;
    let (_, bob) = org.person("bob").await;
    let dir = signed_in(&org);
    let dir = dir.path();
    let go = |args: &'static [&'static str]| run(harbor(dir, args), "");
    assert_eq!(go(&["say", "me", "the", "keys"]).await.0, Some(0));
    assert!(go(&["log", "me"]).await.1.contains("the keys"), "a note to oneself is read back");
    // A pipe that stays open is not waited for where that is asked.
    let mut child = harbor(dir, &["say", "--no-input", "bob", "hi"]).stdin(Stdio::piped()).spawn().unwrap();
    let held = child.stdin.take();
    assert!(child.wait().await.unwrap().success());
    drop(held);
    org.me.post(&format!("/v1/people/{bob}/remove"), json!({})).await.ok();
    for args in [&["say", "bob", "hi"][..], &["group", "new", "g", "bob"]] {
        let (code, _, err) = run(harbor(dir, args), "").await;
        assert!(code == Some(1) && err.contains("@bob was removed"), "{err}");
    }
    assert!(go(&["log", "bob"]).await.1.contains("hi"), "what was said is still there");
}

/// Without a number, all that is new is shown.
#[tokio::test]
async fn all_that_is_unread_is_shown() {
    let org = Org::new().await;
    let (bob, _) = org.person("bob").await;
    let dir = signed_in(&org);
    for n in 0..25 {
        bob.post("/v1/messages", json!({"to": [org.me_id], "text": format!("n{n}")})).await.ok();
    }
    let count = |said: String| said.lines().filter(|l| l.starts_with('n')).count();
    assert_eq!(count(run(harbor(dir.path(), &["log", "bob"]), "").await.1), 25);
    assert_eq!(count(run(harbor(dir.path(), &["log", "bob", "--last", "3"]), "").await.1), 3);
}

#[tokio::test]
async fn a_computer_is_added_by_a_line_and_removed() {
    let org = Org::new().await;
    org.agent("fox").await;
    let dir = signed_in(&org);
    let dir = dir.path();
    let go = |args: &'static [&'static str]| run(harbor(dir, args), "");
    let (_, line, err) = go(&["computer", "add", "shed"]).await;
    let code = line.split_whitespace().find(|w| w.starts_with("harbor_e_")).unwrap_or_else(|| panic!("{line}{err}"));
    assert!(line.contains(&format!("| sh -s -- --url {} --code {code}", org.url())), "{line}");
    let (_, said, _) = go(&["computers"]).await;
    assert!(said.contains("local  away  @me") && said.contains("@fox") && said.contains("shed  waiting"), "{said}");

    Caller::new(org.url(), "").post("/v1/enrol", json!({"code": code})).await.ok();
    assert!(go(&["computers"]).await.1.contains("shed  away  @me  no agents"));
    assert_eq!(go(&["computer", "remove", "shed"]).await.0, Some(0));
    assert!(!go(&["computers"]).await.1.contains("shed"));
    // One that has not come yet is taken back.
    let (_, made, _) = go(&["computer", "add", "barn", "--json"]).await;
    let made: Value = serde_json::from_str(&made).unwrap();
    assert_eq!(go(&["computer", "remove", "barn"]).await.0, Some(0));
    assert_eq!(Caller::new(org.url(), "").post("/v1/enrol", json!({"code": made["code"]})).await.status, 404);
}

#[tokio::test]
async fn an_account_is_deleted_only_once_its_name_is_typed() {
    let org = Org::new().await;
    let (bob, _) = org.person("bob").await;
    let dir = signed_in(&org);
    let home = dir.path().join("home");
    std::fs::write(home.join("person.json"), json!({"url": org.url(), "org": "acme", "person": "bob"}).to_string())
        .unwrap();
    std::fs::write(home.join("person-cli.token"), format!("{} {}", bob.token, org.url())).unwrap();
    let delete = |typed: &'static str| run(harbor(dir.path(), &["account", "delete"]), typed);
    let (code, _, err) = delete("yes\n").await;
    assert!(code == Some(1) && err.contains("nothing was deleted"), "{err}");
    bob.get("/v1/me").await.ok();
    let (code, said, err) = delete("bob\n").await;
    assert!(code == Some(0) && said.ends_with("Deleted.\n"), "{said}{err}");
    assert_eq!(bob.get("/v1/me").await.status, 401);
    assert_eq!(std::fs::read_dir(home).unwrap().count(), 0);
}

/// Harbor's site as a trial finds it: the first time no computer is ready, then it runs, and it ends when it is told to.
/// Gives its address, what it says, and the token of the runner it lends.
async fn trial_site(server: &TestServer) -> (String, Arc<Mutex<(Value, Vec<String>)>>, String) {
    type Trial = Arc<Mutex<(Value, Vec<String>)>>;
    let admin = server.admin();
    let org = admin.post("/v1/admin/orgs", json!({"slug": "trial-1", "name": "Harbor trial"})).await.ok();
    let at = |what: &str| format!("/v1/admin/orgs/{}/{what}", org["id"].as_str().unwrap());
    let guest = json!({"handle": "guest-1", "name": "Guest", "email": "new@example.test"});
    let person = admin.post(&at("people"), guest).await.ok();
    let runner = admin.post(&at("runners"), json!({"name": "cloud", "owner": person["id"]})).await.ok();
    let stands = json!({
        "next": "talk", "opening": "Here it is.", "say": "Lots of time left.\u{1b}[2J", "runner": runner["id"],
        "organization": {"id": org["id"], "url": server.url()},
        "agent": {"handles": ["harbor", "harbor-2"], "name": "Harbor", "harness": "opencode", "model": "anthropic/claude-haiku-5-5"},
    });
    let it: Trial = Arc::new(Mutex::new((stands, Vec::new())));
    let config =
        json!({"switchboard_url": server.url(), "sign_up": false, "trial": {"open": true, "say": "Have a go."}});
    let switchboard = server.url().to_owned();
    let bearer = |h: &axum::http::HeaderMap| h["authorization"].to_str().unwrap().to_owned();
    let app = Router::new()
        .route("/api/config", get(async || Json(config)))
        .route(
            "/api/trial",
            get(|State(s): State<Trial>| async move { Json(s.lock().unwrap().0.clone()) }).post(
                move |State(s): State<Trial>, h: axum::http::HeaderMap| async move {
                    if let Some(token) = bearer(&h).strip_prefix("Bearer harbor_p_") {
                        let me = harbor_sdk::Client::new(&switchboard, &format!("harbor_p_{token}"), None);
                        if me.get("/v1/me").await.is_err() {
                            return (axum::http::StatusCode::UNAUTHORIZED, Json(Value::Null));
                        }
                    }
                    let mut s = s.lock().unwrap();
                    s.1.push(bearer(&h));
                    if s.1.len() <= 2 {
                        let mut waits = s.0.clone();
                        (waits["next"], waits["say"]) = (json!("wait"), json!("One moment."));
                        return (axum::http::StatusCode::OK, Json(waits));
                    }
                    (axum::http::StatusCode::OK, Json(s.0.clone()))
                },
            ),
        )
        .with_state(it.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, it, runner["token"].as_str().unwrap().to_owned())
}

/// Whoever paid is asked at their terminal for a key of theirs, of the provider they pick. It is not shown, only their
/// computer can read it, and their agent goes on with what the site says goes with it. They are not asked again then.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn who_paid_for_a_trial_picks_a_provider_and_gives_a_key() {
    use harbor_sdk::sealed::{Lock, for_key};
    use std::io::{Read, Write};
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::ptr::null_mut;

    let server = TestServer::with_oidc().await;
    let (url, site, runner) = trial_site(&server).await;
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let tries = || {
        let mut c = harbor(dir, &["try", "--no-browser"]);
        c.env("HARBOR_SITE", &url);
        c
    };
    let (code, said, err) = login(&server, tries(), "new@example.test", "").await;
    assert_eq!(code, Some(0), "{said}{err}");
    site.lock().unwrap().0["keys"] = json!({
        "say": "Whose key?", "later": "Later, then.",
        "choices": [
            {"title": "Claude", "key": "ANTHROPIC_API_KEY", "harness": "claude"},
            {"title": "A later one", "key": "WHO_KNOWS_KEY", "harness": "later"},
            {"title": "OpenRouter", "key": "OPENROUTER_API_KEY", "harness": "opencode", "model": "openrouter/some/model"},
        ],
    });
    let lock = Lock::new().unwrap();
    let computer = harbor_sdk::testing::Caller::new(server.url(), &runner);
    let mut stream = computer.stream_with_lock(&lock).await;
    let me = harbor_sdk::Client::new(server.url(), &token(dir), None);
    let agent = async || {
        let all = me.get("/v1/directory").await.unwrap()["actors"].as_array().unwrap().clone();
        let a = all.into_iter().find(|a| a["kind"] == "agent").unwrap();
        (a["harness"].clone(), a["model"].clone())
    };

    // At a terminal, which is read on a thread of its own.
    let terminal = || {
        let (mut ours, mut theirs) = (0, 0);
        assert_eq!(unsafe { libc::openpty(&mut ours, &mut theirs, null_mut(), null_mut(), null_mut()) }, 0);
        let (ours, theirs) = unsafe { (OwnedFd::from_raw_fd(ours), OwnedFd::from_raw_fd(theirs)) };
        let mut c = tries();
        c.stdin(theirs.try_clone().unwrap()).stderr(theirs.try_clone().unwrap()).stdout(theirs);
        let child = c.spawn().unwrap();
        drop(c);
        let keys = std::fs::File::from(ours);
        let mut screen = keys.try_clone().unwrap();
        let (tell, shown) = tokio::sync::mpsc::unbounded_channel();
        std::thread::spawn(move || {
            let mut some = [0; 1024];
            while let Ok(n @ 1..) = screen.read(&mut some) {
                let _ = tell.send(String::from_utf8_lossy(&some[..n]).into_owned());
            }
        });
        (child, keys, shown)
    };
    async fn until(shown: &mut tokio::sync::mpsc::UnboundedReceiver<String>, said: &mut String, end: &str) {
        while !said.contains(end) {
            said.push_str(&shown.recv().await.unwrap_or_else(|| panic!("it ended with no {end:?}: {said}")));
        }
    }

    // Later is an answer, and nothing is sent.
    let (_child, mut keys, mut shown) = terminal();
    let mut said = String::new();
    until(&mut shown, &mut said, "Enter for later").await;
    assert!(said.contains("1  Claude") && said.contains("2  OpenRouter") && !said.contains("A later one"), "{said}");
    keys.write_all(b"\n").unwrap();
    until(&mut shown, &mut said, "Later, then.").await;
    assert_eq!(agent().await, (json!("opencode"), json!("anthropic/claude-haiku-5-5")));

    // So they are asked the next time.
    let (_child, mut keys, mut shown) = terminal();
    let mut said = String::new();
    until(&mut shown, &mut said, "Enter for later").await;
    keys.write_all(b"7\n").unwrap();
    until(&mut shown, &mut said, "from 1 to 2").await;
    keys.write_all(b"2\n").unwrap();
    until(&mut shown, &mut said, "Paste your OpenRouter API key").await;
    // Copied with the lines around it: nothing of it is a message to the agent.
    keys.write_all(b"\nsk-or-mine\n\n").unwrap();
    let e = stream.until(|e| e["kind"] == "runner.key").await;
    let its = computer.get("/v1/me").await.ok()["runner"].as_str().unwrap().to_owned();
    let sealed = e["body"]["sealed"].as_str().unwrap();
    assert_eq!(lock.open(sealed, &for_key(&its, "OPENROUTER_API_KEY")).unwrap(), "sk-or-mine");
    let path = format!("/v1/runner-keys/{}", e["body"]["id"].as_str().unwrap());
    computer.post(&path, json!({"name": "OPENROUTER_API_KEY", "set_there": []})).await.ok();
    until(&mut shown, &mut said, "@harbor runs on OpenRouter from now on").await;
    assert!(!said.contains("sk-or-mine"), "{said}");
    assert_eq!(agent().await, (json!("opencode"), json!("openrouter/some/model")));
    until(&mut shown, &mut said, "your key.\r\n\r\n> ").await;

    // And not any more.
    let (_child, mut keys, mut shown) = terminal();
    let mut said = String::new();
    until(&mut shown, &mut said, "Talking to @harbor").await;
    until(&mut shown, &mut said, "\n> ").await;
    keys.write_all(b"\x04").unwrap();
    while let Some(more) = shown.recv().await {
        said.push_str(&more);
    }
    assert!(!said.contains("Whose key?"), "{said}");
}

#[tokio::test]
async fn a_stranger_tries_harbor_and_their_agent_is_there_the_next_time() {
    let server = TestServer::with_oidc().await;
    let (url, site, _) = trial_site(&server).await;
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let tries = || {
        let mut c = harbor(dir, &["try", "--no-browser"]);
        c.env("HARBOR_SITE", &url);
        c
    };
    let (code, said, err) = login(&server, tries(), "new@example.test", "").await;
    assert_eq!(code, Some(0), "{said}{err}");
    // Their page is the trial's, and not the one for who was invited.
    assert!(said.contains("&trial") && !said.contains("invite"), "{said}");
    // The words are the site's, without what would do something to a terminal.
    for words in ["Have a go.", "One moment.", "Here it is.", "Lots of time left.[2J"] {
        assert_eq!(said.matches(words).count(), 1, "{words}: {said}");
    }
    assert_eq!(kept(dir)["person"], "guest-1");
    let agents = async || {
        let me = harbor_sdk::Client::new(server.url(), &token(dir), None);
        let all = me.get("/v1/directory").await.unwrap()["actors"].as_array().unwrap().clone();
        all.into_iter().filter(|a| a["kind"] == "agent").collect::<Vec<_>>()
    };
    let one = agents().await;
    assert_eq!(
        (one.len(), &one[0]["harness"], &one[0]["runner"]),
        (1, &json!("opencode"), &site.lock().unwrap().0["runner"])
    );

    // Again: nobody signs in, and there is no second agent.
    let (code, said, err) = run(tries(), "").await;
    assert!(code == Some(0) && said.contains("Here it is.") && !said.contains("TEST-"), "{said}{err}");
    assert_eq!(agents().await, one);

    // It waits for the computer with the sign-in it kept, which outlasts the ID token.
    let bearers = site.lock().unwrap().1.clone();
    assert!(!bearers[0].contains("harbor_p_"), "{bearers:?}");
    assert!(bearers.len() >= 3 && bearers[1..].iter().all(|b| b.starts_with("Bearer harbor_p_")), "{bearers:?}");

    // A sign-in that has ended is made again, and leads to the same agent.
    let me = harbor_sdk::Client::new(server.url(), &token(dir), None);
    me.post("/v1/tokens/revoke-all", &json!({})).await.unwrap();
    let (code, said, err) = login(&server, tries(), "new@example.test", "").await;
    assert!(code == Some(0) && said.contains("Your sign-in has ended") && said.contains("Here it is."), "{said}{err}");
    assert_eq!(agents().await, one);

    // While they sit at the prompt their time runs out, and that ends it.
    let mut child = tries().stdin(Stdio::piped()).spawn().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    while !lines.next_line().await.unwrap().expect("it goes on").contains("time left") {}
    let says = |next: &str, say: &str| {
        let mut s = site.lock().unwrap();
        (s.0["next"], s.0["say"]) = (json!(next), json!(say));
    };
    says("talk", "Little time left.");
    while !lines.next_line().await.unwrap().expect("it goes on").contains("Little time left.") {}
    says("over", "That was it.");
    let mut rest = String::new();
    while let Some(line) = lines.next_line().await.unwrap() {
        rest.push_str(&line);
    }
    assert!(rest.contains("That was it."), "{rest}");
    assert!(child.wait().await.unwrap().success());

    // Once their organization is deleted their sign-in is no good. They hear how it stands, and do not sign in to it.
    let me = harbor_sdk::Client::new(server.url(), &token(dir), None);
    me.post("/v1/tokens/revoke-all", &json!({})).await.unwrap();
    let (code, said, err) = login(&server, tries(), "new@example.test", "").await;
    assert!(code == Some(0) && said.ends_with("That was it.\n"), "{said}{err}");
    // A later site may tell it to do what it does not know.
    says("dance", "There is more now.");
    let (code, _, err) = login(&server, tries(), "new@example.test", "").await;
    assert!(code == Some(1) && err.contains("There is more now.") && err.contains("harbor update"), "{err}");
}

#[tokio::test]
async fn a_trial_is_for_someone_new_and_only_where_it_is_open() {
    let server = TestServer::with_oidc().await;
    let (url, _) = site(&server, true).await;
    let dir = tempfile::tempdir().unwrap();
    let mut c = harbor(dir.path(), &["try"]);
    c.env("HARBOR_SITE", &url);
    let (code, said, err) = run(c, "").await;
    assert!(code == Some(1) && err.contains("not open right now") && !said.contains("TEST-"), "{said}{err}");

    let org = server.org("acme").await;
    let dir = signed_in(&org);
    let already = async || {
        let (code, _, err) = run(harbor(dir.path(), &["try"]), "").await;
        assert!(code == Some(1) && err.contains("already, as @me in acme"), "{err}");
    };
    already().await;
    // Also where it is their site that says they have none.
    let file = dir.path().join("home/person.json");
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    saved["site"] = url.into();
    std::fs::write(&file, saved.to_string()).unwrap();
    already().await;
}

/// `harbor key set`: what is typed reaches the one computer that can read it, and only its answer makes the command say so.
#[tokio::test]
async fn a_key_is_sent_to_a_computer_sealed() {
    use harbor_sdk::sealed::{Lock, for_key};
    let org = Org::new().await;
    let dir = signed_in(&org);
    let set = ["key", "set", "claude"];
    let (code, _, err) = run(harbor(dir.path(), &set), "sk-mine\n").await;
    assert_eq!(code, Some(1));
    assert!(err.contains("local is not connected"), "{err}");

    let lock = Lock::new().unwrap();
    let mut stream = org.runner.stream_with_lock(&lock).await;
    let (_, _, err) = run(harbor(dir.path(), &set), "\n").await;
    assert!(err.contains("no key was given"), "{err}");
    for (answer, code, said) in [
        (json!({"name": "ANTHROPIC_API_KEY"}), 0, "take it up at their next task"),
        (
            json!({"name": "ANTHROPIC_API_KEY", "set_there": ["claude", "opencode"]}),
            0,
            "started with a key for claude and opencode",
        ),
        (json!({"error": "my disk is full"}), 1, "my disk is full"),
    ] {
        let (ran, ()) = tokio::join!(run(harbor(dir.path(), &set), "sk-mine\n"), async {
            let e = stream.until(|e| e["kind"] == "runner.key").await;
            assert!(!e.to_string().contains("sk-mine"), "{e}");
            let sealed = e["body"]["sealed"].as_str().unwrap();
            assert_eq!(lock.open(sealed, &for_key(&org.runner_id, "ANTHROPIC_API_KEY")).unwrap(), "sk-mine");
            let path = format!("/v1/runner-keys/{}", e["body"]["id"].as_str().unwrap());
            org.runner.post(&path, answer.clone()).await.ok();
        });
        assert_eq!(ran.0, Some(code), "{ran:?}");
        assert!(format!("{}{}", ran.1, ran.2).contains(said), "{ran:?}");
        assert!(!format!("{}{}", ran.1, ran.2).contains("sk-mine"));
    }

    // A key typed where its name belongs goes nowhere, and is not said back.
    for words in [["key", "set", "gsk_secret"], ["key", "remove", "gsk_secret"]] {
        let (code, out, err) = run(harbor(dir.path(), &words), "\n").await;
        assert_eq!(code, Some(1));
        assert!(err.contains("not the name of a key") && !format!("{out}{err}").contains("gsk_secret"), "{err}");
    }

    drop(stream);
    let _old = org.runner.stream(None).await;
    let (_, _, err) = run(harbor(dir.path(), &set), "sk-mine\n").await;
    assert!(err.contains("too old to be sent a key"), "{err}");
}

/// A module that is an extension too: at `/mcp` it has a tool, for whoever has the key. It takes no token, and its one
/// setting and one row are on its screen.
async fn outside() -> String {
    let mcp = async |headers: axum::http::HeaderMap, Json(b): Json<Value>| {
        if headers.get("authorization").is_none_or(|a| a != "Bearer sk-mine") {
            return Err(axum::http::StatusCode::UNAUTHORIZED);
        }
        let result = match b["method"].as_str().unwrap() {
            "initialize" => json!({"protocolVersion": "2025-06-18", "serverInfo": {"name": "Stock room"}}),
            "tools/list" => {
                json!({"tools": [{"name": "find_part", "description": "Find a part.\nMore.", "inputSchema": {"type": "object"}}]})
            }
            _ => Value::Null,
        };
        Ok(Json(json!({"jsonrpc": "2.0", "id": b["id"], "result": result})))
    };
    let about = async || Json(json!({"title": "Notes", "asks": ["speak", "read"]}));
    let screen = async |Json(b): Json<Value>| {
        let rows = match b["action"].as_str() {
            Some(_) => json!([]),
            None => {
                json!([{"id": "n1", "title": "Ann likes tea", "actions": [{"id": "forget", "title": "Forget", "asks": true}]}])
            }
        };
        let tone = b["settings"]["tone"].as_str().unwrap_or("plain");
        Json(json!({"blocks": [
            {"type": "field", "setting": "tone", "title": "Tone", "value": tone},
            {"type": "text", "text": format!("screen {}", b["at"].as_str().unwrap_or("one"))},
            {"type": "list", "id": "notes", "title": "Notes", "empty": "None.", "rows": rows},
        ]}))
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/mcp", post(mcp))
        .route("/v1/about", get(about))
        .route("/v1/added", post(async || axum::http::StatusCode::FORBIDDEN))
        .route("/v1/screen", post(screen))
        .route("/v1/act", post(screen));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    origin
}

/// `harbor identity`: who an agent is, read and changed by its owner, as in the app.
#[tokio::test]
async fn who_an_agent_is_is_read_and_changed() {
    let org = TestServer::start().await.org("acme").await;
    let fox = org.agent("fox").await;
    let dir = signed_in(&org);
    let said = async |args: &[&str], typed: &str, code: i32| {
        let (ran, out, err) = run(harbor(dir.path(), args), typed).await;
        assert_eq!(ran, Some(code), "{args:?}: {out}{err}");
        (out, err)
    };
    said(&["identity", "fox", "Runs", "the shop."], "", 0).await;
    assert_eq!(said(&["identity", "@fox"], "", 0).await.0, "Runs the shop.\n");
    said(&["identity", "fox", "-"], "# Fox\n\nRuns the stock room.\n", 0).await;
    assert_eq!(said(&["identity", "fox"], "", 0).await.0, "# Fox\n\nRuns the stock room.\n");
    // Its runner is given the same.
    let startup = org.runner.get(&format!("/v1/agents/{fox}/startup")).await.ok();
    assert_eq!(startup["instructions"], "# Fox\n\nRuns the stock room.");

    // A flag is a slip, and no identity, unless it is said to be a text.
    for slip in ["--help", "--json", "-h"] {
        said(&["identity", "fox", slip], "", 1).await;
    }
    assert!(said(&["identity", "fox"], "", 0).await.0.contains("stock room"));
    said(&["identity", "fox", "--", "- Is brief.", "Runs the stock room."], "", 0).await;
    assert_eq!(said(&["identity", "fox"], "", 0).await.0, "- Is brief. Runs the stock room.\n");

    // A pipe with nothing in it is a slip, and an empty text is meant.
    said(&["identity", "fox", "-"], "", 1).await;
    assert!(said(&["identity", "fox"], "", 0).await.0.contains("stock room"));
    said(&["identity", "fox", ""], "", 0).await;
    assert!(said(&["identity", "fox"], "", 0).await.1.contains("none yet"));
    said(&["identity", "nobody"], "", 1).await;
}

/// `harbor connection`: an extension with a key and a module are added, switched on and used, as in the app.
#[tokio::test]
async fn what_agents_are_given_from_outside_is_added_switched_on_and_used() {
    let origin = outside().await;
    let org = TestServer::calling(&origin).await.org("acme").await;
    org.agent("fox").await;
    let dir = signed_in(&org);
    let said = async |args: &[&str], typed: &str, code: i32| {
        let (ran, out, err) = run(harbor(dir.path(), args), typed).await;
        assert_eq!(ran, Some(code), "{args:?}: {out}{err}");
        assert!(!format!("{out}{err}").contains("sk-mine"), "{args:?}: {out}{err}");
        format!("{out}{err}")
    };
    let mcp = format!("{origin}/mcp");
    assert!(said(&["connections"], "", 0).await.contains("There are none here yet"));
    said(&["connection", "add", "extension", "stock", &mcp], "", 1).await;
    let added = said(&["connection", "add", "extension", "stock", &mcp, "--key"], "sk-mine\n", 0).await;
    assert!(added.contains("find_part  Find a part.\n") && added.contains("added stock"), "{added}");

    let add = ["connection", "add", "module", "notes", &origin];
    assert!(said(&add, "", 1).await.contains("--yes agrees"), "nobody was asked");
    let added = said(&[&add[..], &["--yes"]].concat(), "", 0).await;
    assert!(added.contains("may read the conversations") && added.contains("harbor_s_"), "{added}");

    said(&["connection", "on", "stock", "@fox"], "", 0).await;
    said(&["connection", "on", "notes", "fox"], "", 0).await;
    let all = said(&["connections"], "", 0).await;
    assert!(all.contains("stock  extension  Stock room  on for @fox"), "{all}");
    said(&["connection", "set", "notes", "fox", "tone", "dry"], "", 0).await;
    let screen = said(&["connection", "show", "notes", "fox", "--at", "a b&c"], "", 0).await;
    assert!(screen.contains("Tone: dry") && screen.contains("screen a b&c"), "{screen}");
    assert!(screen.contains("Forget (cannot be taken back): press notes n1 forget --at 'a b&c'"), "{screen}");
    // `true` is a word in a field, and a setting the screen does not have is none.
    said(&["connection", "set", "notes", "fox", "tone", "true"], "", 0).await;
    assert!(said(&["connection", "show", "notes", "fox"], "", 0).await.contains("Tone: true"));
    said(&["connection", "set", "notes", "fox", "tome", "dry"], "", 1).await;
    let press = ["connection", "press", "notes", "fox", "notes", "n1", "forget"];
    assert!(said(&press, "", 1).await.contains("nothing was done"));
    let after = said(&[&press[..], &["--yes"]].concat(), "", 0).await;
    assert!(after.contains("None.") && !after.contains("tea"), "{after}");

    said(&["connection", "off", "stock", "fox"], "", 0).await;
    said(&["connection", "refresh", "notes"], "", 0).await;
    said(&["connection", "remove", "stock"], "", 0).await;
    assert!(!said(&["connections"], "", 0).await.contains("stock"));
}
