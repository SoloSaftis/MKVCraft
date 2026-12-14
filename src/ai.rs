//! OpenAI-compatible chat. Provider presets and streaming adapted from Craft Anything
//! (crates/ai/src/openai.rs and providers.rs, 6135cd20). See THIRD-PARTY.txt.
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};
use zeroize::Zeroizing;

pub type Secret = Zeroizing<String>;
type Result<T> = std::result::Result<T, &'static str>;
pub const PROVIDERS: &[(&str, &str, &str)] = &[
    ("Ollama", "http://127.0.0.1:11434/v1", ""),
    ("LM Studio", "http://127.0.0.1:1234/v1", ""),
    ("llama.cpp", "http://127.0.0.1:8080/v1", ""),
    ("vLLM", "http://127.0.0.1:8000/v1", ""),
    ("OpenAI", "https://api.openai.com/v1", "OPENAI_API_KEY"),
    (
        "OpenRouter",
        "https://openrouter.ai/api/v1",
        "OPENROUTER_API_KEY",
    ),
    (
        "Gemini",
        "https://generativelanguage.googleapis.com/v1beta/openai",
        "GEMINI_API_KEY",
    ),
    (
        "DeepSeek",
        "https://api.deepseek.com/v1",
        "DEEPSEEK_API_KEY",
    ),
    ("Mistral", "https://api.mistral.ai/v1", "MISTRAL_API_KEY"),
    ("Groq", "https://api.groq.com/openai/v1", "GROQ_API_KEY"),
];

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub base: String,
    pub model: String,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            base: PROVIDERS[0].1.into(),
            model: String::new(),
        }
    }
}
impl Config {
    pub fn provider(&self) -> (&'static str, &'static str) {
        PROVIDERS
            .iter()
            .find(|p| p.1 == self.base)
            .map(|p| (p.0, p.2))
            .unwrap_or(("Custom", ""))
    }
    pub fn validate(&self) -> Result<()> {
        let base = &self.base;
        let bad="Use a clean HTTPS base URL or a local loopback server. Omit credentials, query and fragment.";
        if base.len() > 512
            || !base.is_ascii()
            || base.contains(['@', '?', '#', '\\', '%'])
            || base
                .bytes()
                .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
        {
            return Err(bad);
        }
        let uri = base.parse::<ureq::http::Uri>().map_err(|_| bad)?;
        let host = uri.host().ok_or(bad)?;
        if host.is_empty()
            || !(base.starts_with("https://")
                || (base.starts_with("http://")
                    && matches!(host, "127.0.0.1" | "[::1]" | "localhost")))
        {
            return Err(bad);
        }
        if base.trim_end_matches('/').ends_with("/chat/completions") {
            return Err("Enter the API base without /chat/completions.");
        }
        if self.model.len() > 200
            || self
                .model
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            return Err("Use a model ID up to 200 bytes with no spaces.");
        }
        Ok(())
    }
}

