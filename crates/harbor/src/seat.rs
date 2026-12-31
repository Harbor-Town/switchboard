//! Who `harbor` acts as. `harbor login` signs a person in and keeps it: the token in this machine's keychain, or a file
//! only its owner can read, and who and where it is for in `person.json` beside the runner's settings, where an agent
//! in the sandbox cannot look. `harbor init`'s `.harbor.json`, for a switchboard being developed on, is the other way.

use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use harbor_sdk::secret::{self, Kept};
use harbor_sdk::signin::{
    Answer, For, answer, by_invitation, machine, not_invited, sign_in, site_may_ask, who, who_invites,
};
use harbor_sdk::{Client, Error, settings, shown};
use serde_json::{Value, json};

use crate::person::{take, take_flag};

/// The site hosted Harbor's sign-in and sign-up go through. A test names its own in `HARBOR_SITE`.
pub use harbor_sdk::signin::SITE;
pub const LOCAL: &str = ".harbor.json";

const FOR_PERSON: For =
    For { what: "To sign in", again: "harbor login", otherwise: "", page: "", refused: harbor_sdk::signin::REFUSED };

fn file() -> PathBuf {
    settings::dir().join("person.json")
}

/// Where a new token goes. The Harbor app keeps its own as `person`, and neither signs the other out.
fn place() -> Kept {
    secret::place("person-cli", &settings::dir())
}

/// Harbor's site, for a switchboard that is hosted Harbor's however someone signed in to it: it mails invites, and
/// forgets the sign-in of an account that is deleted.
fn site_of(url: &str) -> Value {
    if harbor_sdk::signin::is_harbors(url) && url.starts_with("https://") { SITE.into() } else { Value::Null }
}

/// Harbor's site, what it says of itself, and where its switchboard is.
pub async fn hosted(http: &reqwest::Client) -> Result<(String, Value, String)> {
    let site = std::env::var("HARBOR_SITE").unwrap_or_else(|_| SITE.into()).trim_end_matches('/').to_owned();
    let (status, config) = answer(http.get(format!("{site}/api/config")), "Harbor").await?;
    let at = config["switchboard_url"]
        .as_str()
        .with_context(|| format!("{site} did not say where its switchboard is ({status})"))?
        .trim_end_matches('/')
        .to_owned();
    site_may_ask(&site, &at)?;
    Ok((site, config, at))
}

/// Where the token of this sign-in is: the place written down with it, since `HARBOR_TOKEN_STORE` may have been set for
/// the sign-in and not be now.
fn kept(saved: &Value) -> Kept {
    serde_json::from_value(saved["token"].clone()).unwrap_or_else(|_| place())
}

/// What `harbor login` kept, if someone is signed in: `url`, `org`, `person`, `token_id`, and the token itself as
/// `person_token`, as `.harbor.json` has it.
pub fn signed_in() -> Result<Option<Value>> {
    let mut saved = harbor_sdk::read_saved(&file());
    let Some(url) = saved["url"].as_str() else { return Ok(None) };
    let Some(token) = kept(&saved).load_for(url).context("could not read who is signed in")? else { return Ok(None) };
    // A site that somebody else wrote there would be shown the token.
    if saved["site"].as_str().is_none_or(|site| site_may_ask(site, url).is_err()) {
        saved["site"] = site_of(url);
    }
    saved["person_token"] = token.into();
    Ok(Some(saved))
}

/// A token handed over in a variable, for a script or a build server, as the editor connection takes one.
fn handed() -> Result<Option<Value>> {
    let given = |name: &str| std::env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    let Some(token) = given("HARBOR_TOKEN") else { return Ok(None) };
    let url = given("HARBOR_URL").context("HARBOR_TOKEN is set, so set HARBOR_URL too: the switchboard it is for")?;
    let url = address(&url);
    Ok(Some(json!({"url": url, "person_token": token, "site": site_of(&url)})))
}

/// The person at this computer: whoever `HARBOR_TOKEN` is, else whoever is signed in.
pub fn person() -> Result<Option<Value>> {
    handed()?.map_or_else(signed_in, |h| Ok(Some(h)))
}

