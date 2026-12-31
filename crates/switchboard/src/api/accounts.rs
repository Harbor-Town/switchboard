//! Accounts: signing in with a proof of who you are, invites, and what an org's admins can do to its people.
//!
//!   GET  /v1/sign-in                 what this server accepts as proof
//!   POST /v1/sign-in                 swap an ID token, or an invite's code, for a token
//!   POST /v1/sign-in/proof           show a fresh ID token, so that tokens go on working where the issuer is asked again
//!   POST /v1/invites/check           whether an invite's code is open, and whose it is
//!   GET  /v1/invites, POST           the org's invites; invite an email (an org admin)
//!   POST /v1/invites/{id}/revoke     take an invite back
//!   GET  /v1/allowed, POST           emails that may join by signing in at the issuer; add some (an org admin)
//!   POST /v1/allowed/remove          take some off
//!   GET  /v1/people                  the org's people, with what the caller may know of each
//!   POST /v1/people/{id}/remove      remove a person
//!   POST /v1/me/delete              delete your own account: removed, signed out everywhere, email forgotten
//!   PUT  /v1/people/{id}/role        make a person an admin or a member
//!   PUT  /v1/people/{id}/email       say what a person's email is: your own, with proof where there is an issuer
//!   POST /v1/people/{id}/account/reset  forget which account at the issuer a person is (an org admin)
//!
//! This server sends no mail and shows no pages. Whoever makes an invite passes its code on.

use axum::http::StatusCode;
use axum::response::IntoResponse;

use super::*;

/// How long an invite stays open, in days, unless its maker says otherwise, and the most it can be made to.
const INVITE_DAYS: i64 = 7;
const INVITE_DAYS_MAX: i64 = 30;

