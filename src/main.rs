mod updater;

use reqwest::{Client, Response, Url, header::HeaderValue, redirect::Policy};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{env, net::IpAddr, time::Duration};
use tokio::time::sleep;

const LOCAL_LIMIT: usize = 1024 * 1024;
const POLL_LIMIT: usize = 256 * 1024;
const MAX_RATE: u64 = 3_600_000_000;
type Error = &'static str;

struct Config {
    router: Url,
    local: Url,
    auth: HeaderValue,
    model: String,
    rate: u64,
}

fn endpoint(raw: &str, local: bool) -> Result<Url, Error> {
    let bad = if local {
        "invalid local endpoint"
    } else {
        "invalid router origin"
    };
    let mut url = Url::parse(raw).map_err(|_| bad)?;
    let authority = raw
        .split_once("://")
        .ok_or(bad)?
        .1
        .split('/')
        .next()
        .ok_or(bad)?;
    if authority.is_empty()
        || authority.contains('@')
        || !url.username().is_empty()
        || url.password().is_some()
        || raw.contains('\\')
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
    {
        return Err(bad);
    }
    let literal = if let Some(rest) = authority.strip_prefix('[') {
        rest.split_once(']').map(|(host, _)| host)
    } else {
        authority.split(':').next()
    };
    let loopback = literal
        .and_then(|s| s.parse::<IpAddr>().ok())
        .is_some_and(|ip| ip.is_loopback());
    if local {
        if !loopback || !matches!(url.path(), "/" | "/v1" | "/v1/" | "/v1/chat/completions") {
            return Err(bad);
        }
        url.set_path("/v1/chat/completions");
    } else if url.path() != "/" || (url.scheme() != "https" && !loopback) {
        return Err(bad);
    }
    Ok(url)
}

impl Config {
    fn load() -> Result<Self, Error> {
        let router = endpoint(
            &env::var("SMI_ROUTER_URL").map_err(|_| "set SMI_ROUTER_URL")?,
            false,
        )?;
        let local = endpoint(
            &env::var("SMI_LOCAL_URL").unwrap_or_else(|_| "http://127.0.0.1:8080".into()),
            true,
        )?;
        let token = env::var("SMI_INSTANCE_TOKEN").map_err(|_| "set SMI_INSTANCE_TOKEN")?;
        if token.is_empty() || token.len() > 4096 || !token.bytes().all(|c| c.is_ascii_graphic()) {
            return Err("invalid SMI_INSTANCE_TOKEN");
        }
        let mut auth = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| "invalid SMI_INSTANCE_TOKEN")?;
        auth.set_sensitive(true);
        let model = env::var("SMI_MODEL").map_err(|_| "set SMI_MODEL")?;
        if model.trim().is_empty() || model.len() > 256 || model.chars().any(char::is_control) {
            return Err("invalid SMI_MODEL");
        }
        let rate = env::var("SMI_RATE")
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|r| (1..=MAX_RATE).contains(r))
            .ok_or("SMI_RATE must be an integer from 1 to 3600000000")?;
        Ok(Self {
            router,
            local,
            auth,
            model,
            rate,
        })
    }
}

fn client(seconds: u64) -> Result<Client, Error> {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(seconds))
        .build()
        .map_err(|_| "cannot build HTTP client")
}

#[derive(Deserialize)]
struct Job {
    id: String,
    body: Value,
}

