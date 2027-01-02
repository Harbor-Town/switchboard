//! Asking an extension, which is an MCP server, over MCP's HTTP transport: what tools it has, and what one of them
//! answers. Each time is a session of its own, so nothing is kept between two calls and any instance can make one.
//!
//! The server is told that Harbor is asking, the tool and its arguments. It is not told for whom.

use reqwest::header::{ACCEPT, CONTENT_TYPE};
use serde_json::{Value, json};

use crate::outside::{client, read_up_to};

/// The newest version of MCP this speaks. A server that does not know it answers with the one it does.
const VERSION: &str = "2025-06-18";
/// The most one answer can be, in bytes.
const ANSWER_MAX: usize = 1 << 20;
/// The most pages of tools that are read.
const PAGES_MAX: usize = 20;

struct Session<'a> {
    url: &'a str,
    key: Option<&'a str>,
    id: Option<String>,
    version: Option<String>,
    next: u64,
}

impl Session<'_> {
    async fn send(&mut self, message: &Value) -> Result<reqwest::Response, String> {
        let mut ask = client().post(self.url).header(ACCEPT, "application/json, text/event-stream").json(message);
        if let Some(key) = self.key {
            ask = ask.bearer_auth(key);
        }
        if let Some(id) = &self.id {
            ask = ask.header("mcp-session-id", id);
        }
        if let Some(version) = &self.version {
            ask = ask.header("mcp-protocol-version", version);
        }
        let answer = ask.send().await.map_err(|e| unreached(&e))?;
        match answer.status().as_u16() {
            200..=299 => Ok(answer),
            401 | 403 if self.key.is_some() => Err("it did not take the key".into()),
            401 | 403 => Err("it wants a key".into()),
            404 | 405 => Err("there is no MCP server at that address".into()),
            other => Err(format!("it answered {other}")),
        }
    }

    /// Ask, and wait for the answer.
    async fn ask(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next += 1;
        let id = self.next;
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let mut answer = self.send(&message).await?;
        if let Some(session) = answer.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
            self.id = Some(session.to_owned());
        }
        let streams =
            answer.headers().get(CONTENT_TYPE).is_some_and(|t| t.as_bytes().starts_with(b"text/event-stream"));
        let said = if streams {
            // A stream can stay open after the answer, so it is read only as far as that.
            let mut read = Vec::new();
            loop {
                if let Some(said) = answered(&read, id) {
                    break said;
                }
                match answer.chunk().await.map_err(|e| unreached(&e))? {
                    Some(more) if read.len() + more.len() <= ANSWER_MAX => read.extend_from_slice(&more),
                    Some(_) => return Err("its answer is too long".into()),
                    None => {
                        read.extend_from_slice(b"\n\n");
                        break answered(&read, id).ok_or("it ended without an answer")?;
                    }
                }
            }
        } else {
            let read = read_up_to(answer, ANSWER_MAX).await?;
            serde_json::from_slice(&read).map_err(|_| "there is no MCP server at that address".to_owned())?
        };
        if let Some(e) = said.get("error").filter(|e| !e.is_null()) {
            return Err(format!("it said: {}", e["message"].as_str().unwrap_or("an error")));
        }
        said.get("result").cloned().ok_or("there is no MCP server at that address".into())
    }

    async fn open<'a>(url: &'a str, key: Option<&'a str>) -> Result<(Session<'a>, Value), String> {
        let mut s = Session { url, key, id: None, version: None, next: 0 };
        let who = json!({"name": "harbor", "version": env!("CARGO_PKG_VERSION")});
        let hello =
            s.ask("initialize", json!({"protocolVersion": VERSION, "capabilities": {}, "clientInfo": who})).await?;
        s.version = Some(hello["protocolVersion"].as_str().unwrap_or(VERSION).to_owned());
        s.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await?;
        Ok((s, hello))
    }

    /// Say that the session is over, where the server keeps one. Nothing waits on it.
    fn close(self) {
        let Some(id) = self.id else { return };
        let mut bye = client().delete(self.url).header("mcp-session-id", id);
        if let Some(key) = self.key {
            bye = bye.bearer_auth(key);
        }
        tokio::spawn(async move { bye.send().await.map(drop) });
    }
}

/// Why a server was not reached, without its address, which can be one on a private network.
fn unreached(e: &reqwest::Error) -> String {
    if e.is_timeout() { "it did not answer in time".into() } else { "it could not be reached".into() }
}

/// The answer to request `id` among the events read so far, if it has come whole.
fn answered(read: &[u8], id: u64) -> Option<Value> {
    let text = String::from_utf8_lossy(read).replace("\r\n", "\n");
    let whole = &text[..text.rfind("\n\n")?];
    whole.split("\n\n").find_map(|event| {
        let data: Vec<&str> =
            event.lines().filter_map(|l| l.strip_prefix("data:")).map(|d| d.strip_prefix(' ').unwrap_or(d)).collect();
        let said: Value = serde_json::from_str(&data.join("\n")).ok()?;
        (said["id"] == id && said.get("method").is_none()).then_some(said)
    })
}

/// What an MCP server calls itself, and its tools as it lists them.
pub async fn look(url: &str, key: Option<&str>) -> Result<(Option<String>, Vec<Value>), String> {
    let (mut s, hello) = Session::open(url, key).await?;
    let mut tools = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..PAGES_MAX {
        let page = s.ask("tools/list", cursor.as_ref().map_or_else(|| json!({}), |c| json!({"cursor": c}))).await?;
        tools.extend(page["tools"].as_array().into_iter().flatten().cloned());
        let next = page["nextCursor"].as_str().map(str::to_owned);
        // One that names the same page again has no more.
        let over = next.is_none() || next == cursor;
        cursor = next;
        if over {
            break;
        }
    }
    s.close();
    let info = &hello["serverInfo"];
    Ok((info["title"].as_str().or(info["name"].as_str()).map(str::to_owned), tools))
}

/// Call a tool. The answer is as MCP gives it: `{"content": [...], "isError"?}`.
pub async fn call(url: &str, key: Option<&str>, tool: &str, arguments: &Value) -> Result<Value, String> {
    let (mut s, _) = Session::open(url, key).await?;
    let answer = s.ask("tools/call", json!({"name": tool, "arguments": arguments})).await;
    s.close();
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_found_in_a_stream_once_it_is_whole() {
        let other = "event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\r\n\r\n";
        let ours = "data: {\"jsonrpc\":\"2.0\",\ndata: \"id\":2,\"result\":{\"a\":1}}\n";
        assert_eq!(answered(other.as_bytes(), 2), None);
        assert_eq!(answered(format!("{other}{ours}").as_bytes(), 2), None, "its last line has not come");
        let whole = format!("{other}{ours}\n");
        assert_eq!(answered(whole.as_bytes(), 2).unwrap()["result"], json!({"a": 1}));
        assert_eq!(answered(whole.as_bytes(), 3), None, "another request's");
    }
}
