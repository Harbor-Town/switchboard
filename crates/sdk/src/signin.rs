//! Signing a person in from a terminal, for every program that does: `harbor runner login`, which makes a runner of theirs with
//! it, and `harbor login`, which keeps it.
//!
//! It shows a short code and a page of the switchboard's sign-in service to type it into, in any browser on any machine,
//! and waits (OAuth's device grant). The ID token that comes back is shown to the switchboard for a token of its own.

use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::Client;

/// The site hosted Harbor's sign-in and sign-up go through.
pub const SITE: &str = "https://harbor.town";

/// Where to ask for an invite to hosted Harbor. It says nothing of a switchboard of someone's own.
pub const ASK_US: &str = "hello@harbor.town";

/// Who can let someone in to hosted Harbor while it is by invitation, for someone who is in no organization there.
pub fn who_invites() -> String {
    format!("An admin of your space can invite that email. If you are not in one yet, ask us for an invite at {ASK_US}")
}

/// Whether a switchboard turned someone away because nobody there has invited their email, and not for another reason
/// that has advice of its own (they were removed, say).
pub fn not_invited(why: &str) -> bool {
    why.contains("no invite is open")
}

/// What it means where a sign-in has nothing of its own to say.
pub const REFUSED: &str = "the sign-in was refused in the browser";

/// What a sign-in is for, in the words shown to whoever is signing in.
pub struct For {
    /// How the line that shows the page begins: "To sign this runner in".
    pub what: &'static str,
    /// The command to run again if the code runs out.
    pub again: &'static str,
    /// What to do where the switchboard has no sign-in service.
    pub otherwise: &'static str,
    /// Which of the sign-in pages is meant, where the site has more than one: a word it finds in the address. '' for the
    /// usual one.
    pub page: &'static str,
    /// What it means that the page turned them away.
    pub refused: &'static str,
}

/// Send a request, and give the status and the JSON that came back whatever the status was.
pub async fn answer(r: reqwest::RequestBuilder, whom: &str) -> Result<(u16, Value)> {
    let a = r.send().await.with_context(|| format!("could not reach {whom}"))?;
    let status = a.status().as_u16();
    Ok((status, plain(a.json().await.unwrap_or(Value::Null))))
}

/// An answer whose words can be shown in a terminal.
fn plain(v: Value) -> Value {
    match v {
        Value::String(s) => Value::String(crate::shown(&s)),
        Value::Array(all) => Value::Array(all.into_iter().map(plain).collect()),
        Value::Object(all) => Value::Object(all.into_iter().map(|(k, v)| (k, plain(v))).collect()),
        v => v,
    }
}

/// What a site said was wrong, if it said anything.
pub fn said(body: &Value) -> Option<&str> {
    body["message"].as_str().or(body["statusMessage"].as_str()).filter(|s| !s.is_empty())
}

/// A space the site made: an organization of one, which it named itself.
#[derive(Clone, Debug, serde::Deserialize)]
pub struct Space {
    pub id: String,
    pub slug: String,
    pub name: String,
    /// Where its switchboard is.
    pub url: String,
}

/// Why there is none.
#[derive(Debug)]
pub struct NoSpace {
    /// A sentence to show.
    pub why: String,
    /// Signing in again may well give one.
    pub again: bool,
}

/// Have the site make a space for whoever this ID token is for, who is in no organization. They are asked nothing.
/// Someone who has one is given that one, so where the answer is lost or cut short it is asked for again a few times:
/// ending there would cost them another mailed code.
pub async fn space(http: &reqwest::Client, site: &str, id_token: &str) -> std::result::Result<Space, NoSpace> {
    let (began, mut waits) = (Instant::now(), [0, 1, 3, 6].into_iter());
    loop {
        let request = http.post(format!("{site}/api/space")).bearer_auth(id_token).timeout(Duration::from_secs(20));
        let asked = answer(request, "Harbor").await;
        let why = match asked {
            Ok((200..=299, body)) => match serde_json::from_value::<Space>(body) {
                Ok(space) if !space.id.is_empty() && !space.url.is_empty() => return Ok(space),
                _ => "Harbor did not say where your space is.".to_owned(),
            },
            Ok((401, _)) => return Err(NoSpace { why: "That sign-in has run out.".to_owned(), again: true }),
            Ok((status @ 300..=499, body)) => {
                let why = said(&body).map_or_else(|| format!("Harbor could not set you up ({status})."), str::to_owned);
                return Err(NoSpace { why, again: false });
            }
            Ok((status, _)) => format!("Harbor could not set you up just now ({status})."),
            Err(e) => format!("{e:#}."),
        };
        // A site that takes long to say nothing is not asked all the times one that says so at once is.
        let more = waits.next().filter(|_| began.elapsed() < Duration::from_secs(20));
        let Some(wait) = more else { return Err(NoSpace { why, again: true }) };
        tokio::time::sleep(Duration::from_secs(wait)).await;
    }
}