/// Who to act as: `HARBOR_TOKEN`, else whoever is signed in, else this folder's `.harbor.json`. With `here`, the
/// folder's. True if it is the folder's.
///
/// A folder can come from anyone, and an agent can write in its own. So for someone signed in, a `.harbor.json` never
/// decides where what they type goes unless they say so, with `--here`.
pub fn seat(here: bool) -> Result<(Value, bool)> {
    let local = std::path::Path::new(LOCAL);
    if !here && let Some(person) = person()? {
        if local.exists() {
            eprintln!("(this folder's {LOCAL} is not used; `harbor <command> --here` uses it)");
        }
        return Ok((person, false));
    }
    let text = match std::fs::read_to_string(local) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && here => bail!("there is no {LOCAL} in this folder"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!("you are not signed in. Run `harbor login`"),
        Err(e) => return Err(e).context(LOCAL),
    };
    let saved: Value = serde_json::from_str(&text).context(LOCAL)?;
    eprintln!("(as this folder's {LOCAL} says, at {})", shown(saved["url"].as_str().unwrap_or("?")));
    Ok((saved, true))
}

/// A client for whoever `seat` says.
pub fn client(here: bool) -> Result<Client> {
    let (saved, folders) = seat(here)?;
    let text = |key: &str| saved[key].as_str().unwrap_or_default();
    let from = folders.then(|| (PathBuf::from(LOCAL), "person_token"));
    Ok(Client::new(text("url"), text("person_token"), from))
}

/// A question at the terminal, or in a script a line of standard input. Enter alone takes `default`.
pub fn ask(question: &str, default: &str) -> Result<String> {
    let hint = if default.is_empty() { String::new() } else { format!(" [{default}]") };
    loop {
        print!("{question}{hint}: ");
        std::io::stdout().flush()?;
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line)? == 0 {
            println!();
            bail!("nothing was typed for \"{question}\"");
        }
        match line.trim() {
            "" if default.is_empty() => {}
            "" => return Ok(default.to_owned()),
            said => return Ok(said.to_owned()),
        }
    }
}

/// One of these, by its number or its name.
fn choose(slugs: &[String]) -> Result<String> {
    println!("You are in more than one organization:");
    for (n, slug) in slugs.iter().enumerate() {
        println!("  {}  {slug}", n + 1);
    }
    loop {
        let said = ask("Which one", "")?;
        let by_number = said.parse::<usize>().ok().and_then(|n| slugs.get(n.checked_sub(1)?));
        if let Some(slug) = slugs.iter().find(|s| **s == said).or(by_number) {
            return Ok(slug.clone());
        }
        println!("Type its number, 1 to {}.", slugs.len());
    }
}

/// What is typed, made into what a handle or an organization's address can be.
fn plain(text: &str, most: usize) -> String {
    let mut out = String::new();
    for c in text.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').chars().take(most).collect::<String>().trim_matches('-').to_owned()
}

fn mailbox_handle(email: &str) -> String {
    plain(email.split(['@', '+']).next().unwrap_or_default(), 32)
}

/// What a new person can say in the command, to be asked nothing.
struct New {
    organization: Option<String>,
    name: Option<String>,
    handle: Option<String>,
}

/// Have Harbor's site make a space for someone in no organization, which is an organization of one. The site chooses
/// what it is called, and gives someone who has one that same one. Gives its id and where its switchboard is.
async fn space(http: &reqwest::Client, site: &str, id_token: &str) -> Result<(String, String)> {
    let (status, said) = answer(http.post(format!("{site}/api/space")).bearer_auth(id_token), "Harbor")
        .await
        .context("run `harbor login` again")?;
    match (status, said["id"].as_str(), said["url"].as_str()) {
        (200..=299, Some(id), Some(url)) => Ok((id.to_owned(), url.to_owned())),
        _ => {
            let why = said["message"].as_str().or(said["statusMessage"].as_str()).unwrap_or_default();
            bail!("Harbor could not set you up: {status} {why}. Run `harbor login` again")
        }
    }
}