pub enum Event {
    Models(Vec<String>),
    Delta(String),
    Finished(Result<()>),
}
pub struct Task {
    pub events: mpsc::Receiver<Event>,
    stop: Arc<AtomicBool>,
}
impl Task {
    pub fn cancel(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
    pub fn cancelled(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}
impl Drop for Task {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub fn start(
    config: Config,
    key: Secret,
    conversation: Option<Vec<(String, String)>>,
) -> Result<Task> {
    config.validate()?;
    let (tx, events) = mpsc::sync_channel(128);
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    std::thread::Builder::new()
        .name("ai-request".into())
        .spawn(move || {
            let send = |event| {
                if flag.load(Ordering::Relaxed) {
                    return Err("Stopped.");
                }
                tx.send(event).map_err(|_| "Chat closed.")
            };
            let result = request(&config, key, conversation, send);
            let _ = tx.send(Event::Finished(result));
        })
        .map_err(|_| "Could not start the AI request.")?;
    Ok(Task { events, stop })
}

fn request(
    config: &Config,
    mut key: Secret,
    conversation: Option<Vec<(String, String)>>,
    send: impl Fn(Event) -> Result<()>,
) -> Result<()> {
    config.validate()?;
    let env = config.provider().1;
    if key.is_empty() && !env.is_empty() {
        *key = std::env::var(env).map_err(|_| {
            "Enter an API key in Settings → AI or set the provider’s environment variable."
        })?;
        if key.is_empty() {
            return Err("The API key is empty.");
        }
    }
    if key.len() > 4096 || !key.bytes().all(|c| c.is_ascii_graphic()) {
        return Err("Check the API key for spaces or invalid characters.");
    }
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .max_redirects(0)
            .proxy(None)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(Duration::from_secs(if conversation.is_some() {
                120
            } else {
                20
            })))
            .build(),
    );
    let url = config.base.trim_end_matches('/');
    let auth = if key.is_empty() {
        None
    } else {
        let mut value = ureq::http::HeaderValue::from_str(&format!("Bearer {}", key.as_str()))
            .map_err(|_| "Invalid API key.")?;
        value.set_sensitive(true);
        Some(value)
    };
    let listing = conversation.is_none();
    let mut response=if let Some(turns)=conversation {
        if config.model.is_empty(){return Err("Choose a model in Settings → AI.");}
        let mut messages=vec![json!({"role":"system","content":"You are a concise MKVCraft assistant for disc backups, MKV tracks, settings and playback. You can only offer advice. You cannot inspect hardware, files or logs or execute actions. Never request credentials, serial numbers or keys. Never name or recommend firmware files, revisions, downloads or flashing instructions. Direct firmware questions to the MKVCraft Firmware panel. Keep working LibreDrive firmware. LibreDrive support alone does not prove UHD capability."})];
        for (question,answer) in turns {
            messages.push(json!({"role":"user","content":question}));
            if !answer.is_empty(){messages.push(json!({"role":"assistant","content":answer}));}
        }
        let body=json!({"model":config.model,"messages":messages,"stream":true}).to_string();
        if body.len()>256*1024 {return Err("Conversation too long. Start a new chat.");}
        let mut req=agent.post(format!("{url}/chat/completions")).header("Content-Type","application/json");
        if let Some(v)=auth{req=req.header("Authorization",v);}
        req.send(body.as_bytes())
    }else{
        let mut req=agent.get(format!("{url}/models"));
        if let Some(v)=auth{req=req.header("Authorization",v);}
        req.call()
    }.map_err(|_|"Cannot reach the AI server. Check the address, TLS and server availability.")?;
    match response.status().as_u16() {
        200 => {}
        401 | 403 => return Err("Access denied. Check the API key and provider permissions."),
        429 => return Err("Provider limit reached. Check your quota or try later."),
        300..=399 => return Err("Redirect blocked. Enter the final API address."),
        _ if listing => {
            return Err("Cannot list models. Check the base URL or enter a model ID manually.")
        }
        _ => return Err("Provider rejected the request. Check the model and chat API support."),
    }
    let mut body = response
        .body_mut()
        .with_config()
        .limit(4 * 1024 * 1024)
        .reader();
    let invalid = "Unexpected AI response. Check that the server supports the OpenAI chat API.";
    if listing {
        let mut data = Vec::new();
        body.read_to_end(&mut data).map_err(|_| invalid)?;
        let v: Value = serde_json::from_slice(&data).map_err(|_| invalid)?;
        let mut ids: Vec<_> = v["data"]
            .as_array()
            .ok_or(invalid)?
            .iter()
            .filter_map(|m| m["id"].as_str())
            .filter(|s| !s.is_empty() && s.len() <= 200 && s.bytes().all(|b| b.is_ascii_graphic()))
            .take(2048)
            .map(str::to_owned)
            .collect();
        ids.sort();
        ids.dedup();
        if ids.is_empty() {
            return Err("No models available. Load a model on the server or enter its ID.");
        }
        return send(Event::Models(ids));
    }
    read_reply(body, send)
}

fn read_reply(body: impl Read, send: impl Fn(Event) -> Result<()>) -> Result<()> {
    let invalid = "Incomplete or unsupported AI reply. Try a different chat model.";
    let mut written = 0;
    let mut complete = false;
    for line in BufReader::new(body).lines() {
        let line = line.map_err(|_| invalid)?;
        let data = if let Some(s) = line.strip_prefix("data:") {
            s.trim()
        } else if line.starts_with('{') {
            line.trim()
        } else {
            continue;
        };
        if data == "[DONE]" {
            complete = true;
            break;
        }
        let value: Value = serde_json::from_str(data).map_err(|_| invalid)?;
        if value.get("error").is_some() {
            return Err("The provider stopped the response.");
        }
        let c = &value["choices"][0];
        let full = c["message"]["content"].as_str();
        if let Some(text) = c["delta"]["content"]
            .as_str()
            .or(full)
            .filter(|s| !s.is_empty())
        {
            written += text.len();
            if written > 64 * 1024 {
                return Err("Reply too long. Ask a shorter question.");
            }
            send(Event::Delta(text.to_owned()))?;
        }
        if full.is_some() || c["finish_reason"].is_string() {
            complete = true;
            break;
        }
    }
    if written == 0 || !complete {
        return Err(invalid);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn endpoint_and_secret_boundaries() {
        for base in [
            "http://example.org",
            "https://user:pass@example.com",
            "http://127.0.0.1.evil.test",
            "https://example.org?key=secret",
            "http://localhost@bad.invalid",
            "file:///path",
            "http://localhost\\@bad.invalid",
            "https://example.com/#key",
        ] {
            assert!(
                Config {
                    base: base.into(),
                    model: String::new()
                }
                .validate()
                .is_err(),
                "{base}"
            );
        }
        for (_, base, _) in PROVIDERS {
            assert!(Config {
                base: base.to_string(),
                model: String::new()
            }
            .validate()
            .is_ok());
        }
        let custom = Config {
            base: "https://api.openai.com.invalid/v1".into(),
            model: String::new(),
        };
        assert!(custom.provider().1.is_empty());
    }
    #[test]
    fn local_stream_and_request() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let config = Config {
            base: format!("http://{}/v1", listener.local_addr().unwrap()),
            model: "test".into(),
        };
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(4)))
                .unwrap();
            let mut reader = BufReader::new(&stream);
            let mut header = String::new();
            while !header.ends_with("\r\n\r\n") {
                assert!(reader.read_line(&mut header).unwrap() > 0);
            }
            assert!(header.starts_with("POST /v1/chat/completions "));
            let lower = header.to_ascii_lowercase();
            assert!(lower.contains("authorization: bearer example"));
            let size = lower
                .lines()
                .find_map(|s| s.strip_prefix("content-length: "))
                .unwrap()
                .parse::<usize>()
                .unwrap();
            let mut body = vec![0; size];
            reader.read_exact(&mut body).unwrap();
            let v: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v["messages"][2]["content"], "previous answer");
            assert_eq!(v["messages"][3]["content"], "new question");
            assert_eq!(v["model"], "test");
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            for word in ["Hello", " there"] {
                writeln!(
                    stream,
                    "data: {}\n",
                    json!({"choices":[{"delta":{"content":word}}]})
                )
                .unwrap();
            }
            writeln!(stream, "data: [DONE]\n").unwrap();
        });
        let task = start(
            config,
            Secret::new("example".into()),
            Some(vec![
                ("first".into(), "previous answer".into()),
                ("new question".into(), String::new()),
            ]),
        )
        .unwrap();
        let mut answer = String::new();
        loop {
            match task.events.recv_timeout(Duration::from_secs(5)).unwrap() {
                Event::Finished(r) => {
                    r.unwrap();
                    break;
                }
                Event::Delta(t) => answer.push_str(&t),
                _ => panic!("unexpected model event"),
            }
        }
        server.join().unwrap();
        assert_eq!(answer, "Hello there");
    }
    #[test]
    fn rejects_broken_streams_and_hides_server_errors() {
        for data in [
            "data: {",
            "data: [DONE]\n",
            r#"data: {"error":"private error trace"}"#,
            r#"data: {"choices":[{"delta":{"content":"partial"}}]}"#,
        ] {
            assert!(!read_reply(data.as_bytes(), |_| Ok(()))
                .unwrap_err()
                .contains("private"));
        }
    }
    #[test]
    fn model_discovery_and_redirects() {
        for status in ["200 OK", "302 Found", "401 Unauthorized"] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let config = Config {
                base: format!("http://{}/v1", listener.local_addr().unwrap()),
                model: String::new(),
            };
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(4)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let mut header = String::new();
                while !header.ends_with("\r\n\r\n") {
                    assert!(reader.read_line(&mut header).unwrap() > 0);
                }
                assert!(header.starts_with("GET /v1/models "));
                assert!(!header.to_ascii_lowercase().contains("authorization:"));
                let body =
                    r#"{"data":[{"id":"two"},{"id":"one"},{"id":"one"},{"id":"bad\nname"}]}"#;
                write!(stream,"HTTP/1.1 {status}\r\nContent-Type: application/json\r\nLocation: /other\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            });
            let task = start(config, Secret::default(), None).unwrap();
            let next = || task.events.recv_timeout(Duration::from_secs(5)).unwrap();
            if status == "200 OK" {
                let Event::Models(ids) = next() else {
                    panic!("missing models")
                };
                assert_eq!(ids, ["one", "two"]);
                assert!(matches!(next(), Event::Finished(Ok(()))));
            } else {
                let Event::Finished(Err(message)) = next() else {
                    panic!("expected error")
                };
                assert!(message.starts_with(if status == "302 Found" {
                    "Redirect"
                } else {
                    "Access denied"
                }));
            }
            server.join().unwrap();
        }
    }
    #[test]
    fn stopping_discards_following_deltas() {
        let data=b"data: {\"choices\":[{\"delta\":{\"content\":\"one\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"two\"}}]}\n\ndata: [DONE]\n\n";
        let count = std::cell::Cell::new(0);
        let result = read_reply(&data[..], |_| {
            count.set(count.get() + 1);
            Err("Stopped.")
        });
        assert_eq!(result.unwrap_err(), "Stopped.");
        assert_eq!(count.get(), 1);
    }
}
