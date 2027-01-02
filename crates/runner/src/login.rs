//! Signing a runner in to a switchboard, and out of it, and keeping its token from running out.
//!
//! `harbor runner login` signs a person in from a terminal: it shows a short code and a page of the switchboard's sign-in
//! service to type it into, in any browser on any machine, and waits. What comes back says who the person is. It is
//! used once, to make a runner that person owns, and is then thrown away along with the short-lived token it bought.
//! Only the runner's own token is kept: in the keychain where there is one, else in a file only its owner can read.
//!
//! `harbor runner login --token-stdin` is for a program, such as the app, that has already made the runner: it writes the
//! runner's token to this command's standard input, where no other program can see it.
//!
//! `harbor runner login --code-stdin` is for a machine someone is adding from where they are signed in already: the app
//! gives them a code that works once and for minutes, and this swaps it for a runner of theirs and its token.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use harbor_sdk::settings::Settings;
use harbor_sdk::signin::{Answer, answer, by_invitation, machine, not_invited, sign_in, who, who_invites};
use harbor_sdk::{Client, secret};
use serde_json::{Value, json};

use crate::conf::{self, Conf};

/// What a sign-in from a terminal says it is for.
const FOR_RUNNER: harbor_sdk::signin::For = harbor_sdk::signin::For {
    what: "To sign this runner in",
    again: "harbor runner login",
    otherwise: "Make the runner another way (the app, or `POST /v1/runners`) and give this one its token: `harbor runner login --url <address> --token-stdin`",
    page: "",
    refused: harbor_sdk::signin::REFUSED,
};

/// A runner's token is replaced when it has this many days left, or fewer. A computer can be off for more than a month and
/// be turned on again, and a token that ran out meanwhile cannot replace itself.
const RENEW_WITHIN_DAYS: i64 = 45;

/// Swap an ID token for a person's token at the switchboard, good for a day. Gives a client that is that person,
/// the token's id, and the org's slug.
async fn person(
    http: &reqwest::Client,
    url: &str,
    id_token: &str,
    org: Option<&str>,
    invited_only: bool,
) -> Result<(Client, String, Value)> {
    let asked = json!({"label": "runner login", "days": 1});
    match sign_in(http, url, Some(id_token), org, asked).await? {
        Answer::In(a) => {
            let (Some(token), Some(id)) = (a["token"].as_str(), a["id"].as_str()) else {
                bail!("the switchboard's answer had no token in it")
            };
            Ok((Client::new(url, token, None), id.to_owned(), a))
        }
        Answer::WhichOrg(slugs) => {
            bail!("you are in more than one space; say which this runner is for with --org: {}", slugs.join(", "))
        }
        Answer::Handle { .. } => bail!(
            "you have not joined a space on this switchboard yet. Accept your invite in the Harbor app or with `harbor login` first, then run this again"
        ),
        Answer::Refused(403, why) if invited_only && not_invited(&why) => {
            bail!("the switchboard would not sign you in: {why}. {}", who_invites())
        }
        // Signed up at the sign-in service on the way, perhaps, and in no organization yet: only `harbor login` makes one.
        Answer::Refused(403, why) => bail!(
            "the switchboard would not sign you in: {why}. If you are new here, run `harbor login` first, then this again"
        ),
        Answer::Refused(status, why) => bail!("the switchboard would not sign you in: {status} {why}"),
    }
}

/// Keep which org the runner is in, from an answer of the switchboard's. One of 0.4.2 or before says no `org` to a code.
fn of(settings: &mut Settings, said: &Value) {
    let text = |key: &str| said[key].as_str().map(str::to_owned);
    (settings.org, settings.org_id) = (text("org_slug"), text("org"));
}

/// Where `harbor runner login` gets its runner from, when not from a person signing in at a terminal.
#[derive(Clone, Copy, PartialEq)]
pub enum Given {
    Nothing,
    /// The token of a runner that is made already, on standard input.
    Token,
    /// A code for adding a machine, on standard input: `POST /v1/enrol` swaps it for a runner and its token.
    Code,
}

/// Swap a code for adding a machine for its runner: the whole answer, with `id`, `name`, `org_slug` and `token`.
async fn enrol(url: &str, code: &str) -> Result<Value> {
    let http = harbor_sdk::tls::client();
    let (status, a) =
        answer(http.post(format!("{url}/v1/enrol")).json(&json!({"code": code})), "the switchboard").await?;
    match (a["token"].as_str(), a["id"].as_str()) {
        (Some(_), Some(_)) if (200..=299).contains(&status) => Ok(a),
        _ if status == 404 && a["error"].is_null() => {
            bail!("{url} does not add machines by a code (404); is that a switchboard's address, and is it up to date?")
        }
        _ => bail!("the switchboard would not add this machine: {status} {}", a["error"].as_str().unwrap_or_default()),
    }
}