/// Whether this address is hosted Harbor's own.
pub fn is_harbors(url: &str) -> bool {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.trim_end_matches('.').to_owned()))
        .is_some_and(|h| h == "harbor.town" || h.ends_with(".harbor.town"))
}

/// The site of this switchboard, if it is hosted Harbor's: `switchboard.dev.harbor.town` is dev's, and its site is
/// `dev.harbor.town`.
pub fn site_of(switchboard: &str) -> Option<String> {
    let url = reqwest::Url::parse(switchboard).ok().filter(|u| u.scheme() == "https" && is_harbors(switchboard))?;
    let site = url.host_str()?.trim_end_matches('.').strip_prefix("switchboard.").map(|host| format!("https://{host}"));
    Some(site.filter(|site| is_harbors(site)).unwrap_or_else(|| SITE.to_owned()))
}

/// Whether this site may be shown who signs in at this switchboard: hosted Harbor's sign-ins are for Harbor's site alone.
/// The site is Harbor's unless whoever types the command has set another.
pub fn site_may_ask(site: &str, switchboard: &str) -> Result<()> {
    if is_harbors(switchboard) && !(is_harbors(site) && site.starts_with("https://")) {
        bail!("{site} sends people to {switchboard}, which is not its to do. Nothing was sent. Check HARBOR_SITE");
    }
    Ok(())
}

/// Whether this switchboard is hosted Harbor's while that is by invitation. Where its site does not say, it is taken
/// not to be, and the sign-in goes on with nothing said of invites.
pub async fn by_invitation(http: &reqwest::Client, url: &str) -> bool {
    let Some(site) = site_of(url) else { return false };
    let asked = http.get(format!("{site}/api/config")).timeout(Duration::from_secs(5));
    answer(asked, "Harbor").await.is_ok_and(|(_, config)| closed(&config))
}

/// Whether the site says, in its `/api/config`, that nobody signs up there.
fn closed(config: &Value) -> bool {
    config["sign_up"] == false
}

/// Whether a switchboard that is not hosted Harbor's sends people to sign in at hosted Harbor, by any of these addresses.
/// The ID token that comes back goes to the switchboard that asked, and hosted Harbor's would let it in there as whoever
/// signed in: whoever signs people in stops here. The app asks this too.
pub fn asks_for_harbors(switchboard: &str, places: &[&str]) -> bool {
    let theirs = is_harbors(switchboard) && reqwest::Url::parse(switchboard).is_ok_and(|u| u.scheme() == "https");
    !theirs && places.iter().any(|p| is_harbors(p))
}

fn meant_for(switchboard: &str, places: &[&str]) -> Result<()> {
    if asks_for_harbors(switchboard, places) {
        bail!(
            "{switchboard} asked you to sign in with your account on harbor.town, which is not its to ask for: it could then sign in there as you. Nothing was sent. Leave out --url to sign in to Harbor itself"
        );
    }
    Ok(())
}

fn open_in_browser(url: &str) {
    // The address comes from the sign-in service. Only a web page is opened, and nothing a shell would read as more.
    if !(url.starts_with("https://") || url.starts_with("http://"))
        || url
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || (cfg!(target_os = "windows") && "\"|<>^%".contains(c)))
    {
        return;
    }
    let (program, args): (&str, &[&str]) = if cfg!(target_os = "macos") {
        ("open", &[])
    } else if cfg!(target_os = "windows") {
        // No shell, to which the `&` between two parts of an address would end the command.
        ("rundll32", &["url.dll,FileProtocolHandler"])
    } else {
        ("xdg-open", &[])
    };
    let _ = std::process::Command::new(program)
        .args(args)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// Sign a person in through the switchboard's sign-in service, from a terminal. Gives the ID token that says who
