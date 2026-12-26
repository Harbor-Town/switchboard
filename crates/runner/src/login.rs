//! Signing a runner in to a switchboard, and out of it, and keeping its token from running out.
//!
//! `runner login` signs a person in from a terminal: it shows a short code and a page of the switchboard's sign-in
//! service to type it into, in any browser on any machine, and waits. What comes back says who the person is. It is
//! used once, to make a runner that person owns, and is then thrown away along with the short-lived token it bought.
//! Only the runner's own token is kept: in the keychain where there is one, else in a file only its owner can read.
//!
//! `runner login --token-stdin` is for a program, such as the app, that has already made the runner: it writes the
//! runner's token to this command's standard input, where no other program can see it.
//!
//! `runner login --code-stdin` is for a machine someone is adding from where they are signed in already: the app
//! gives them a code that works once and for minutes, and this swaps it for a runner of theirs and its token.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use harbor_sdk::settings::Settings;
use harbor_sdk::{Client, secret};
use serde_json::{Value, json};

use crate::conf::{self, Conf};

/// A runner's token is replaced when it has this many days left, or fewer.
const RENEW_WITHIN_DAYS: i64 = 30;

/// Send a request, and give the status and the JSON that came back whatever the status was.
async fn answer(r: reqwest::RequestBuilder, whom: &str) -> Result<(u16, Value)> {
    let a = r.send().await.with_context(|| format!("could not reach {whom}"))?;
    let status = a.status().as_u16();
    Ok((status, a.json().await.unwrap_or(Value::Null)))
}

