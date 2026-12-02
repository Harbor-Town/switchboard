//! Load on a running switchboard, through its real API: posts over HTTP, delivery over WebSockets.
//!
//!   load [--url http://127.0.0.1:4600] [--orgs 1] [--posters 32] [--subs 100] [--secs 5]
//!
//! Each org gets `posters` callers posting messages back to back and `subs` WebSocket listeners. It reports posts
//! per second, how long a post call took, and how long after the post was sent each listener had the message.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use futures_util::StreamExt;
use serde_json::{Value, json};

fn arg<T: std::str::FromStr>(name: &str, default: T) -> T {
    let args: Vec<String> = std::env::args().collect();
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn pct(sorted: &[u64], p: f64) -> f64 {
    if sorted.is_empty() { 0.0 } else { sorted[((sorted.len() - 1) as f64 * p) as usize] as f64 / 1000.0 }
}

async fn post(http: &reqwest::Client, url: String, token: &str, body: Value) -> Result<Value> {
    let r = http.post(url).bearer_auth(token).json(&body).send().await?;
    if !r.status().is_success() {
        bail!("{} {}", r.status(), r.text().await?);
    }
    Ok(r.json().await?)
}

#[tokio::main]
async fn main() -> Result<()> {
    let url: String = arg("--url", "http://127.0.0.1:4600".to_owned());
    let (orgs, posters, subs, secs): (usize, usize, usize, u64) =
        (arg("--orgs", 1), arg("--posters", 32), arg("--subs", 100), arg("--secs", 5));
    let admin = std::env::var("SB_ADMIN_TOKEN").unwrap_or("dev-admin".into());
    let http = reqwest::Client::new();
    let run = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis();

    let t0 = Instant::now();
    let stop = Arc::new(AtomicBool::new(false));
    let received = Arc::new(AtomicU64::new(0));
    let (mut post_tasks, mut sub_tasks) = (Vec::new(), Vec::new());
    for o in 0..orgs {
        let slug = format!("load-{run}-{o}");
        let org = post(&http, format!("{url}/v1/admin/orgs"), &admin, json!({"slug": slug, "name": slug})).await?["id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let a = post(&http, format!("{url}/v1/admin/orgs/{org}/people"), &admin, json!({"handle": "a", "name": "A"}))
            .await?;
        let b = post(&http, format!("{url}/v1/admin/orgs/{org}/people"), &admin, json!({"handle": "b", "name": "B"}))
            .await?["id"]
            .clone();
        let token = a["token"].as_str().unwrap().to_owned();

        for _ in 0..subs {
            let mut req = tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(format!(
                "{}/v1/stream",
                url.replacen("http", "ws", 1)
            ))?;
            req.headers_mut().insert("authorization", format!("Bearer {token}").parse()?);
            let (mut ws, _) = tokio_tungstenite::connect_async(req).await?;
            let (stop, received) = (stop.clone(), received.clone());
            sub_tasks.push(tokio::spawn(async move {
                let mut lat = Vec::new();
                // Keep reading for a moment after the posters stop, so the last messages are counted.
                while let Ok(Some(Ok(frame))) = tokio::time::timeout(Duration::from_millis(500), ws.next()).await {
                    let Ok(text) = frame.to_text() else { continue };
                    let Ok(e) = serde_json::from_str::<Value>(text) else { continue };
                    if let Some(sent) = e["body"]["text"].as_str().and_then(|t| t.parse::<u64>().ok()) {
                        lat.push((t0.elapsed().as_micros() as u64).saturating_sub(sent));
                        received.fetch_add(1, Ordering::Relaxed);
                    }
                    if stop.load(Ordering::Relaxed) && lat.is_empty() {
                        break;
                    }
                }
                lat
            }));
        }
        for _ in 0..posters {
            let (http, url, token, stop, b) = (http.clone(), url.clone(), token.clone(), stop.clone(), b.clone());
            post_tasks.push(tokio::spawn(async move {
                let mut took = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    let sent = Instant::now();
                    // The text is the send time, so a listener can tell how long the message took to reach it.
                    let body = json!({"to": [b], "text": t0.elapsed().as_micros().to_string()});
                    if post(&http, format!("{url}/v1/messages"), &token, body).await.is_ok() {
                        took.push(sent.elapsed().as_micros() as u64);
                    }
                }
                took
            }));
        }
    }

    let started = Instant::now();
    tokio::time::sleep(Duration::from_secs(secs)).await;
    stop.store(true, Ordering::Relaxed);
    let elapsed = started.elapsed().as_secs_f64();

    let mut took = Vec::new();
    for t in post_tasks {
        took.extend(t.await?);
    }
    let mut lat = Vec::new();
    for t in sub_tasks {
        lat.extend(t.await?);
    }
    took.sort_unstable();
    lat.sort_unstable();
    let expected = took.len() as u64 * subs as u64;
    println!("{orgs} org(s) x {posters} posters x {subs} listeners, {secs} s");
    println!("  posts       {:>9.0} /s   ({} posts)", took.len() as f64 / elapsed, took.len());
    println!("  post call   p50 {:>7.2} ms   p99 {:>7.2} ms", pct(&took, 0.5), pct(&took, 0.99));
    println!(
        "  deliveries  {:>9.0} /s   ({} of {} expected)",
        lat.len() as f64 / elapsed,
        received.load(Ordering::Relaxed),
        expected
    );
    println!("  post to listener   p50 {:>7.2} ms   p99 {:>7.2} ms", pct(&lat, 0.5), pct(&lat, 0.99));
    Ok(())
}