/// they are.
///
/// `invited_only`: this is hosted Harbor while it is by invitation. Its page answers any email alike, so someone who was
/// not invited learns it here: before the page opens, and again if no one signs in.
pub async fn who(
    http: &reqwest::Client,
    url: &str,
    no_browser: bool,
    purpose: &For,
    invited_only: bool,
) -> Result<String> {
    let (status, how) = answer(http.get(format!("{url}/v1/sign-in")), "the switchboard").await?;
    if status != 200 {
        bail!("{url} did not say how it signs people in ({status}); is that a switchboard's address?");
    }
    let (Some(issuer), Some(client_id)) = (how["oidc"]["issuer"].as_str(), how["oidc"]["client_id"].as_str()) else {
        bail!(
            "this switchboard has no sign-in service, so there is nothing to sign in to from here. {}",
            purpose.otherwise
        );
    };
    let (status, found) = answer(
        http.get(format!("{}/.well-known/openid-configuration", issuer.trim_end_matches('/'))),
        "the sign-in service",
    )
    .await?;
    let (Some(device), Some(token)) =
        (found["device_authorization_endpoint"].as_str(), found["token_endpoint"].as_str())
    else {
        bail!(
            "the sign-in service at {issuer} does not sign people in from a terminal ({status}, and no device authorization endpoint)"
        );
    };
    meant_for(url, &[issuer, device, token])?;
    let opens = !no_browser && std::io::stdout().is_terminal();
    if invited_only {
        println!(
            "Harbor is invite-only for now. To sign in, use the email that was invited.\nNo invite yet? Ask for one at {ASK_US}\n"
        );
        // Asked before there is a code, which lasts only minutes.
        if opens && std::io::stdin().is_terminal() {
            print!("Press Enter to sign in in your browser, or Ctrl-C to stop: ");
            std::io::stdout().flush()?;
            if std::io::stdin().read_line(&mut String::new())? == 0 {
                println!();
                bail!("the sign-in was stopped");
            }
            println!();
        }
    }
    let (status, asked) = answer(
        http.post(device).form(&[("client_id", client_id), ("scope", "openid email profile")]),
        "the sign-in service",
    )
    .await?;
    let (Some(device_code), Some(user_code), Some(page)) =
        (asked["device_code"].as_str(), asked["user_code"].as_str(), asked["verification_uri"].as_str())
    else {
        bail!(
            "the sign-in service would not start a sign-in from a terminal ({status} {}). Its app for Harbor must allow the device code grant",
            asked["error_description"].as_str().or(asked["error"].as_str()).unwrap_or_default()
        );
    };
    let mut whole = asked["verification_uri_complete"].as_str().unwrap_or(page).to_owned();
    if !purpose.page.is_empty() {
        whole = format!("{whole}{}{}", if whole.contains('?') { '&' } else { '?' }, purpose.page);
    }
    let whole = whole.as_str();
    meant_for(url, &[page, whole])?;
    println!(
        "{}, open\n\n  {whole}\n\nin a browser, on this machine or any other, and check that it shows the code\n\n  {user_code}\n",
        purpose.what
    );
    if opens {
        open_in_browser(whole);
    }
    println!("Waiting for you to sign in there...");
    let mut pause = Duration::from_secs(asked["interval"].as_u64().unwrap_or(5).max(1));
    let until = Instant::now() + Duration::from_secs(asked["expires_in"].as_u64().unwrap_or(600));
    loop {
        tokio::time::sleep(pause).await;
        let form = [
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ("device_code", device_code),
            ("client_id", client_id),
        ];
        let (status, got) = answer(http.post(token).form(&form), "the sign-in service").await?;
        if let Some(id_token) = got["id_token"].as_str() {
            return Ok(id_token.to_owned());
        }
        match got["error"].as_str().unwrap_or_default() {
            "authorization_pending" if Instant::now() < until => {}
            "slow_down" if Instant::now() < until => pause += Duration::from_secs(5),
            "access_denied" => bail!("{}", purpose.refused),
            "authorization_pending" | "slow_down" | "expired_token" if invited_only => bail!(
                "nobody signed in before the code ran out. If no mail came, that email has probably not been invited to Harbor. {}. If it came, run `{}` again",
                who_invites(),
                purpose.again
            ),
            "authorization_pending" | "slow_down" | "expired_token" => {
                bail!("nobody signed in before the code ran out; run `{}` again", purpose.again)
            }
            other => bail!(
                "the sign-in service refused: {status} {other} {}",
                got["error_description"].as_str().unwrap_or_default()
            ),
        }
    }
}