/// `harbor runner login`: make this machine a runner of the person who signs in, or the runner whose token or whose code
/// is written to standard input. A runner made here is that one person's, and its agents take asks from them alone,
/// unless it is made `shared`: then it takes the org's asks and runs on API keys alone.
pub async fn login(
    file: &Path,
    url: Option<String>,
    org: Option<String>,
    name: Option<String>,
    shared: bool,
    given: Given,
    no_browser: bool,
) -> Result<()> {
    let mut settings = conf::load_or_new(file)?;
    if let Some(id) = &settings.runner {
        bail!(
            "{} is already signed in, as runner {} ({id}). Sign it out first with `harbor runner logout`, or keep a second runner's settings in another file with --config",
            file.display(),
            settings.name.as_deref().unwrap_or("?")
        );
    }
    let url = url
        .or(Some(settings.url.clone()).filter(|u| !u.is_empty()))
        .context("say which switchboard: harbor runner login --url <address>")?;
    let url = url.trim_end_matches('/').to_owned();
    let dir = file.parent().map(Path::to_owned).unwrap_or_default();

    // Made before anything is asked of the switchboard: a code works once, so what can fail here fails first.
    let token_folder = tokens(&dir)?;
    let mut enrolled = None;
    let (id, token) = if given != Given::Nothing {
        let what = if given == Given::Code { "code" } else { "token" };
        let read = std::io::read_to_string(std::io::stdin())
            .with_context(|| format!("could not read the {what} from standard input"))?
            // Windows PowerShell can begin what it pipes with a byte-order mark, which `trim` keeps.
            .trim_start_matches('\u{feff}')
            .trim()
            .to_owned();
        if read.is_empty() {
            bail!("no {what} came on standard input");
        }
        if given == Given::Code {
            // The answer says all there is to keep, so nothing more is asked that could fail with the code spent.
            let made = enrol(&url, &read).await?;
            let text = |key: &str| made[key].as_str().map(str::to_owned);
            settings.name = text("name");
            of(&mut settings, &made);
            enrolled = text("name");
            (text("id").unwrap_or_default(), text("token").unwrap_or_default())
        } else {
            let me = Client::new(&url, &read, None)
                .get("/v1/me")
                .await
                .context("the switchboard did not take that token")?;
            let id = me["runner"].as_str().context("that token is a person's, not a runner's")?.to_owned();
            settings.name = me["name"].as_str().map(str::to_owned);
            of(&mut settings, &me);
            (id, read)
        }
    } else {
        let http = harbor_sdk::tls::client();
        let invited_only = by_invitation(&http, &url).await;
        let id_token = who(&http, &url, no_browser, &FOR_RUNNER, invited_only).await?;
        let (me, person_token, signed_in) = person(&http, &url, &id_token, org.as_deref(), invited_only).await?;
        let name = name.unwrap_or_else(machine);
        let made = me.post("/v1/runners", &json!({"name": name, "open_to_org": shared})).await;
        // The person's token was for making the runner. Made or not, it is not kept.
        let _ = me.post(&format!("/v1/tokens/{person_token}/revoke"), &json!({})).await;
        let made = made.context("could not make the runner")?;
        let (Some(id), Some(token)) = (made["id"].as_str(), made["token"].as_str()) else {
            bail!("the switchboard's answer had no runner in it")
        };
        settings.name = Some(name);
        of(&mut settings, &signed_in);
        (id.to_owned(), token.to_owned())
    };

    // A code is spent by now and its runner made, so someone whose machine could not keep the token is told what
    // is left behind: the runner holds its name until it is removed.
    let left = enrolled.map(|name| {
        format!(". The code is used and made the runner {name}, which this machine cannot be: remove that runner in the app, then ask for a new code")
    });
    let kept = secret::place(&format!("runner-{id}"), &token_folder);
    kept.save_for(&token, &url).with_context(|| {
        format!("could not keep the runner's token in {kept}{}", left.as_deref().unwrap_or_default())
    })?;
    // Only what signing in says is written, over the file as it is now: a setting changed while this waited for the
    // browser is kept.
    let signed_in = |s: &mut Settings| {
        (s.url, s.runner, s.token, s.name) = (url.clone(), Some(id.clone()), kept.clone(), settings.name.clone());
        (s.org, s.org_id) = (settings.org.clone(), settings.org_id.clone());
        Ok(())
    };
    Settings::change(file, true, signed_in)
        .with_context(|| format!("could not write {}{}", file.display(), left.as_deref().unwrap_or_default()))?;
    println!(
        "Signed in as runner {} ({id}) of {}.\nIts token is kept in {kept}, and its settings in {}.\nStart it with `harbor runner run`.",
        settings.name.as_deref().unwrap_or("?"),
        settings.org.as_deref().unwrap_or("?"),
        file.display()
    );
    if shared {
        println!(
            "It is shared with the space: anyone in it may ask its agents, and they are started on API keys alone. Give it one with `harbor runner key set <harness>`."
        );
    }
    Ok(())
}