async fn bounded(mut resp: Response, max: usize) -> Result<Vec<u8>, Error> {
    if resp.content_length().is_some_and(|n| n > max as u64) {
        return Err("response too large");
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|_| "response read failed")? {
        if chunk.len() > max - bytes.len() {
            return Err("response too large");
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn allowed(body: &Value, model: &str) -> bool {
    let Some(fields) = body.as_object() else {
        return false;
    };
    if body.get("model").and_then(Value::as_str) != Some(model) {
        return false;
    }
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return false;
    };
    if messages.is_empty()
        || messages.len() > 256
        || !messages.iter().all(|m| {
            m.as_object().is_some_and(|o| o.len() == 2)
                && matches!(
                    m["role"].as_str(),
                    Some("system" | "developer" | "user" | "assistant")
                )
                && m["content"].is_string()
        })
    {
        return false;
    }
    fields.iter().all(|(key, v)| match key.as_str() {
        "model" | "messages" => true,
        "stream" => v.as_bool() == Some(false),
        "n" => v.as_u64() == Some(1),
        "max_tokens" | "max_completion_tokens" => {
            v.as_u64().is_some_and(|n| (1..=131072).contains(&n))
        }
        "temperature" => v.as_f64().is_some_and(|n| (0.0..=2.0).contains(&n)),
        "top_p" => v.as_f64().is_some_and(|n| (0.0..=1.0).contains(&n)),
        "stop" => {
            v.is_string()
                || v.as_array()
                    .is_some_and(|a| a.len() <= 4 && a.iter().all(Value::is_string))
        }
        _ => false,
    })
}

fn error(msg: &str) -> Value {
    json!({"error":{"message":msg}})
}

async fn forward(http: &Client, cfg: &Config, body: &Value) -> (u16, Value) {
    if !allowed(body, &cfg.model) {
        return (400, error("unsupported chat request"));
    }
    let response = match http.post(cfg.local.clone()).json(body).send().await {
        Ok(r) => r,
        Err(e) if e.is_timeout() => return (504, error("local model timed out")),
        Err(_) => return (502, error("local model unavailable")),
    };
    let status = response.status();
    if !status.is_success() {
        return (
            if status.is_client_error() || status.is_server_error() {
                status.as_u16()
            } else {
                502
            },
            error("local model rejected request"),
        );
    }
    let obj = bounded(response, LOCAL_LIMIT)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .filter(Value::is_object);
    match obj {
        Some(o) => (status.as_u16(), o),
        None => (502, error("invalid or oversized local response")),
    }
}

async fn cycle(router: &Client, local: &Client, cfg: &Config) -> Result<bool, Error> {
    let path = |p| cfg.router.join(p).expect("constant absolute path");
    let post = |p| {
        router
            .post(path(p))
            .header(reqwest::header::AUTHORIZATION, cfg.auth.clone())
    };
    let poll = post("/agent/poll")
        .json(&json!({"model":cfg.model,"rate":cfg.rate}))
        .send()
        .await
        .map_err(|_| "router poll failed")?;
    match poll.status().as_u16() {
        204 => return Ok(false),
        200 => (),
        _ => return Err("router rejected poll; check enrollment and configuration"),
    }
    let job: Job = serde_json::from_slice(&bounded(poll, POLL_LIMIT).await?)
        .map_err(|_| "invalid job envelope")?;
    if job.id.is_empty() || job.id.len() > 256 || job.id.chars().any(char::is_control) {
        return Err("invalid job id");
    }
    let (status, body) = forward(local, cfg, &job.body).await;
    let result = json!({"id":job.id, "status":status, "body":body});
    let ack = post("/agent/result")
        .json(&result)
        .send()
        .await
        .map_err(|_| "result delivery unconfirmed")?;
    if !ack.status().is_success() {
        return Err("router rejected result");
    }
    Ok(true)
}

async fn run() -> Result<(), Error> {
    let cfg = Config::load()?;
    let router = client(60)?;
    let local = client(50)?;
    let mut delay = 1;
    loop {
        match cycle(&router, &local, &cfg).await {
            Ok(worked) => {
                delay = 1;
                if !worked {
                    sleep(Duration::from_millis(250)).await;
                }
            }
            Err(msg) => {
                eprintln!("smi-agent: {msg}; polling again in {delay}s");
                sleep(Duration::from_secs(delay)).await;
                delay = (delay * 2).min(30);
            }
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mut args = env::args_os();
    args.next();
    match args.next() {
        None => {
            if let Err(msg) = run().await {
                eprintln!("smi-agent: {msg}");
                std::process::exit(2);
            }
        }
        Some(command) if command == "update" && args.next().is_none() => {
            if let Err(msg) = updater::update().await {
                eprintln!("smi-agent update: {msg}");
                std::process::exit(2);
            }
        }
        Some(command) if command == "--version" || command == "-V" => {
            println!("smi-agent {}", env!("CARGO_PKG_VERSION"));
        }
        Some(command) if command == "--help" || command == "-h" => {
            println!("Usage: smi-agent [update|--version|--help]");
        }
        Some(_) => {
            eprintln!("Usage: smi-agent [update|--version|--help]");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restrict_endpoints() {
        for bad in [
            "http://localhost",
            "https://model.test",
            "http://192.168.1.2",
            "http://[::]",
            "ftp://127.0.0.1",
            "http://2130706433",
            "http://127.0.0.1@evil.test",
            "http://a@127.0.0.1",
            "http://127.0.0.1/admin",
            "http://127.0.0.1/v1?x=1",
            "http://127.0.0.1/#foo",
            "http:///127.0.0.1",
        ] {
            assert!(endpoint(bad, true).is_err(), "{bad}");
        }
        for good in [
            "http://127.0.0.2:1234/v1",
            "https://[::1]/v1/chat/completions",
        ] {
            assert_eq!(endpoint(good, true).unwrap().path(), "/v1/chat/completions");
        }
        assert!(endpoint("https://router.example", false).is_ok());
        assert!(endpoint("http://127.0.0.1:9999", false).is_ok());
        for bad in [
            "http://router.example",
            "https://router.example/admin",
            "https://router.example?redirect=1",
            "https:///bob:pass@router.example",
        ] {
            assert!(endpoint(bad, false).is_err(), "{bad}");
        }
    }

    #[test]
    fn restrict_model_and_request_shape() {
        let base = json!({"model":"m","messages":[{"role":"user","content":"hi"}]});
        assert!(allowed(&base, "m"));
        for (key, value) in [
            ("stream", json!(true)),
            ("stream", json!("false")),
            ("model", json!("m2")),
            ("url", json!("http://elsewhere")),
            ("tools", json!([])),
            ("messages", json!([{"role":"user","content":[]}])),
            (
                "messages",
                json!([{"role":"user","content":"hi","extra":true}]),
            ),
            ("messages", json!([])),
            ("temperature", json!(2.1)),
            ("top_p", json!(-0.1)),
            ("n", json!(2)),
            ("max_tokens", json!(0)),
            ("stop", json!([1])),
        ] {
            let mut invalid = base.clone();
            invalid[key] = value;
            assert!(!allowed(&invalid, "m"), "{key}");
        }
        let mut valid = base;
        for (key, value) in [
            ("max_tokens", json!(32)),
            ("temperature", json!(0.5)),
            ("top_p", json!(0.95)),
            ("n", json!(1)),
            ("stream", json!(false)),
            ("stop", json!(["STOP"])),
        ] {
            valid[key] = value;
        }
        assert!(allowed(&valid, "m"));
    }
}