/// Make an organization at Harbor's site for someone in none. Gives its slug and where its switchboard is.
async fn make(http: &reqwest::Client, site: &str, id_token: &str, email: &str, new: &New) -> Result<(String, String)> {
    println!("\n{email} is new to Harbor. Your organization is where you, your agents and anyone you invite talk.");
    let given = |said: &Option<String>, question: &str, default: &str| match said {
        Some(said) => Ok(said.clone()),
        None => ask(question, default),
    };
    let organization = given(&new.organization, "Name your organization", "")?;
    let name = given(&new.name, "Your name", "")?;
    let mut handle = given(&new.handle, "Your handle, which others mention you by", &mailbox_handle(email))?;
    let mut slug = plain(&organization, 63);
    loop {
        if slug.is_empty() {
            slug = ask("Its short name, in a-z, 0-9 and dashes", "")?;
        }
        let body = json!({"name": organization, "slug": slug, "person": {"name": name, "handle": handle.trim_start_matches('@')}});
        let (status, said) =
            answer(http.post(format!("{site}/api/organizations")).bearer_auth(id_token).json(&body), "Harbor")
                .await
                .context("if it was made all the same, `harbor login` will find it")?;
        let why = said["message"].as_str().or(said["statusMessage"].as_str()).unwrap_or_default();
        match status {
            200..=299 => {
                let (Some(slug), Some(url)) = (said["slug"].as_str(), said["url"].as_str()) else {
                    bail!("Harbor made it but did not say where it is. Run `harbor login` again to find it");
                };
                return Ok((slug.to_owned(), url.to_owned()));
            }
            409 => {
                println!("There is an organization called {slug} already.");
                slug = ask("Another short name, in a-z, 0-9 and dashes", "")?;
            }
            400 | 422 if new.handle.is_none() && why.to_lowercase().contains("handle") => {
                println!("{why}");
                handle = ask("Your handle", "")?;
            }
            _ => bail!("Harbor did not make the organization: {status} {why}"),
        }
    }
}

/// Keep what the organization and the person are called now, and the organization's id, from what the switchboard says of whoever is signed in.
fn keep_name(me: &Value) -> Result<()> {
    let Ok(kept) = std::fs::read_to_string(file()) else { return Ok(()) };
    let mut kept: Value = serde_json::from_str(&kept)?;
    let before = kept.clone();
    (kept["org"], kept["org_id"]) = (me["org_slug"].clone(), me["org"].clone());
    kept["person"] = me["person"]["handle"].clone();
    if kept == before {
        return Ok(());
    }
    Ok(secret::write_private(&file(), &serde_json::to_string_pretty(&kept)?)?)
}