/// `harbor runner logout`: revoke this runner's token, forget it, and leave the rest of the settings as they are.
pub async fn logout(file: &Path) -> Result<()> {
    let mut settings = Settings::load(file).with_context(|| format!("there are no settings at {}", file.display()))?;
    let Some(id) = settings.runner.take() else { bail!("{} is not signed in", file.display()) };
    let mut revoked = false;
    // Only the switchboard the token is for is told: a settings file that names another gets no token to send it.
    if let Ok(Some(token)) = settings.token.load_for(&settings.url) {
        let api = Client::new(&settings.url, &token, None);
        if let Ok(me) = api.get("/v1/me").await
            && let Some(token_id) = me["token"]["id"].as_str()
        {
            revoked = api.post(&format!("/v1/tokens/{token_id}/revoke"), &json!({})).await.is_ok();
        }
    }
    crate::memory::forget_all(&id);
    settings.token.forget().with_context(|| format!("could not remove the token from {}", settings.token))?;
    let name = settings.name.take().unwrap_or("?".into());
    Settings::change(file, false, |s| {
        (s.runner, s.name, s.org, s.org_id, s.token) = (None, None, None, None, secret::Kept::Env);
        Ok(())
    })
    .with_context(|| format!("could not write {}", file.display()))?;
    let token = if revoked {
        "Its token was revoked and forgotten"
    } else {
        "Its token was forgotten here, but the switchboard could not be told to revoke it"
    };
    println!(
        "Signed out runner {name} ({id}). {token}. The runner itself is still listed on the switchboard, with its agents: its owner removes it there."
    );
    Ok(())
}

/// The folder beside a runner's settings file (in `dir`) that its token is kept in, when it is kept in a file, made
/// if it is not there and open to its owner alone. A folder of their own, so that the sandbox can hide it whole
/// wherever the settings are, as it cannot always hide the settings' own folder (see `sandbox::bubblewrap`).
fn tokens(dir: &Path) -> Result<PathBuf> {
    let tokens = dir.join(TOKENS);
    std::fs::create_dir_all(&tokens).with_context(|| format!("could not make {}", tokens.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tokens, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("could not close {} to others", tokens.display()))?;
    }
    Ok(tokens)
}

/// What the folder `tokens` makes is called.
pub const TOKENS: &str = "runner-tokens";

/// Where a token kept in a file loose beside the settings, as runners signed in before `TOKENS` keep it, goes when
/// it is next renewed. None for one in its place already, or not in a file.
pub fn moved(kept: &secret::Kept) -> Option<PathBuf> {
    let secret::Kept::File { path } = kept else { return None };
    let dir = path.parent()?;
    if dir.file_name().is_some_and(|n| n == TOKENS) {
        return None;
    }
    Some(dir.join(TOKENS).join(path.file_name()?))
}

/// Make the folder a loose token goes to before any agent starts, so that the sandbox hides it from the first, and
/// none started before the token moves there can read it.
pub fn ready(kept: &secret::Kept) -> Result<()> {
    if let Some(dir) = moved(kept).as_deref().and_then(Path::parent).and_then(Path::parent) {
        tokens(dir)?;
    }
    Ok(())
}

/// If the token this runner signed in with is close to running out, make another, keep it where the old one was
/// (or in `TOKENS`, for one kept loose beside the settings), use it from now on, and revoke the old one. `me` is what
/// `/v1/me` just said. True if the token was replaced.
pub async fn renew(api: &Client, conf: &Conf, me: &Value) -> Result<bool> {
    if me["token"]["expires_in_days"].as_i64().is_none_or(|days| days > RENEW_WITHIN_DAYS) {
        return Ok(false);
    }
    let kept = conf.now()?.token;
    if !kept.keeps() {
        return Ok(false);
    }
    // Moved only where the settings can be changed to say so, and its folder can be made.
    let into = match (moved(&kept), &conf.file) {
        (Some(path), Some(_)) if ready(&kept).is_ok() => secret::Kept::File { path },
        _ => kept.clone(),
    };
    let new = api.post("/v1/tokens", &json!({"label": "runner, renewed by itself"})).await?;
    let token = new["token"].as_str().context("the switchboard's answer had no token in it")?;
    // Kept before it is used: a new token that is lost cannot be asked for again once the old one is gone.
    if let Err(e) = into.save_for(token, api.url()) {
        // One that could not be kept is not left good, or each try would leave another behind.
        if let Some(id) = new["id"].as_str() {
            let _ = api.post(&format!("/v1/tokens/{id}/revoke"), &json!({})).await;
        }
        return Err(e).with_context(|| format!("could not keep the new token in {into}"));
    }
    if into != kept
        && let Some(file) = &conf.file
    {
        let said = Settings::change(file, false, |s| {
            s.token = into.clone();
            Ok(())
        });
        // Settings that still name the old place are given the new token there instead, so that it is not lost.
        let (from, to) = if said.is_ok() { (&kept, &into) } else { (&into, &kept) };
        if said.is_err() {
            to.save_for(token, api.url()).with_context(|| format!("could not keep the new token in {to}"))?;
        }
        let _ = from.forget();
        conf.reload();
    }
    api.set_token(token);
    if let Some(old) = me["token"]["id"].as_str() {
        let _ = api.post(&format!("/v1/tokens/{old}/revoke"), &json!({})).await;
    }
    say!("runner: its token was close to running out, so it has a new one, kept in {}", conf.now()?.token);
    Ok(true)
}