fn new_code() -> String {
    format!("harbor_i_{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

/// An email as it is stored: lower case. This checks the shape and nothing more; whether it is anyone's is proved
/// at sign-in. The database holds the same rule.
pub(crate) fn email(s: &str) -> Result<String, ApiError> {
    let e = s.trim().to_lowercase();
    let ok = e.len() <= 254
        && !e.contains(char::is_whitespace)
        && e.split_once('@').is_some_and(|(name, host)| !name.is_empty() && !host.is_empty() && !host.contains('@'));
    if ok { Ok(e) } else { Err(ApiError::new(422, format!("`{s}` is not an email address"))) }
}

fn role(s: &str) -> Result<&str, ApiError> {
    if matches!(s, "admin" | "member") {
        Ok(s)
    } else {
        Err(ApiError::new(422, format!("a role is `admin` or `member`, not `{s}`")))
    }
}

/// The caller, who must be an admin of their org.
async fn org_admin(app: &App, p: Principal) -> Result<Arc<db::Actor>, ApiError> {
    match p.who {
        Who::Person(_) => Some(sender(app, p, None).await?).filter(|a| a.is_admin()),
        Who::Runner(_) | Who::Service(_) => None,
    }
    .ok_or(ApiError::new(403, "only an admin of the space can do that"))
}

pub(super) async fn accepts(State(app): Ctx) -> Json<Value> {
    Json(match &app.oidc {
        Some(o) => {
            let mut oidc = json!({"issuer": o.cfg.issuer, "client_id": o.cfg.audience});
            if let Some(s) = o.cfg.sessions {
                oidc["session_seconds"] = s.people.as_secs().into();
            }
            json!({"oidc": oidc})
        }
        None => json!({"invite": true}),
    })
}

#[derive(Deserialize)]
pub(super) struct SignIn {
    /// An ID token from the issuer this server trusts,
    id_token: Option<String>,
    /// or an invite's code, on a server that trusts none.
    invite: Option<String>,
    /// Which org, if the email is known to more than one.
    org: Option<String>,
    /// For someone new: the handle to be known by, and the name to show.
    handle: Option<String>,
    name: Option<String>,
    /// What to call the token, and how many days it lasts.
    #[serde(default)]
    label: String,
    days: Option<i64>,
}

#[derive(Deserialize)]
pub(super) struct Proof {
    /// An ID token from the issuer this server trusts.
    id_token: Option<String>,
}

/// An organization as a sign-in names it.
pub(super) fn organization((id, slug, name): (Uuid, String, String)) -> Value {
    json!({"id": id, "slug": slug, "name": name})
}

/// The organizations the email of an ID token is known to here, as `POST /v1/sign-in` would find them. It gives no
/// token, makes no one and spends nothing: the same ID token signs in afterwards.
pub(super) async fn sign_in_organizations(State(app): Ctx, Json(b): Json<Proof>) -> Reply {
    let Some(oidc) = &app.oidc else {
        return Err(ApiError::new(403, "this server trusts no issuer; sign in with an invite"));
    };
    let Some(id_token) = &b.id_token else {
        return Err(ApiError::new(422, "send an `id_token`"));
    };
    let proved = oidc.prove(id_token).await?;
    let organizations: Vec<Value> =
        db::orgs_of(&app.pool, &proved.email, Some(&proved.subject), false, app.everyone_joins())
            .await?
            .into_iter()
            .map(organization)
            .collect();
    Ok(Json(json!({"email": proved.email, "organizations": organizations})))
}

/// Show a fresh ID token, so that the tokens of whoever it names go on working. Where this server asks the issuer
/// again (`SB_OIDC_SESSION`), a person's tokens and their runners' work only so long after the issuer made the
/// newest ID token shown for their account there, here or at sign-in. An app asks its issuer for a new one in the
/// background and sends it here before that time is up. It takes no token of this server's: the ID token says who,
/// by its `sub`, and it counts in every org they are in. Nothing is spent, and an old ID token moves nothing back.
pub(super) async fn prove(State(app): Ctx, Json(b): Json<Proof>) -> Reply {
    let Some(oidc) = &app.oidc else {
        return Err(ApiError::new(403, "this server trusts no issuer, and asks for no proof"));
    };
    let Some(id_token) = &b.id_token else {
        return Err(ApiError::new(422, "send an `id_token`"));
    };
    let proved = oidc.prove(id_token).await?;
    // Someone here by their email who has not signed in as an account yet is this one, as signing in would make
    // them, and the email kept for the account is the one the issuer gives now.
    let (at, changed) = db::shown(&app.pool, &proved.subject, &proved.email, proved.at).await?;
    // What this instance keeps of those orgs' people is read again before anyone is answered from it.
    for org in changed {
        app.directory_changed(org);
    }
    let at = at.ok_or_else(|| {
        ApiError::new(403, "nobody on this server is that account at the issuer, or has its email: sign in first")
    })?;
    app.proved();
    let until = oidc.cfg.sessions.map(|s| at + s.people);
    Ok(Json(json!({"email": proved.email, "proved_at": at, "good_until": until})))
}

/// A refusal the caller can act on: `needs` says what to send next time.
fn needs(status: StatusCode, what: &str, why: &str, more: Value) -> Response {
    let mut body = json!({"error": why, "needs": what});
    body.as_object_mut().unwrap().extend(more.as_object().cloned().unwrap_or_default());
    (status, Json(body)).into_response()
}

pub(super) async fn sign_in(State(app): Ctx, Json(b): Json<SignIn>) -> Result<Response, ApiError> {
    let expires_at = expiry(b.days)?;
    let new_handle = b.handle.as_deref().map(handle).transpose()?;
    let mut new_name = b.name.as_deref().map(|n| name("name", n)).transpose()?.map(str::to_owned);
    let mut proof = None;
    let (org, address, by_invite) = match (&b.id_token, &b.invite, &app.oidc) {
        (Some(_), Some(_), _) | (None, None, _) => {
            return Err(ApiError::new(422, "send an `id_token` or an `invite`, one of them"));
        }
        (Some(_), None, None) => {
            return Err(ApiError::new(403, "this server trusts no issuer; sign in with an invite"));
        }
        (None, Some(_), Some(_)) => {
            return Err(ApiError::new(403, "this server signs people in through its issuer, not by an invite's code"));
        }
        (Some(id_token), None, Some(oidc)) => {
            let proved = oidc.prove(id_token).await?;
            new_name = new_name.or(proved.name.filter(|n| name("name", n).is_ok()));
            let org = match &b.org {
                Some(org) => id(org)?,
                None => {
                    let mut orgs =
                        db::orgs_of(&app.pool, &proved.email, Some(&proved.subject), false, app.everyone_joins())
                            .await?;
                    match orgs.len() {
                        0 => {
                            // In no org, so it is the server's own log that says who was turned away.
                            turned_away(&app, None, proved.email, json!({"why": "not_invited", "by": "id_token"}))
                                .await;
                            return Err(not_invited());
                        }
                        1 => orgs.remove(0).0,
                        _ => {
                            let orgs: Vec<Value> = orgs.into_iter().map(organization).collect();
                            return Ok(needs(
                                StatusCode::CONFLICT,
                                "org",
                                "that email is in more than one space here; say which",
                                json!({"orgs": orgs}),
                            ));
                        }
                    }
                }
            };
            proof = Some((proved.hash, proved.good_until, proved.at, proved.subject));
            (org, proved.email, None)
        }
        (None, Some(code), None) => {
            let i = db::invite_by_hash(&app.pool, &hash_token(code)).await?.ok_or_else(bad_invite)?;
            if i.state() != "open" {
                let detail = json!({"why": "invite_not_open", "by": "invite", "invite": i.id});
                turned_away(&app, Some(i.organization_id), i.email, detail).await;
                return Err(bad_invite());
            }
            (i.organization_id, i.email, Some(i.id))
        }
    };
    let new_handle = new_handle.map(str::to_owned);
    let subject = proof.as_ref().map(|(_, _, _, subject)| subject.clone());
    let at = proof.as_ref().map(|(_, _, at, _)| *at);
    let signed_in_as = subject.clone();
    let app2 = app.clone();
    // Run it to the end even if the caller hangs up: an invite is used once, and whoever used it must get in.
    let done = audit::spawn(async move {
        let everyone = app2.everyone_joins();
        let (handle, name) = (new_handle.as_deref(), new_name.as_deref());
        let proven = db::Proven { email: &address, subject: subject.as_deref(), at, by_invite };
        let done = db::sign_in(&app2.pool, org, proven, everyone, handle, name).await;
        if done.is_ok() {
            app2.directory_changed(org);
        }
        // Written here, so that it is written even if the caller has hung up.
        let why = match &done {
            Ok(db::SignedIn::NotInvited) if by_invite.is_some() => Some("invite_not_open"),
            Ok(db::SignedIn::NotInvited) => Some("not_invited"),
            Ok(db::SignedIn::Removed) => Some("removed"),
            Ok(db::SignedIn::OtherAccount) => Some("other_account"),
            Ok(db::SignedIn::Ended) => Some("org_ended"),
            Err(e) if db::Refusal::of(e) == Some(db::Refusal::OrgFull) => Some("org_full"),
            Err(e) if db::Refusal::of(e) == Some(db::Refusal::OnlyOwn) => Some("org_paused"),
            _ => None,
        };
        if let Some(why) = why {
            let by = if by_invite.is_some() { "invite" } else { "id_token" };
            let mut detail = json!({"why": why, "by": by});
            if let Some(invite) = by_invite {
                detail["invite"] = json!(invite);
            }
            turned_away(&app2, Some(org), address, detail).await;
        }
        done
    });
    // Asked for a handle, the newcomer is told which org it is for: they may have reached it by its address alone.
    let which = async || -> Result<Value, ApiError> {
        let (org_slug, org_name) = db::org_info(&app.pool, org).await?;
        Ok(json!({"org_slug": org_slug, "org_name": org_name}))
    };
    let who = match done.await.map_err(|_| ApiError::new(500, "the write was cut short"))? {
        Ok(db::SignedIn::In(a)) => *a,
        Ok(db::SignedIn::NeedsHandle) => {
            return Ok(needs(
                StatusCode::UNPROCESSABLE_ENTITY,
                "handle",
                "you are new here: send the `handle` you want to be known by",
                which().await?,
            ));
        }
        Ok(db::SignedIn::NotInvited) if by_invite.is_some() => return Err(bad_invite()),
        Ok(db::SignedIn::NotInvited) => return Err(not_invited()),
        Ok(db::SignedIn::Removed) => {
            return Err(ApiError::new(
                403,
                "you were removed from this space, or someone who was had this email; an admin can invite you",
            ));
        }
        Ok(db::SignedIn::OtherAccount) => {
            return Err(ApiError::new(
                403,
                "that email is someone's in this space, and the issuer says you are a different account from theirs; an admin can invite you, and you join as someone new",
            ));
        }
        Ok(db::SignedIn::Ended) => return Err(ApiError::new(403, crate::ENDED)),
        Err(diesel::result::Error::DatabaseError(diesel::result::DatabaseErrorKind::UniqueViolation, info))
            if !matches!(info.constraint_name(), Some("actor_subject" | "actor_email")) =>
        {
            return Ok(needs(StatusCode::CONFLICT, "handle", "that handle is taken; pick another", which().await?));
        }
        // Their account or their email was being written by another call of theirs at the same moment.
        Err(diesel::result::Error::DatabaseError(diesel::result::DatabaseErrorKind::UniqueViolation, _)) => {
            return Err(ApiError::new(409, "your account here was being changed at the same moment; sign in again"));
        }
        Err(e) => return Err(e.into()),
    };
    // An ID token gives one token in an org. It is spent only here, where one is about to be given: asked which org
    // or for a handle, the caller shows the same one again.
    if let Some((hash, good_until, at, subject)) = proof {
        if !db::spend_sign_in(&app.pool, org, &hash, good_until).await? {
            return Err(ApiError::new(
                401,
                "the ID token is refused: it has already signed in to this space once; sign in again",
            ));
        }
        // The issuer has just vouched for them, and the token they are about to get works from that.
        db::prove(&app.pool, &subject, at).await?;
        app.proved();
    }
    let (token, t) = issue(&app, org, Who::Person(who.id), &b.label, expires_at, None, None).await?;
    if let Some(subject) = &signed_in_as
        && !db::keep_if_account(&app.pool, org, who.id, subject, t.id).await?
    {
        app.forget_token(t.id);
        return Err(ApiError::new(409, "your account here was reset at the same moment; sign in again"));
    }
    let (org_slug, org_name) = db::org_info(&app.pool, org).await?;
    Ok(Json(json!({"token": token, "id": t.id, "expires_at": t.expires_at, "org": org, "org_slug": org_slug, "org_name": org_name, "person": person(&who, true)})).into_response())
}

/// Write in the audit log that this email, proved, was not let in: in the org's, or the server's own for an email
/// no org knows. It is written to the end even if the caller hangs up.
async fn turned_away(app: &Arc<App>, org: Option<Uuid>, email: String, detail: Value) {
    let app = app.clone();
    let wrote = audit::spawn(async move {
        let e = audit::Entry { org, action: "sign_in.refused", target: Some(("email", None, &email)), detail };
        audit::refused(&app.pool, e).await;
    });
    let _ = wrote.await;
}

fn not_invited() -> ApiError {
    ApiError::new(403, "no one here has that email, and no invite is open for it")
}

fn bad_invite() -> ApiError {
    ApiError::new(401, "that invite is not open: it was used, revoked or has expired, or was never made")
}

/// A person as `GET /v1/people` shows them: as the directory does, and with their email for those who may know it.
fn person(a: &db::Actor, with_email: bool) -> Value {
    let mut v = json!(a);
    if with_email {
        v["email"] = json!(a.email);
    }
    v
}

/// The org's people, removed ones too. Everyone sees who they are and their role. Only an admin sees their emails;
/// anyone else sees their own.
pub(super) async fn people(State(app): Ctx, p: Principal) -> Reply {
    let dir = app.directory(p.org).await?;
    let limits = db::limits(&app.pool, p.org).await?;
    let all = matches!(p.who, Who::Person(me) if dir.by_id.get(&me).is_some_and(|a| a.is_admin()));
    let mut people: Vec<_> = dir.by_id.values().filter(|a| a.kind == "person").collect();
    people.sort_by(|a, b| a.handle.cmp(&b.handle));
    Ok(Json(json!({
        "people": people.into_iter().map(|a| person(a, all || p.who == Who::Person(a.id))).collect::<Vec<_>>(),
        "most_people": limits.most_people,
        "places_held": limits.places_held,
    })))
}

#[derive(Deserialize)]
pub(super) struct NewInvite {
    email: String,
    role: Option<String>,
    /// How many days it stays open.
    days: Option<i64>,
}

fn invited(i: &db::Invite) -> Value {
    let mut v = json!(i);
    v["state"] = json!(i.state());
    v
}

/// Invite an email. The answer carries the invite's code, this once: pass it on to whoever it is for.
pub(super) async fn new_invite(State(app): Ctx, p: Principal, Json(b): Json<NewInvite>) -> Reply {
    let by = org_admin(&app, p).await?;
    // Also for an email that has a place, which `sb_room` lets by: its new code would let nobody in.
    if let Some(pause) = db::pause(&app.pool, p.org).await?.filter(|p| p.only_own) {
        return Err(ApiError::only_own(pause.reason.as_deref()));
    }
    let address = email(&b.email)?;
    let expires_at = match b.days.unwrap_or(INVITE_DAYS) {
        d @ 1..=INVITE_DAYS_MAX => Utc::now() + chrono::Duration::days(d),
        d => return Err(ApiError::new(422, format!("an invite stays open 1 to {INVITE_DAYS_MAX} days, not {d}"))),
    };
    let code = new_code();
    let i = db::create_invite(
        &app.pool,
        p.org,
        by.id,
        &address,
        role(b.role.as_deref().unwrap_or("member"))?,
        &hash_token(&code),
        expires_at,
    )
    .await?;
    let mut v = invited(&i);
    v["code"] = json!(code);
    Ok(Json(v))
}

pub(super) async fn invites(State(app): Ctx, p: Principal) -> Reply {
    org_admin(&app, p).await?;
    Ok(Json(json!({"invites": db::invites(&app.pool, p.org).await?.iter().map(invited).collect::<Vec<_>>()})))
}

pub(super) async fn revoke_invite(State(app): Ctx, p: Principal, Path(invite): Path<String>) -> Reply {
    org_admin(&app, p).await?;
    let invite = id(&invite)?;
    let i = db::revoke_invite(&app.pool, p.org, invite)
        .await?
        .ok_or(ApiError::new(404, format!("no invite that can be revoked has the id {invite}")))?;
    Ok(Json(invited(&i)))
}

/// The most emails in one request.
const ALLOWED_MAX: usize = 1000;

#[derive(Deserialize)]
pub(super) struct Emails {
    emails: Vec<String>,
    role: Option<String>,
    /// Let those back in who were removed.
    #[serde(default)]
    bring_back: bool,
}

impl Emails {
    /// As they are stored, each once.
    fn read(&self) -> Result<Vec<String>, ApiError> {
        if self.emails.is_empty() || self.emails.len() > ALLOWED_MAX {
            return Err(ApiError::new(422, format!("send 1 to {ALLOWED_MAX} `emails`")));
        }
        let mut emails = self.emails.iter().map(|e| email(e)).collect::<Result<Vec<_>, _>>()?;
        emails.sort_unstable();
        emails.dedup();
        Ok(emails)
    }
}

/// Let emails join `org` with no invite. Only the issuer proves whose an email is, so there must be one.
async fn allow_in(app: Arc<App>, org: Uuid, by: Option<Uuid>, b: Emails) -> Reply {
    if app.oidc.is_none() {
        return Err(ApiError::new(
            403,
            "this server trusts no issuer to say whose an email is; make an invite instead",
        ));
    }
    let bring_back = b.bring_back;
    let (emails, role) = (b.read()?, role(b.role.as_deref().unwrap_or("member"))?.to_owned());
    // Run it to the end even if the caller hangs up, so that who is an admin now is told to everyone.
    audit::spawn(async move {
        let done = db::allow(&app.pool, org, by, &emails, &role, bring_back).await?;
        let done = done.ok_or(ApiError::new(404, format!("no org has the id {org}")))?;
        if done.contains(&db::AllowedAs::MadeAdmin) {
            app.directory_changed(org);
        }
        let done: Vec<Value> = emails.iter().zip(done).map(|(e, d)| json!({"email": e, "result": d})).collect();
        Ok(Json(json!({"emails": done})))
    })
    .await
    .map_err(|_| ApiError::new(500, "the write was cut short"))?
}

async fn allowed_in(app: &App, org: Uuid) -> Reply {
    let (slug, _) = db::org_info(&app.pool, org).await?;
    let everyone = app.everyone_joins().is_some_and(|e| e.is(org, &slug));
    Ok(Json(json!({"allowed": db::allowed(&app.pool, org).await?, "everyone": everyone})))
}

async fn disallow_in(app: &App, org: Uuid, b: Emails) -> Reply {
    Ok(Json(json!({"removed": db::disallow(&app.pool, org, &b.read()?).await?})))
}

pub(super) async fn allow(State(app): Ctx, p: Principal, Json(b): Json<Emails>) -> Reply {
    let by = org_admin(&app, p).await?.id;
    allow_in(app, p.org, Some(by), b).await
}

/// The emails that may join and have not yet, and whether everyone the issuer signs in may.
pub(super) async fn allowed(State(app): Ctx, p: Principal) -> Reply {
    org_admin(&app, p).await?;
    allowed_in(&app, p.org).await
}

pub(super) async fn disallow(State(app): Ctx, p: Principal, Json(b): Json<Emails>) -> Reply {
    org_admin(&app, p).await?;
    disallow_in(&app, p.org, b).await
}

pub(super) async fn admin_allow(State(app): Ctx, _: Admin, Path(org): Path<String>, Json(b): Json<Emails>) -> Reply {
    allow_in(app, id(&org)?, None, b).await
}

pub(super) async fn admin_allowed(State(app): Ctx, _: Admin, Path(org): Path<String>) -> Reply {
    allowed_in(&app, id(&org)?).await
}

pub(super) async fn admin_disallow(State(app): Ctx, _: Admin, Path(org): Path<String>, Json(b): Json<Emails>) -> Reply {
    disallow_in(&app, id(&org)?, b).await
}

#[derive(Deserialize)]
pub(super) struct Code {
    code: String,
}

/// Whether a code is an open invite, and if so whose and to which org. Whoever holds the code may ask, which is how
/// something that mails invites checks one before it sends anything.
pub(super) async fn check_invite(State(app): Ctx, Json(b): Json<Code>) -> Reply {
    let Some(i) = db::invite_by_hash(&app.pool, &hash_token(&b.code)).await?.filter(|i| i.state() == "open") else {
        return Ok(Json(json!({"open": false})));
    };
    let (org_slug, org_name) = db::org_info(&app.pool, i.organization_id).await?;
    Ok(Json(
        json!({"open": true, "email": i.email, "role": i.role, "org": i.organization_id, "org_slug": org_slug, "org_name": org_name, "expires_at": i.expires_at}),
    ))
}

/// Remove a person or change their role, and wake the org's tail for the event that says so.
async fn change_person(app: Arc<App>, p: Principal, them: &str, change: db::PersonChange<'static>) -> Reply {
    let by = org_admin(&app, p).await?;
    changed(app, p, by.id, id(them)?, change).await
}

/// Make the change to `them` as `by`, who may: an admin, or the person themself deleting their account.
async fn changed(app: Arc<App>, p: Principal, by: Uuid, them: Uuid, change: db::PersonChange<'static>) -> Reply {
    // Run it to the end even if the caller hangs up, as a post is.
    let done = audit::spawn(async move {
        let done = db::change_person(&app.pool, p.org, by, them, change).await;
        if let Ok(db::PersonChanged::Done(_, revoked)) = &done {
            revoked.iter().for_each(|t| app.forget_token(*t));
            app.directory_changed(p.org);
        }
        done
    })
    .await
    .map_err(|_| ApiError::new(500, "the write was cut short"))??;
    match done {
        db::PersonChanged::Done(a, _) | db::PersonChanged::Same(a) => Ok(Json(person(&a, true))),
        db::PersonChanged::NoSuchPerson => {
            Err(ApiError::new(404, format!("no person in this space has the id {them}")))
        }
        db::PersonChanged::LastAdmin if by == them => {
            Err(ApiError::new(409, "you are the space's only admin; make someone else an admin first"))
        }
        db::PersonChanged::LastAdmin => {
            Err(ApiError::new(409, "they are the space's only admin; make someone else an admin first"))
        }
    }
}

/// Delete one's own account in the org. Every token of theirs stops working at once, this one too, and their
/// runners go with them. Their email is forgotten, with the invites that were sent to it, so nothing here says who
/// they were outside the org. What they said stays, under the name they had.
pub(super) async fn delete_me(State(app): Ctx, p: Principal) -> Reply {
    let Who::Person(me) = p.who else {
        return Err(ApiError::new(403, "only a person has an account to delete"));
    };
    changed(app, p, me, me, db::PersonChange::Delete).await
}

/// Remove a person from the org. Every token of theirs stops working at once. What they said stays.
pub(super) async fn remove_person(State(app): Ctx, p: Principal, Path(them): Path<String>) -> Reply {
    change_person(app, p, &them, db::PersonChange::Remove).await
}

#[derive(Deserialize)]
pub(super) struct NewRole {
    role: String,
}

pub(super) async fn set_role(State(app): Ctx, p: Principal, Path(them): Path<String>, Json(b): Json<NewRole>) -> Reply {
    let role = match role(&b.role)? {
        "admin" => "admin",
        _ => "member",
    };
    change_person(app, p, &them, db::PersonChange::Role(role)).await
}

/// Forget which account at the issuer a person is, so that whoever next proves their email is them. A person is
/// one account and is never made another by signing in, so this is how an admin says that a new account is the same
/// person: theirs was made again at the issuer, or the org moved to another issuer. Their tokens and their runners'
/// are revoked, so the old account keeps nothing.
pub(super) async fn reset_account(State(app): Ctx, p: Principal, Path(them): Path<String>) -> Reply {
    org_admin(&app, p).await?;
    if app.oidc.is_none() {
        return Err(ApiError::new(403, "this server trusts no issuer, so nobody here is an account at one"));
    }
    let them = id(&them)?;
    let done = audit::spawn(async move {
        let done = db::reset_account(&app.pool, p.org, them).await;
        if let Ok(db::Reset::Done(_, revoked)) = &done {
            revoked.iter().for_each(|t| app.forget_token(*t));
            app.directory_changed(p.org);
        }
        done
    })
    .await
    .map_err(|_| ApiError::new(500, "the write was cut short"))??;
    let (a, revoked) = match done {
        db::Reset::Done(a, revoked) => (*a, revoked),
        db::Reset::NoEmail => {
            return Err(ApiError::new(
                409,
                "they have no email, so nobody could prove to be them after a reset, and they would be locked out",
            ));
        }
        db::Reset::NoOne => return Err(ApiError::new(404, format!("no person in this space has the id {them}"))),
    };
    let mut answer = person(&a, true);
    answer["tokens_revoked"] = revoked.len().into();
    Ok(Json(answer))
}

#[derive(Deserialize)]
pub(super) struct NewEmail {
    /// Nothing takes the email away.
    email: Option<String>,
    /// Where an issuer is trusted: an ID token that proves the email.
    id_token: Option<String>,
}

/// Say what a person's email is, so that they can sign in with it. For people made before emails, or by handle alone.
///
/// An email decides who signs in, so whoever gives one gives the account to whoever proves it. Where an issuer is
/// trusted, it is only the person's own to give, with an ID token that proves it: otherwise an admin could give
/// someone's account an address of their own, and sign in as them. An admin may take an email away, which locks the
/// person out and lets no one in. Where no issuer is trusted, an admin gives it: they hand out the invites that sign
/// anyone in, so this gives them nothing more.
pub(super) async fn set_email(
    State(app): Ctx,
    p: Principal,
    Path(them): Path<String>,
    Json(b): Json<NewEmail>,
) -> Reply {
    let them = id(&them)?;
    let mut account = None;
    let address = match (&app.oidc, &b.email, &b.id_token) {
        (_, Some(_), Some(_)) => return Err(ApiError::new(422, "send an `email` or an `id_token`, not both")),
        (_, None, None) => {
            org_admin(&app, p).await?;
            None
        }
        (None, Some(given), None) => {
            org_admin(&app, p).await?;
            Some(email(given)?)
        }
        (None, None, Some(_)) => return Err(ApiError::new(403, "this server trusts no issuer; send the `email`")),
        (Some(_), Some(_), None) => {
            return Err(ApiError::new(
                403,
                "this server signs people in through its issuer, so an email is proved, not given: the person sends an `id_token` for it themself",
            ));
        }
        (Some(oidc), None, Some(id_token)) => {
            if p.who != Who::Person(them) {
                return Err(ApiError::new(403, "only the person themself proves their email"));
            }
            let proved = oidc.prove(id_token).await?;
            // Spent as a sign-in is, and with the same record: otherwise a copy of someone's ID token, used or not,
            // would let anyone in the org put that person's email on their own account, and be who signs in with it.
            if !db::spend_sign_in(&app.pool, p.org, &proved.hash, proved.good_until).await? {
                return Err(ApiError::new(
                    401,
                    "the ID token is refused: it has already been used in this space; sign in again",
                ));
            }
            account = Some((proved.subject, proved.at));
            Some(proved.email)
        }
    };
    let subject = account.as_ref().map(|(subject, _)| subject.as_str());
    let a = db::set_email(&app.pool, p.org, them, address.as_deref(), subject).await.map_err(|e| match e {
        diesel::result::Error::DatabaseError(diesel::result::DatabaseErrorKind::UniqueViolation, _) => {
            ApiError::new(409, "someone else in this space has that email, or is that account at the issuer")
        }
        e => e.into(),
    })?;
    let a = match a {
        db::EmailSet::Done(a, dropped) => {
            // They are no account now, and a token of theirs kept as good here would go on being taken.
            if dropped {
                app.forget_token(Uuid::nil());
            }
            a
        }
        db::EmailSet::OtherAccount => {
            return Err(ApiError::new(
                409,
                "the issuer says that email is a different account's from the one you are here, so it is not yours to take",
            ));
        }
    };
    // They are that account from here, and the issuer has just vouched for it.
    if let (Some((subject, at)), Some(_)) = (&account, &a) {
        db::prove(&app.pool, subject, *at).await?;
        app.proved();
    }
    app.forget_directory(p.org);
    Ok(Json(person(&*a.ok_or(ApiError::new(404, format!("no person in this space has the id {them}")))?, true)))
}

/// The email an admin gives a person they make.
pub(super) fn given(s: Option<&str>) -> Result<Option<String>, ApiError> {
    s.map(email).transpose()
}