/// `harbor login`: sign in, joining an organization or making one on the way if there is none, and keep it.
pub async fn login(mut args: Vec<String>) -> Result<()> {
    let url = take(&mut args, "--url").map(|u| address(&u));
    let mut org = take(&mut args, "--org");
    let new = New {
        organization: take(&mut args, "--organization"),
        name: take(&mut args, "--name"),
        handle: take(&mut args, "--handle").map(|h| h.trim_start_matches('@').to_owned()),
    };
    let no_browser = take_flag(&mut args, "--no-browser");
    if !args.is_empty() {
        bail!(
            "harbor login [--url <your switchboard>] [--org <short name>] [--no-browser]\n       for someone new: [--organization <name>] [--name <yours>] [--handle <yours>]"
        );
    }

    if secret::inside() {
        bail!("this was started inside the agents' sandbox, where nobody signs in");
    }
    // Someone signed in already is told so. A token that no longer works is signed in over, and so is what is kept
    // there if it cannot be read or was left by a sign-in that was cut short.
    let before = signed_in().unwrap_or_default();
    if let Some(p) = &before {
        let text = |key: &str| p[key].as_str().unwrap_or_default();
        let api = Client::new(text("url"), text("person_token"), None);
        match api.get("/v1/me").await {
            Ok(me) => {
                let named = me["org_slug"].as_str().unwrap_or(text("org"));
                let handle = me["person"]["handle"].as_str().unwrap_or(text("person"));
                let who = format!("signed in as @{handle} in {named}, at {}", text("url"));
                if url.as_deref().is_some_and(|u| u != text("url"))
                    || org.as_deref().is_some_and(|o| {
                        // The name kept may be one it had before, which `setup` asks by where 0.4.2 kept no id.
                        let kept = p["org_id"].is_null() && o == text("org");
                        !kept && !harbor_sdk::means(o, &me["org"], &me["org_slug"])
                    })
                {
                    bail!("you are already {who}. `harbor logout` first, to sign in somewhere else");
                }
                // They are signed in all the same if it cannot be written.
                let _ = keep_name(&me);
                println!("You are already {who}.");
                return Ok(());
            }
            Err(Error::Refused(_) | Error::Waiting(_)) => {}
            // It may be good all the same, and is not written over unasked.
            Err(e) => {
                return Err(e).context(format!(
                    "could not tell whether you are still signed in at {}. `harbor logout` forgets that sign-in",
                    text("url")
                ));
            }
        }
    }

    let http = harbor_sdk::tls::client();
    let mut asked = json!({"label": format!("harbor on {}", machine())});
    let mut at;
    let mut through = None;
    let mut invited_only = false;
    let proof;
    if let Some(url) = url {
        at = url;
        let (status, how) = answer(http.get(format!("{at}/v1/sign-in")), "the switchboard").await?;
        if status == 200 && how["invite"] == true {
            // No sign-in service: the way in is the link an admin made. It is typed and never an argument, where
            // the shell's history and anyone listing what runs would have it.
            let link = ask("Paste the invite link you were sent", "")?;
            let (whose, code) = link.rsplit_once("#invite=").unwrap_or((&at, &link));
            let (whose, code) = (address(whose), code.trim());
            // An invite is let in by whoever holds it, so it is shown to no switchboard but its own.
            if !whose.starts_with(&at) || !matches!(whose[at.len()..].chars().next(), None | Some('/')) {
                bail!("that invite is for {}, not {at}", whose.trim_end_matches("/v1/sign-in"));
            }
            asked["invite"] = code.into();
            proof = None;
        } else {
            invited_only = by_invitation(&http, &at).await;
            proof = Some(who(&http, &at, no_browser, &FOR_PERSON, invited_only).await?);
        }
    } else {
        let (site, config, its) = hosted(&http).await?;
        at = its;
        invited_only = config["sign_up"] != true;
        if !invited_only {
            println!("New to Harbor? Sign in with your email all the same, and you are signed up.\n");
        }
        let id_token = who(&http, &at, no_browser, &FOR_PERSON, invited_only).await?;
        let (status, found) = answer(http.get(format!("{site}/api/orgs")).bearer_auth(&id_token), "Harbor").await?;
        let orgs = found["orgs"]
            .as_array()
            .with_context(|| format!("Harbor would not say which organizations you are in ({status})"))?;
        let email = found["email"].as_str().unwrap_or("your email");
        if orgs.is_empty() {
            if invited_only {
                bail!("{email} is not in an organization on Harbor yet. {}", who_invites());
            }
            // Whoever says which one they mean is not put in another.
            if let Some(org) = &org {
                bail!("{email} is not in an organization called {org}, or in any other");
            }
            // One is made as it is asked for in the command. Without that the site makes one by itself, if it is one
            // that does: an older one does not say so, and what to call it is asked here.
            let named = new.organization.is_some() || new.name.is_some() || new.handle.is_some();
            let (its, url) = if config["spaces"] == true && !named {
                space(&http, &site, &id_token).await?
            } else {
                make(&http, &site, &id_token, email, &new).await?
            };
            (org, at) = (Some(its), url);
        } else {
            let slugs: Vec<String> = orgs.iter().filter_map(|o| o["slug"].as_str()).map(str::to_owned).collect();
            let slug = match org.take() {
                Some(meant) => meant,
                None if slugs.len() == 1 => slugs[0].clone(),
                None => choose(&slugs)?,
            };
            // By its id, as this computer keeps it, or by the name someone typed.
            let its = harbor_sdk::meant(orgs, "slug", &slug).with_context(|| {
                format!("you are not in an organization called {slug}; you are in: {}", slugs.join(", "))
            })?;
            let id = its["id"].as_str().unwrap_or(&slug).to_owned();
            if let Some(url) = its["url"].as_str() {
                at = url.to_owned();
            }
            org = Some(id);
        }
        at = at.trim_end_matches('/').to_owned();
        through = Some(site);
        proof = Some(id_token);
    }

    let mut handle = new.handle.clone();
    let got = loop {
        if let Some(handle) = &handle {
            asked["handle"] = handle.trim_start_matches('@').into();
            asked["name"] = new.name.clone().map_or(Value::Null, Value::from);
        }
        match sign_in(&http, &at, proof.as_deref(), org.as_deref(), asked.clone()).await? {
            Answer::In(a) => break a,
            Answer::WhichOrg(slugs) => org = Some(choose(&slugs)?),
            Answer::Handle { org, taken } => {
                match (&handle, taken) {
                    (Some(h), true) => println!("Someone in {org} is @{h} already."),
                    _ => println!("You are new in {org}."),
                }
                handle = Some(ask("Your handle, which others mention you by", "")?.trim_start_matches('@').to_owned());
            }
            // Its reason names a handle only when it is the handle that cannot be one.
            Answer::Refused(422, why) if handle.is_some() && new.handle.is_none() && why.contains("handle") => {
                println!("{why}");
                handle = Some(ask("Your handle", "")?);
            }
            Answer::Refused(403, why) if invited_only && not_invited(&why) => {
                bail!("the switchboard would not sign you in: {why}. {}", who_invites())
            }
            Answer::Refused(status, why) => bail!("the switchboard would not sign you in: {status} {why}"),
        }
    };

    keep(&at, &got, through.as_deref(), before).await?;
    let person = got["person"]["handle"].as_str().unwrap_or_default();
    let slug = got["org_slug"].as_str().unwrap_or_default();
    println!("\nSigned in as @{person} in {}.", got["org_name"].as_str().unwrap_or(slug));
    println!("`harbor agents` lists the agents here, and `harbor ask <agent> <text>` asks one.");
    Ok(())
}

