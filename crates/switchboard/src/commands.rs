//! What whoever runs the server can do from its own command line, beside it: `docker exec <container> switchboard
//! admin add ann@example.com --org acme`. It reads the server's settings and goes straight to its database, so it
//! needs no token, and every running instance hears of what it changes. Each can be run again with nothing more
//! happening, as a deploy does.
//!
//! From elsewhere, such as CI, the same is `POST /v1/admin/orgs` and `POST /v1/admin/orgs/{id}/allowed`.

use anyhow::{Result, anyhow, bail};

use crate::{ApiError, Config, api, db};

pub const USAGE: &str = "\
switchboard                                    run the server
switchboard org add <slug> [--name <name>]     make an org, if it is not there
switchboard admin add <email>... --org <slug or id>  let them sign in to the org as an admin; whoever is in it is made one
switchboard member add <email>... --org <slug or id> let them sign in to the org as a member
    --bring-back                               and those among them who were removed from it, too
switchboard audit export [--day <yyyy-mm-dd>]  print the audit log, one JSON object a line: all of it, or one day's (UTC)
switchboard telemetry show                     print the usage report this server sends its makers, or would if it were on
switchboard telemetry forget                   drop the random id its reports are under; the next has a new one
switchboard --version";

fn said(e: ApiError) -> anyhow::Error {
    anyhow!(e.1)
}

/// Take `--<name> <value>` out of the arguments.
fn take(args: &mut Vec<String>, name: &str) -> Result<Option<String>> {
    let Some(i) = args.iter().position(|a| a == name) else { return Ok(None) };
    if i + 1 >= args.len() {
        bail!("{name} needs a value\n\n{USAGE}");
    }
    let value = args.remove(i + 1);
    args.remove(i);
    Ok(Some(value))
}

/// Do what these arguments ask. Gives what to print.
pub async fn run(mut args: Vec<String>, cfg: &Config) -> Result<String> {
    let (org, name) = (take(&mut args, "--org")?, take(&mut args, "--name")?);
    let day = take(&mut args, "--day")?;
    let bring_back = args.iter().position(|a| a == "--bring-back").map(|i| args.remove(i)).is_some();
    if let Some(unknown) = args.iter().find(|a| a.starts_with('-')) {
        bail!("no option {unknown}\n\n{USAGE}");
    }
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let pool = db::pool(&cfg.database_url, &cfg.database_tls, 1)?;
    if let Some(day) = &day {
        anyhow::ensure!(words == ["audit", "export"], "--day is for `switchboard audit export`\n\n{USAGE}");
        anyhow::ensure!(
            day.parse::<chrono::NaiveDate>().is_ok(),
            "--day: `{day}` is not a day, written like 2026-01-31"
        );
    }
    if words == ["audit", "export"] && org.is_none() && name.is_none() && !bring_back {
        // Printed as it is read: a log of years is not held whole to be printed at the end.
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        let mut printed = Ok(());
        crate::audit::export(&pool, day.and_then(|d| d.parse().ok()), |line| {
            if printed.is_ok() {
                printed = writeln!(out, "{line}");
            }
        })
        .await?;
        printed.and_then(|()| out.flush())?;
        return Ok(String::new());
    }
    match (words.as_slice(), org) {
        (["telemetry", "show"], None) if name.is_none() && !bring_back => {
            let report = crate::telemetry::report(&pool, crate::telemetry::About::of(cfg)).await?;
            let sent = if cfg.telemetry.on {
                format!("Sent once a day to {}, and this is all of it:", crate::telemetry::place(&cfg.telemetry.url))
            } else {
                "Not sent: usage reports are off (SB_TELEMETRY). Were they on, this would be all of it:".into()
            };
            Ok(format!("{sent}\n{}", serde_json::to_string_pretty(&report)?))
        }
        (["telemetry", "forget"], None) if name.is_none() && !bring_back => {
            Ok(if crate::telemetry::forget(&pool).await? {
                "the id is dropped: the next report, if any is sent, is a day after the last and under a new one".into()
            } else {
                "there is no id: no report was ever shown or sent".into()
            })
        }
        (["org", "add", slug], None) if !bring_back => {
            let slug = api::new_slug(slug).map_err(said)?;
            if db::org_named(&pool, slug).await?.is_some() {
                return Ok(format!("{slug} is there already"));
            }
            let name = name.as_deref().unwrap_or(slug);
            db::create_org(&pool, slug, api::name("name", name).map_err(said)?).await?;
            Ok(format!("{slug} is made"))
        }
        ([role @ ("admin" | "member"), "add", emails @ ..], Some(slug)) if !emails.is_empty() && name.is_none() => {
            if cfg.oidc.is_none() {
                bail!("this server trusts no issuer to say whose an email is, so people join by an invite's link");
            }
            let emails = emails.iter().map(|e| api::email(e)).collect::<Result<Vec<_>, _>>().map_err(said)?;
            let Some((org, _, _)) = db::org_said(&pool, db::Said::of(&slug)).await? else {
                bail!("there is no org {slug}: make it with `harbor org add {slug}`");
            };
            let done = db::allow(&pool, org, None, &emails, role, bring_back)
                .await?
                .ok_or(anyhow!("there is no org {slug}"))?;
            let lines = emails.iter().zip(done).map(|(email, done)| match done {
                db::AllowedAs::Allowed => format!("{email} can sign in to {slug}"),
                db::AllowedAs::MadeAdmin => format!("{email} is an admin of {slug} now"),
                db::AllowedAs::Removed => {
                    format!("{email} was removed from {slug} and stays out, without --bring-back")
                }
                db::AllowedAs::AlreadyIn => format!("{email} is in {slug} already"),
            });
            Ok(lines.collect::<Vec<_>>().join("\n"))
        }
        _ => bail!("{USAGE}"),
    }
}

#[cfg(test)]
mod tests {
    use harbor_sdk::commands::{Owner, of};

    /// `harbor` hands a line to this program by its first word, so what this program does and what `harbor` hands it
    /// must be the same words.
    #[test]
    fn harbor_hands_over_the_commands_there_are_and_no_other() {
        let mut here: Vec<_> = super::USAGE
            .lines()
            .filter_map(|l| l.strip_prefix("switchboard ")?.split_whitespace().next())
            .filter(|w| !w.starts_with('-') && *w != "run")
            .collect();
        here.sort_unstable();
        here.dedup();
        let mut listed: Vec<_> = of(Owner::Switchboard).collect();
        listed.sort_unstable();
        assert_eq!(here, listed);
    }
}