/// What this machine calls itself.
pub fn machine() -> String {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0 {
            let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
            let name = String::from_utf8_lossy(&buf[..end]);
            let name = name.trim_end_matches(".local").trim_end_matches(".lan");
            if !name.is_empty() {
                return name.to_owned();
            }
        }
    }
    std::env::var("COMPUTERNAME").ok().filter(|n| !n.is_empty()).unwrap_or("runner".into())
}

/// What a switchboard said to an ID token.
pub enum Answer {
    /// Signed in: the whole answer, with the `token`.
    In(Value),
    /// The email is known to several orgs, by these slugs, and none was named.
    WhichOrg(Vec<String>),
    /// Someone new, who must say what to be known by in this org. `taken`: the handle they gave is someone else's.
    Handle { org: String, taken: bool },
    /// Anything else: the status, and why.
    Refused(u16, String),
}

/// Show the switchboard an ID token, or an invite's code in `asked`, for a token of its own. `org` is the slug of the org meant, if one is; `asked` is
/// whatever else to say (`label`, `days`, `handle`, `invite`). An ID token is not spent by an answer that asks for more.
pub async fn sign_in(
    http: &reqwest::Client,
    url: &str,
    id_token: Option<&str>,
    org: Option<&str>,
    mut asked: Value,
) -> Result<Answer> {
    if let Some(id_token) = id_token {
        asked["id_token"] = json!(id_token);
    }
    let mut chosen = false;
    loop {
        let (status, a) = answer(http.post(format!("{url}/v1/sign-in")).json(&asked), "the switchboard").await?;
        let orgs = || a["orgs"].as_array().into_iter().flatten();
        let slugs = || orgs().filter_map(|o| o["slug"].as_str()).map(str::to_owned).collect::<Vec<_>>();
        match (status, a["needs"].as_str()) {
            (200..=299, _) => {
                let slug = a["org_slug"].as_str().unwrap_or_default();
                if let Some(meant) = org.filter(|meant| !crate::means(meant, &a["org"], &a["org_slug"])) {
                    let (token, id) = (a["token"].as_str().unwrap_or_default(), a["id"].as_str().unwrap_or_default());
                    let _ = Client::new(url, token, None).post(&format!("/v1/tokens/{id}/revoke"), &json!({})).await;
                    bail!("you are in {slug}, not {meant}");
                }
                return Ok(Answer::In(a));
            }
            (409, Some("org")) if !chosen => {
                let Some(meant) = org else { return Ok(Answer::WhichOrg(slugs())) };
                // By its id, or by the name someone typed.
                let found = crate::meant(orgs(), "slug", meant).and_then(|o| o["id"].as_str());
                asked["org"] = json!(found.with_context(|| {
                    format!("you are not in a space called {meant}; you are in: {}", slugs().join(", "))
                })?);
                chosen = true;
            }
            (_, Some("handle")) => {
                let name = a["org_name"].as_str().or(a["org_slug"].as_str()).unwrap_or("this space");
                return Ok(Answer::Handle { org: name.to_owned(), taken: status == 409 });
            }
            _ => return Ok(Answer::Refused(status, a["error"].as_str().unwrap_or_default().to_owned())),
        }
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// A site that gives these answers to whoever asks for a space, one after the other, and then none.
    async fn site(answers: &'static [(u16, &'static str)]) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let at = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", at.local_addr().unwrap());
        tokio::spawn(async move {
            for (status, body) in answers {
                let (mut to, _) = at.accept().await.unwrap();
                let _ = to.read(&mut [0u8; 4096]).await;
                let head =
                    format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
                to.write_all(format!("{head}{body}").as_bytes()).await.unwrap();
            }
        });
        url
    }

    #[rstest]
    #[case::lost_once(&[(502, ""), (200, r#"{"id":"s","slug":"ann","name":"Ann","url":"u"}"#)], Ok("s"))]
    #[case::cut_short_once(&[(200, ""), (200, r#"{"id":"s","slug":"ann","name":"Ann","url":"u"}"#)], Ok("s"))]
    #[case::refused(&[(429, r#"{"message":"Not today."}"#)], Err(("Not today.", false)))]
    #[case::refused_without_a_word(&[(403, r#"{"message":""}"#)], Err(("Harbor could not set you up (403).", false)))]
    #[case::too_late(&[(401, "")], Err(("That sign-in has run out.", true)))]
    #[tokio::test]
    async fn a_space_is_asked_for_again_when_its_answer_is_lost_and_not_when_it_is_refused(
        #[case] answers: &'static [(u16, &'static str)],
        #[case] comes: std::result::Result<&str, (&str, bool)>,
    ) {
        let got = space(&crate::tls::client(), &site(answers).await, "token").await;
        assert_eq!(got.as_ref().map(|s| s.id.as_str()).map_err(|n| (n.why.as_str(), n.again)), comes);
    }

    #[rstest]
    #[case("https://harbor.town", "https://switchboard.harbor.town", true)]
    #[case("http://127.0.0.1:3000", "http://127.0.0.1:4600", true)]
    #[case("https://harbor.town.evil.test", "https://switchboard.harbor.town", false)]
    #[case("http://harbor.town", "https://switchboard.harbor.town", false)]
    fn only_harbors_site_hears_who_signs_in_to_harbor(#[case] site: &str, #[case] at: &str, #[case] may: bool) {
        assert_eq!(site_may_ask(site, at).is_ok(), may);
    }

    #[rstest]
    #[case::hosted("https://switchboard.harbor.town", Some("https://harbor.town"))]
    #[case::dev("https://switchboard.dev.harbor.town", Some("https://dev.harbor.town"))]
    #[case::however_it_is_typed("Https://Switchboard.Dev.Harbor.Town./", Some("https://dev.harbor.town"))]
    #[case::by_another_name("https://sb.harbor.town", Some("https://harbor.town"))]
    #[case::ones_own("https://switchboard.example", None)]
    #[case::one_that_only_looks_it("https://switchboard.harbor.town.evil.test", None)]
    #[case::one_anyone_on_the_way_can_be("http://switchboard.harbor.town", None)]
    fn a_switchboard_of_harbors_has_the_site_beside_it(#[case] switchboard: &str, #[case] site: Option<&str>) {
        assert_eq!(site_of(switchboard).as_deref(), site);
    }

    #[rstest]
    #[case::hosted("https://switchboard.harbor.town", "https://id.harbor.town", true)]
    #[case::hosted_however_it_is_typed("Https://Switchboard.Harbor.Town", "https://id.harbor.town", true)]
    #[case::ones_own("https://sb.example", "https://id.example", true)]
    #[case::someone_elses_asking_for_harbors("https://sb.example", "https://id.harbor.town", false)]
    #[case::however_it_is_written("https://sb.example", "https://ID.Harbor.Town./device", false)]
    #[case::one_that_only_looks_it("https://harbor.town.evil.test", "https://id.harbor.town", false)]
    #[case::one_anyone_on_the_way_can_be("http://switchboard.harbor.town", "https://id.harbor.town", false)]
    fn a_switchboard_asks_for_a_sign_in_that_is_its_to_ask_for(
        #[case] switchboard: &str,
        #[case] place: &str,
        #[case] good: bool,
    ) {
        assert_eq!(meant_for(switchboard, &["https://other.example", place]).is_ok(), good);
    }

    #[rstest]
    #[case::closed(json!({"sign_up": false}), true)]
    #[case::open(json!({"sign_up": true}), false)]
    #[case::not_said(json!({}), false)]
    #[case::not_an_answer(Value::Null, false)]
    fn sign_up_is_closed_only_where_the_site_says_so(#[case] config: Value, #[case] is: bool) {
        assert_eq!(closed(&config), is);
    }

    #[test]
    fn what_a_server_says_does_nothing_to_the_terminal() {
        let said = plain(json!({"orgs": [{"name": "a\u{1b}]0;t\u{7}b\r\n\tc\u{9b}31m", "n": 1}]}));
        assert_eq!(said, json!({"orgs": [{"name": "a]0;tb\n\tc31m", "n": 1}]}));
    }
}