/// Keep a sign-in: what the switchboard at `at` answered. `through` is the site it went through, if one. In place of
/// `before`, whose token is then revoked.
pub async fn keep(at: &str, got: &Value, through: Option<&str>, before: Option<Value>) -> Result<()> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let (token, id) = (text(&got["token"]), text(&got["id"]));
    if token.is_empty() {
        bail!("the switchboard's answer had no token in it");
    }
    let (slug, person) = (text(&got["org_slug"]), text(&got["person"]["handle"]));
    let at_rest = place();
    let person_file = json!({"url": at, "org": slug, "org_id": got["org"], "person": person, "token_id": id, "token": at_rest, "site": through});
    let api = Client::new(at, &token, None);
    let saved = at_rest
        .save_for(&token, at)
        .and_then(|()| secret::write_private(&file(), &serde_json::to_string_pretty(&person_file)?));
    if let Err(e) = saved {
        let _ = at_rest.forget();
        let _ = api.post(&format!("/v1/tokens/{id}/revoke"), &json!({})).await;
        return Err(e).context(
            "signed in, but this machine could not keep it, so it was undone. Where the keychain is locked, as over ssh, HARBOR_TOKEN_STORE=file keeps it in a file only you can read",
        );
    }
    // One kept in another place than this is not written over by it.
    if let Some(p) = &before
        && kept(p) != at_rest
    {
        let _ = kept(p).forget();
    }
    // The one signed in over may only have been waiting for a sign-in, and would work again now.
    if let Some(p) = before
        && let Some(old) = p["token_id"].as_str()
    {
        let text = |key: &str| p[key].as_str().unwrap_or_default();
        let old_api = Client::new(text("url"), text("person_token"), None);
        let _ = old_api.post(&format!("/v1/tokens/{old}/revoke"), &json!({})).await;
    }
    Ok(())
}