/// What this machine calls itself, for a runner nobody named.
fn machine() -> String {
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

fn open_in_browser(url: &str) {
    // The address comes from the sign-in service. Only a web page is opened, and nothing a shell would read as more.
    if !(url.starts_with("https://") || url.starts_with("http://"))
        || url
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || (cfg!(target_os = "windows") && "\"&|<>^".contains(c)))
    {
        return;
    }
    let (program, args): (&str, &[&str]) = if cfg!(target_os = "macos") {
        ("open", &[])
    } else if cfg!(target_os = "windows") {
        ("cmd", &["/c", "start", ""])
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
async fn who(http: &reqwest::Client, url: &str, no_browser: bool) -> Result<String> {
    let (status, how) = answer(http.get(format!("{url}/v1/sign-in")), "the switchboard").await?;
    if status != 200 {
        bail!("{url} did not say how it signs people in ({status}); is that a switchboard's address?");
    }
    let (Some(issuer), Some(client_id)) = (how["oidc"]["issuer"].as_str(), how["oidc"]["client_id"].as_str()) else {
        bail!(
            "this switchboard has no sign-in service, so there is nothing to sign in to from here. Make the runner another way (the app, or `POST /v1/runners`) and give this one its token: `runner login --url {url} --token-stdin`"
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
    let whole = asked["verification_uri_complete"].as_str().unwrap_or(page);
    println!(
        "To sign this runner in, open\n\n  {whole}\n\nin a browser, on this machine or any other, and check that it shows the code\n\n  {user_code}\n"
    );
    if !no_browser && std::io::stdout().is_terminal() {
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
            "access_denied" => bail!("the sign-in was refused in the browser"),
            "authorization_pending" | "slow_down" | "expired_token" => {
                bail!("nobody signed in before the code ran out; run `runner login` again")
            }
            other => bail!(
                "the sign-in service refused: {status} {other} {}",
                got["error_description"].as_str().unwrap_or_default()
            ),
        }
    }
}

/// Swap an ID token for a person's token at the switchboard, good for a day. Gives a client that is that person,
/// the token's id, and the org's slug.
async fn person(
    http: &reqwest::Client,
    url: &str,
    id_token: &str,
    org: Option<&str>,
) -> Result<(Client, String, String)> {
    let mut body = json!({"id_token": id_token, "label": "runner login", "days": 1});
    let mut chosen = false;
    loop {
        let (status, a) = answer(http.post(format!("{url}/v1/sign-in")).json(&body), "the switchboard").await?;
        let slugs = || {
            a["orgs"].as_array().into_iter().flatten().filter_map(|o| o["slug"].as_str()).collect::<Vec<_>>().join(", ")
        };
        match (status, a["needs"].as_str()) {
            (200..=299, _) => {
                let (Some(token), Some(id), Some(slug)) =
                    (a["token"].as_str(), a["id"].as_str(), a["org_slug"].as_str())
                else {
                    bail!("the switchboard's answer had no token in it")
                };
                if org.is_some_and(|asked| asked != slug) {
                    let _ = Client::new(url, token, None).post(&format!("/v1/tokens/{id}/revoke"), &json!({})).await;
                    bail!("you are in {slug}, not {}", org.unwrap_or_default());
                }
                return Ok((Client::new(url, token, None), id.to_owned(), slug.to_owned()));
            }
            (409, Some("org")) if !chosen => {
                let Some(asked) = org else {
                    bail!("you are in more than one org; say which this runner is for with --org: {}", slugs())
                };
                let found = a["orgs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|o| o["slug"] == asked)
                    .and_then(|o| o["id"].as_str());
                body["org"] = json!(
                    found.with_context(|| format!("you are not in an org called {asked}; you are in: {}", slugs()))?
                );
                chosen = true;
            }
            (_, Some("handle")) => bail!(
                "you have not joined an org on this switchboard yet. Accept your invite in the Harbor app first, then run this again"
            ),
            _ => bail!("the switchboard would not sign you in: {status} {}", a["error"].as_str().unwrap_or_default()),
        }
    }
}

/// Where `runner login` gets its runner from, when not from a person signing in at a terminal.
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

/// `runner login`: make this machine a runner of the person who signs in, or the runner whose token or whose code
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
            "{} is already signed in, as runner {} ({id}). Sign it out first with `runner logout`, or keep a second runner's settings in another file with --config",
            file.display(),
            settings.name.as_deref().unwrap_or("?")
        );
    }
    let url = url
        .or(Some(settings.url.clone()).filter(|u| !u.is_empty()))
        .context("say which switchboard: runner login --url <address>")?;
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
            (settings.name, settings.org) = (text("name"), text("org_slug"));
            enrolled = text("name");
            (text("id").unwrap_or_default(), text("token").unwrap_or_default())
        } else {
            let me = Client::new(&url, &read, None)
                .get("/v1/me")
                .await
                .context("the switchboard did not take that token")?;
            let id = me["runner"].as_str().context("that token is a person's, not a runner's")?.to_owned();
            (settings.name, settings.org) =
                (me["name"].as_str().map(str::to_owned), me["org_slug"].as_str().map(str::to_owned));
            (id, read)
        }
    } else {
        let http = harbor_sdk::tls::client();
        let id_token = who(&http, &url, no_browser).await?;
        let (me, person_token, slug) = person(&http, &url, &id_token, org.as_deref()).await?;
        let name = name.unwrap_or_else(machine);
        let made = me.post("/v1/runners", &json!({"name": name, "open_to_org": shared})).await;
        // The person's token was for making the runner. Made or not, it is not kept.
        let _ = me.post(&format!("/v1/tokens/{person_token}/revoke"), &json!({})).await;
        let made = made.context("could not make the runner")?;
        let (Some(id), Some(token)) = (made["id"].as_str(), made["token"].as_str()) else {
            bail!("the switchboard's answer had no runner in it")
        };
        (settings.name, settings.org) = (Some(name), Some(slug));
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
        (s.url, s.runner, s.token, s.name, s.org) =
            (url.clone(), Some(id.clone()), kept.clone(), settings.name.clone(), settings.org.clone());
        Ok(())
    };
    Settings::change(file, true, signed_in)
        .with_context(|| format!("could not write {}{}", file.display(), left.as_deref().unwrap_or_default()))?;
    println!(
        "Signed in as runner {} ({id}) of {}.\nIts token is kept in {kept}, and its settings in {}.\nStart it with `runner run`.",
        settings.name.as_deref().unwrap_or("?"),
        settings.org.as_deref().unwrap_or("?"),
        file.display()
    );
    if shared {
        println!(
            "It is shared with the org: anyone in it may ask its agents, and they are started on API keys alone. Give it one with `runner key set <harness>`."
        );
    }
    Ok(())
}

/// `runner logout`: revoke this runner's token, forget it, and leave the rest of the settings as they are.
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
    settings.token.forget().with_context(|| format!("could not remove the token from {}", settings.token))?;
    let name = settings.name.take().unwrap_or("?".into());
    Settings::change(file, false, |s| {
        (s.runner, s.name, s.org, s.token) = (None, None, None, secret::Kept::Env);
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