/// A switchboard's address as it is called: what was typed, with a scheme when none was.
fn address(typed: &str) -> String {
    let typed = typed.trim().trim_end_matches('/');
    match typed {
        t if t.contains("://") => t.to_owned(),
        t if t.starts_with("localhost") || t.starts_with("127.") => format!("http://{t}"),
        t => format!("https://{t}"),
    }
}

/// Forget who is signed in here, whose token is no good any more.
pub fn forget() -> Result<()> {
    kept(&harbor_sdk::read_saved(&file())).forget().context("could not remove the token")?;
    std::fs::remove_file(file()).with_context(|| format!("could not remove {}", file().display()))
}

/// `harbor logout`: revoke the token and forget it. It is forgotten even where the switchboard cannot be told, and where
/// `person.json` is gone: the token is kept with the switchboard it is for.
pub async fn logout() -> Result<()> {
    let place = kept(&harbor_sdk::read_saved(&file()));
    let kept = place.load().context("could not read the token")?;
    let was = match std::fs::remove_file(file()) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e).with_context(|| format!("could not remove {}", file().display())),
    };
    if !was && kept.is_none() {
        bail!("you are not signed in");
    }
    place.forget().context("could not remove the token")?;
    let Some((token, url)) = kept.as_deref().and_then(|k| k.split_once(' ')) else {
        println!("Signed out.");
        return Ok(());
    };
    let api = Client::new(url, token, None);
    let revoked = async {
        let me = api.get("/v1/me").await?;
        api.post(&format!("/v1/tokens/{}/revoke", me["token"]["id"].as_str().unwrap_or_default()), &json!({})).await
    };
    match revoked.await {
        // One it no longer takes is as good as revoked.
        Ok(_) | Err(Error::Refused(_)) => println!("Signed out."),
        Err(_) => println!(
            "Signed out here, but the switchboard at {url} could not be told, so the token works until it expires. You can revoke it in the Harbor app."
        ),
    }
    Ok(())
}

pub async fn whoami(here: bool) -> Result<()> {
    let api = client(here)?;
    let me = api.get("/v1/me").await.map_err(explained)?;
    println!(
        "@{} in {}, at {}",
        me["person"]["handle"].as_str().context("this is not a person's token")?,
        shown(me["org_name"].as_str().or(me["org_slug"].as_str()).unwrap_or("?")),
        api.url()
    );
    Ok(())
}

/// An error, with what to do about it where that is to sign in again.
pub fn explained(e: Error) -> anyhow::Error {
    match e {
        Error::Refused(_) | Error::Waiting(_) => {
            anyhow::Error::from(e).context("your sign-in has ended. Run `harbor login` again")
        }
        e => e.into(),
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case("Acme", "acme")]
    #[case("  Ann & Bob's  Shop! ", "ann-bob-s-shop")]
    #[case("日本", "")]
    fn a_name_as_an_address(#[case] name: &str, #[case] want: &str) {
        assert_eq!(plain(name, 63), want);
    }

    #[test]
    fn an_address_never_ends_in_a_dash_where_it_is_cut() {
        assert_eq!(plain("abc def", 4), "abc");
    }

    #[rstest]
    #[case("ann.lee+work@acme.test", "ann-lee")]
    #[case("your email", "your-email")]
    fn a_handle_from_an_email(#[case] email: &str, #[case] want: &str) {
        assert_eq!(mailbox_handle(email), want);
    }

    #[rstest]
    #[case("sb.example/", "https://sb.example")]
    #[case("localhost:4600", "http://localhost:4600")]
    #[case("http://10.0.0.1:4600", "http://10.0.0.1:4600")]
    fn an_address_as_typed(#[case] typed: &str, #[case] want: &str) {
        assert_eq!(address(typed), want);
    }
}
