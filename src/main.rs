mod service;
mod setup;
mod updater;

use reqwest::{Client, Response, Url, header::HeaderValue, redirect::Policy};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{env, net::IpAddr, time::Duration};
use tokio::time::sleep;

const LOCAL_LIMIT: usize = 1024 * 1024;
const POLL_LIMIT: usize = 256 * 1024;
type Error = &'static str;

struct Config {
    router: Url,
    local: Option<Url>,
    wanted: Url,
    auth: HeaderValue,
    preferred_model: Option<String>,
    model: String,
    native_model: String,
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

fn local_origin(raw: &str) -> Result<Url, Error> {
    let mut url = endpoint(raw, true)?;
    url.set_path("/");
    Ok(url)
}

fn catalog_endpoint(raw: &str) -> Result<Url, Error> {
    let url = Url::parse(raw).map_err(|_| "invalid wanted-model catalog URL")?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/api/models/wanted"
        || !url.has_host()
        || !matches!(url.scheme(), "http" | "https")
    {
        return Err("invalid wanted-model catalog URL");
    }
    let loopback = url
        .host_str()
        .and_then(|host| host.parse::<IpAddr>().ok())
        .is_some_and(|ip| ip.is_loopback());
    if url.scheme() != "https" && !loopback {
        return Err("invalid wanted-model catalog URL");
    }
    Ok(url)
}

fn valid_model(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 256
        && model
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._:/-".contains(&c))
}

impl Config {
    fn load() -> Result<Self, Error> {
        let saved = setup::read()?;
        let get = |key: &str| env::var(key).ok().or_else(|| saved.get(key).cloned());
        if saved.contains_key("SMI_INSTANCE_TOKEN")
            && env::var_os("SMI_INSTANCE_TOKEN").is_none()
            && get("SMI_ROUTER_URL").as_ref() != saved.get("SMI_ROUTER_URL")
        {
            return Err("set SMI_INSTANCE_TOKEN when overriding the saved router");
        }
        Self::from_settings(get)
    }

    fn from_settings(get: impl Fn(&str) -> Option<String>) -> Result<Self, Error> {
        let router = endpoint(
            &get("SMI_ROUTER_URL").ok_or("run `smi-agent install` or set SMI_ROUTER_URL")?,
            false,
        )?;
        let local = get("SMI_LOCAL_URL")
            .map(|raw| local_origin(&raw))
            .transpose()?;
        let wanted =
            catalog_endpoint(&get("SMI_WANTED_MODELS_URL").ok_or("set SMI_WANTED_MODELS_URL")?)?;
        let token = get("SMI_INSTANCE_TOKEN").ok_or("set SMI_INSTANCE_TOKEN")?;
        if token.is_empty() || token.len() > 4096 || !token.bytes().all(|c| c.is_ascii_graphic()) {
            return Err("invalid SMI_INSTANCE_TOKEN");
        }
        let mut auth = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| "invalid SMI_INSTANCE_TOKEN")?;
        auth.set_sensitive(true);
        let preferred_model = get("SMI_MODEL");
        if preferred_model
            .as_deref()
            .is_some_and(|model| !valid_model(model))
        {
            return Err("invalid SMI_MODEL");
        }
        Ok(Self {
            router,
            local,
            wanted,
            auth,
            preferred_model,
            model: String::new(),
            native_model: String::new(),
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Provider {
    OpenAi,
    Ollama,
}

struct LocalBackend {
    chat: Url,
    provider: Provider,
    models: Vec<String>,
}

// The router meters the canonical model ID; each local server may name the same
// weights differently. The catalog declares known per-provider names, and for
// Ollama a lowercase name:size tag is guessed from org/Name-Variant IDs.
#[derive(Default)]
struct Catalog {
    models: Vec<String>,
    aliases: std::collections::HashMap<String, std::collections::HashMap<String, String>>,
}

impl Catalog {
    fn alias(&self, wanted: &str, provider: &str) -> Option<&str> {
        self.aliases.get(wanted)?.get(provider).map(String::as_str)
    }

    fn any_alias<'a>(&'a self, wanted: &'a str) -> impl Iterator<Item = &'a str> {
        self.aliases
            .get(wanted)
            .into_iter()
            .flat_map(|providers| providers.values().map(String::as_str))
    }
}

fn ollama_guess(canonical: &str) -> Option<String> {
    let name = canonical.rsplit_once('/')?.1;
    let guess = name.to_ascii_lowercase().replacen('-', ":", 1);
    (valid_model(&guess) && guess != canonical).then_some(guess)
}

impl LocalBackend {
    fn local_id<'a>(&'a self, wanted: &str, catalog: &Catalog) -> Option<&'a str> {
        let guess = ollama_guess(wanted);
        let accepted = |local: &&String| {
            local.as_str() == wanted
                || catalog
                    .any_alias(wanted)
                    .any(|alias| alias == local.as_str())
                || (self.provider == Provider::Ollama && guess.as_deref() == Some(local.as_str()))
        };
        self.models.iter().find(accepted).map(String::as_str)
    }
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

async fn get_json(http: &Client, url: Url, max: usize) -> Result<(u16, Value), Error> {
    let response = http
        .get(url)
        .send()
        .await
        .map_err(|_| "local model unavailable")?;
    let status = response.status().as_u16();
    let body = bounded(response, max).await?;
    let value = serde_json::from_slice(&body).map_err(|_| "invalid local model response")?;
    Ok((status, value))
}

fn model_ids(body: &Value, provider: Provider) -> Vec<String> {
    let items = match provider {
        Provider::OpenAi => body.get("data").and_then(Value::as_array),
        Provider::Ollama => body.get("models").and_then(Value::as_array),
    };
    let Some(items) = items else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| match provider {
            Provider::OpenAi => item.get("id").and_then(Value::as_str),
            Provider::Ollama => item
                .get("name")
                .and_then(Value::as_str)
                .or_else(|| item.get("model").and_then(Value::as_str)),
        })
        .filter(|model| valid_model(model))
        .map(str::to_owned)
        .collect()
}

async fn detect_local(
    http: &Client,
    explicit: Option<&Url>,
    catalog: &Catalog,
    wanted: &[String],
) -> Option<LocalBackend> {
    let bases = if let Some(base) = explicit {
        vec![base.clone()]
    } else {
        [11434, 8000, 30000, 8080, 1234, 5000]
            .into_iter()
            .map(|port| {
                Url::parse(&format!("http://127.0.0.1:{port}/")).expect("valid loopback URL")
            })
            .collect()
    };
    let mut first = None;
    for base in bases {
        let ollama_url = base.join("api/tags").expect("constant path");
        if let Ok((200, body)) = get_json(http, ollama_url, 256 * 1024).await {
            let models = model_ids(&body, Provider::Ollama);
            if !models.is_empty() || body.get("models").is_some() {
                let backend = LocalBackend {
                    chat: base.join("api/chat").expect("constant path"),
                    provider: Provider::Ollama,
                    models,
                };
                if wanted.is_empty()
                    || wanted
                        .iter()
                        .any(|m| backend.local_id(m, catalog).is_some())
                {
                    return Some(backend);
                }
                first.get_or_insert(backend);
                continue;
            }
        }
        let models_url = base.join("v1/models").expect("constant path");
        if let Ok((200, body)) = get_json(http, models_url, 256 * 1024).await {
            let models = model_ids(&body, Provider::OpenAi);
            if !models.is_empty() || body.get("data").is_some() {
                let backend = LocalBackend {
                    chat: base.join("v1/chat/completions").expect("constant path"),
                    provider: Provider::OpenAi,
                    models,
                };
                if wanted.is_empty()
                    || wanted
                        .iter()
                        .any(|m| backend.local_id(m, catalog).is_some())
                {
                    return Some(backend);
                }
                first.get_or_insert(backend);
            }
        }
    }
    first
}

async fn wanted_models(http: &Client, url: Url) -> Result<Catalog, Error> {
    let response = http
        .get(url)
        .send()
        .await
        .map_err(|_| "wanted-model catalog is unavailable")?;
    if !response.status().is_success() {
        return Err("wanted-model catalog returned an error");
    }
    let bytes = bounded(response, 64 * 1024).await?;
    let body: Value = serde_json::from_slice(&bytes).map_err(|_| "invalid wanted-model catalog")?;
    let models = body
        .get("models")
        .and_then(Value::as_array)
        .ok_or("invalid wanted-model catalog")?;
    if models.len() > 100 {
        return Err("wanted-model catalog has too many entries");
    }
    let mut result = Vec::new();
    for value in models {
        let model = value.as_str().ok_or("invalid wanted-model catalog")?;
        if !valid_model(model) {
            return Err("invalid wanted-model catalog");
        }
        if !result.iter().any(|existing| existing == model) {
            result.push(model.to_owned());
        }
    }
    let mut aliases = std::collections::HashMap::new();
    if let Some(table) = body.get("aliases") {
        let table = table.as_object().ok_or("invalid wanted-model catalog")?;
        for (model, providers) in table {
            if !result.iter().any(|m| m == model) {
                return Err("invalid wanted-model catalog");
            }
            let providers = providers
                .as_object()
                .ok_or("invalid wanted-model catalog")?;
            if providers.len() > 8 {
                return Err("invalid wanted-model catalog");
            }
            let mut entry = std::collections::HashMap::new();
            for (provider, alias) in providers {
                let alias = alias.as_str().ok_or("invalid wanted-model catalog")?;
                if provider.is_empty()
                    || provider.len() > 32
                    || !provider
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
                    || !valid_model(alias)
                {
                    return Err("invalid wanted-model catalog");
                }
                entry.insert(provider.clone(), alias.to_owned());
            }
            aliases.insert(model.clone(), entry);
        }
    }
    Ok(Catalog {
        models: result,
        aliases,
    })
}

fn valid_tool_call(call: &Value) -> bool {
    call.as_object().is_some_and(|call| {
        call.get("id").and_then(Value::as_str).is_some()
            && call.get("type").and_then(Value::as_str) == Some("function")
            && call
                .get("function")
                .and_then(Value::as_object)
                .is_some_and(|function| {
                    function.get("name").and_then(Value::as_str).is_some()
                        && function
                            .get("arguments")
                            .is_some_and(|args| args.is_string() || args.is_object())
                })
    })
}

fn valid_message(message: &Value) -> bool {
    let Some(fields) = message.as_object() else {
        return false;
    };
    let role = message["role"].as_str();
    let has_calls = message.get("tool_calls").is_some() || message.get("function_call").is_some();
    if !matches!(
        role,
        Some("system" | "developer" | "user" | "assistant" | "tool" | "function")
    ) || fields.keys().any(|key| {
        !matches!(
            key.as_str(),
            "role"
                | "content"
                | "name"
                | "tool_call_id"
                | "tool_calls"
                | "function_call"
                | "refusal"
                | "reasoning"
                | "reasoning_content"
        )
    }) {
        return false;
    }
    let content_valid = message["content"].is_string()
        || (message["content"].is_null() && has_calls)
        || message["content"].as_array().is_some_and(|parts| {
            !parts.is_empty()
                && parts.iter().all(|part| {
                    part.as_object().is_some_and(|p| p.len() == 2)
                        && part["type"] == "text"
                        && part["text"].is_string()
                })
        });
    if !content_valid
        || (role == Some("tool") && message["tool_call_id"].as_str().is_none())
        || message.get("tool_calls").is_some_and(|calls| {
            !calls
                .as_array()
                .is_some_and(|calls| calls.iter().all(valid_tool_call))
        })
        || message
            .get("function_call")
            .is_some_and(|call| !call.is_string() && !call.is_object())
    {
        return false;
    }
    true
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
    if messages.is_empty() || messages.len() > 256 || !messages.iter().all(valid_message) {
        return false;
    }
    fields.iter().all(|(key, v)| match key.as_str() {
        "model" | "messages" => true,
        "stream" => v.is_boolean(),
        "stream_options" => {
            body["stream"] == true
                && v.as_object().is_some_and(|options| {
                    options
                        .iter()
                        .all(|(key, value)| key == "include_usage" && value.is_boolean())
                })
        }
        "tools" | "functions" => v
            .as_array()
            .is_some_and(|tools| tools.iter().all(Value::is_object)),
        "tool_choice" | "function_call" => v.is_string() || v.is_object(),
        "parallel_tool_calls" => v.is_boolean(),
        "chat_template_kwargs" => v.is_object(),
        "store" => v.is_boolean(),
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

fn ollama_request(body: &Value, model: &str) -> Value {
    let mut request = json!({
        "model": model,
        "messages": body["messages"],
        "stream": body["stream"] == true
    });
    let mut options = serde_json::Map::new();
    for (source, target) in [
        ("temperature", "temperature"),
        ("top_p", "top_p"),
        ("max_tokens", "num_predict"),
        ("max_completion_tokens", "num_predict"),
        ("stop", "stop"),
    ] {
        if let Some(value) = body.get(source) {
            options.insert(target.to_owned(), value.clone());
        }
    }
    if !options.is_empty() {
        request["options"] = Value::Object(options);
    }
    for key in ["tools", "tool_choice", "parallel_tool_calls"] {
        if let Some(value) = body.get(key) {
            request[key] = value.clone();
        }
    }
    request
}

fn ollama_completion(body: &Value) -> Option<Value> {
    if body["done"] != true || body.get("error").is_some() {
        return None;
    }
    let message = body["message"].as_object()?;
    let content = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let has_content = !content.trim().is_empty();
    let calls: Vec<Value> = if let Some(list) = message.get("tool_calls").and_then(Value::as_array)
    {
        list.iter()
            .map(|call| {
                let function = call.get("function")?.as_object()?;
                let name = function.get("name")?.as_str()?;
                let args = function.get("arguments")?;
                let arguments = if let Some(text) = args.as_str() {
                    text.to_owned()
                } else {
                    serde_json::to_string(args).ok()?
                };
                let fallback_id = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                let id = call
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("call_{fallback_id:x}"));
                Some(json!({
                    "id":id,
                    "type":"function",
                    "function":{"name":name,"arguments":arguments}
                }))
            })
            .collect::<Option<Vec<_>>>()?
    } else {
        Vec::new()
    };
    let has_calls = !calls.is_empty();
    if message.get("role")?.as_str()? != "assistant"
        || (!has_content && !has_calls)
        || !message.iter().all(|(key, value)| match key.as_str() {
            "role" | "content" => true,
            "images" => value.is_null() || value.as_array().is_some_and(Vec::is_empty),
            "tool_calls" => value.is_null() || value.is_array(),
            "thinking" => value.is_null() || value == "",
            _ => false,
        })
    {
        return None;
    }
    let finish_reason = if has_calls {
        "tool_calls"
    } else {
        match body.get("done_reason") {
            // Older Ollama versions do not distinguish a natural stop from truncation.
            None => "length",
            Some(value) => match value.as_str()? {
                reason @ ("stop" | "length") => reason,
                _ => return None,
            },
        }
    };
    let mut output_message = json!({
        "role":"assistant",
        "content":if has_content {json!(content)} else {Value::Null}
    });
    if has_calls {
        output_message["tool_calls"] = Value::Array(calls);
    }
    Some(json!({"choices":[{
        "message":output_message,
        "finish_reason":finish_reason
    }]}))
}

async fn local_response(
    http: &Client,
    cfg: &Config,
    backend: &LocalBackend,
    body: &Value,
) -> Result<Response, (u16, Value)> {
    if !allowed(body, &cfg.model) {
        return Err((400, error("unsupported chat request")));
    }
    let request = if backend.provider == Provider::Ollama {
        ollama_request(body, &cfg.native_model)
    } else if cfg.native_model != cfg.model {
        let mut aliased = body.clone();
        aliased["model"] = json!(cfg.native_model);
        aliased
    } else {
        body.clone()
    };
    let response = match http.post(backend.chat.clone()).json(&request).send().await {
        Ok(r) => r,
        Err(e) if e.is_timeout() => return Err((504, error("local model timed out"))),
        Err(_) => return Err((502, error("local model unavailable"))),
    };
    let status = response.status();
    if !status.is_success() {
        return Err((
            if status.is_client_error() || status.is_server_error() {
                status.as_u16()
            } else {
                502
            },
            error("local model rejected request"),
        ));
    }
    Ok(response)
}

async fn completion(response: Response, backend: &LocalBackend) -> (u16, Value) {
    let status = response.status();
    let obj = bounded(response, LOCAL_LIMIT)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .filter(Value::is_object);
    match obj {
        Some(o) if backend.provider == Provider::OpenAi => (status.as_u16(), o),
        Some(o) => match (status.as_u16(), ollama_completion(&o)) {
            (200, Some(completion)) => (200, completion),
            _ => (502, error("invalid Ollama response")),
        },
        None => (502, error("invalid or oversized local response")),
    }
}

async fn cycle(
    router: &Client,
    local: &Client,
    cfg: &Config,
    backend: &LocalBackend,
) -> Result<bool, Error> {
    let path = |p| cfg.router.join(p).expect("constant absolute path");
    let post = |p| {
        router
            .post(path(p))
            .header(reqwest::header::AUTHORIZATION, cfg.auth.clone())
    };
    let poll = post("/agent/poll")
        .json(&json!({"model":cfg.model}))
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
    let (status, body) = match local_response(local, cfg, backend, &job.body).await {
        Ok(response) if job.body["stream"] == true => {
            if !job.id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
                return Err("invalid stream job ID");
            }
            let format = if backend.provider == Provider::Ollama {
                "ollama"
            } else {
                "openai"
            };
            let url = cfg
                .router
                .join(&format!("/agent/stream/{}/{format}", job.id))
                .expect("validated job ID");
            let ack = router
                .post(url)
                .header(reqwest::header::AUTHORIZATION, cfg.auth.clone())
                .body(reqwest::Body::wrap_stream(response.bytes_stream()))
                .send()
                .await
                .map_err(|_| "stream delivery unconfirmed")?;
            if !ack.status().is_success() {
                return Err("router rejected stream");
            }
            return Ok(true);
        }
        Ok(response) => completion(response, backend).await,
        Err(result) => result,
    };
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

fn unavailable(
    models: &[String],
    backend: Option<&LocalBackend>,
    config: Option<&std::path::Path>,
    catalog: &Catalog,
) -> Result<(), Error> {
    let mut warning = if let Some(model) = models.first() {
        let available = backend
            .map(|b| b.models.join(", "))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "(none)".into());
        let command = match backend.map(|b| b.provider) {
            Some(Provider::Ollama) => {
                let tag = catalog
                    .alias(model, "ollama")
                    .map(str::to_owned)
                    .or_else(|| ollama_guess(model));
                match tag {
                    Some(tag) => {
                        format!("run `ollama pull {tag}` on the detected Ollama server")
                    }
                    None => format!(
                        "for a published Ollama tag run `ollama pull -- '{model}'`; otherwise configure a backend serving that exact model ID"
                    ),
                }
            }
            _ => match catalog.alias(model, "lmstudio") {
                Some(alias) => format!(
                    "run `lms get {alias}` with LM Studio, or `vllm serve --host 127.0.0.1 -- '{model}'` with vLLM"
                ),
                None => format!(
                    "for vLLM, run `vllm serve --host 127.0.0.1 -- '{model}'` on the configured inference host"
                ),
            },
        };
        format!(
            "wanted: {}; available: {available}; {command}",
            models.join(", ")
        )
    } else {
        "the wanted-model catalog is empty; no model needs to be downloaded".into()
    };
    if let Some(path) = config {
        warning.push_str("; next service check in 15 minutes");
        service::warn_missing(path, &warning);
        Ok(())
    } else {
        eprintln!("smi-agent: warning: {warning}");
        Err("no wanted model is loaded locally")
    }
}

async fn run(check: bool, config: Option<&std::path::Path>) -> Result<(), Error> {
    let mut cfg = match config {
        Some(path) => setup::worker_config(path)?,
        None => Config::load()?,
    };
    let router = client(60)?;
    let local = client(50)?;
    let probe = client(5)?;
    if check {
        let response = probe
            .get(cfg.router.join("/healthz").expect("constant path"))
            .send()
            .await
            .map_err(|_| "router health check failed")?;
        if !response.status().is_success() {
            return Err("router health check failed");
        }
        println!("Router health check passed.");
    }
    let catalog = wanted_models(if check { &probe } else { &router }, cfg.wanted.clone()).await?;
    let wanted = &catalog.models;
    if wanted.is_empty() {
        return unavailable(wanted, None, config, &catalog);
    }
    if let Some(preferred) = cfg.preferred_model.as_deref()
        && !wanted.iter().any(|model| model == preferred)
    {
        return Err("SMI_MODEL is not in the wanted-model catalog");
    }
    let candidates = cfg
        .preferred_model
        .as_ref()
        .map(std::slice::from_ref)
        .unwrap_or(wanted);
    let backend = detect_local(&probe, cfg.local.as_ref(), &catalog, candidates).await;
    let Some((backend, model)) = backend.as_ref().and_then(|b| {
        candidates
            .iter()
            .find(|m| b.local_id(m, &catalog).is_some())
            .map(|m| (b, m))
    }) else {
        return unavailable(candidates, backend.as_ref(), config, &catalog);
    };
    cfg.model = model.clone();
    cfg.native_model = backend
        .local_id(model, &catalog)
        .expect("selected from local inventory")
        .to_owned();
    if let Some(path) = config {
        service::clear_warning(path);
    }
    eprintln!(
        "smi-agent: detected {} and selected model {}",
        if backend.provider == Provider::Ollama {
            "Ollama"
        } else {
            "OpenAI-compatible server"
        },
        cfg.model
    );
    if check {
        println!("Ready for polling. Token authentication is checked only when the worker polls.");
        return Ok(());
    }
    let mut delay = 1;
    loop {
        match cycle(&router, &local, &cfg, backend).await {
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
    const HELP: &str = "Usage: smi-agent [command]\n  (no command)       Run the worker in the foreground\n  install [--force] [--no-service]\n                     Configure, start now and enable at boot. Reuses existing config.\n                     --force replaces config; --no-service saves config only.\n  test               Check router health, catalog and local model match without taking work\n  stats              Show local provider, model count and model IDs without polling\n  update             Install the latest release\n  --version          Show version\n  --help             Show this help";
    let args: Vec<_> = env::args_os().skip(1).collect();
    let result: Result<(), String> = match args.as_slice() {
        [] => run(false, None).await.map_err(String::from),
        [c, flags @ ..]
            if c == "install" && flags.iter().all(|f| f == "--force" || f == "--no-service") =>
        {
            setup::install(
                flags.iter().any(|f| f == "--force"),
                !flags.iter().any(|f| f == "--no-service"),
            )
        }
        [c, p] if c == "service-worker" => run(false, Some(p.as_ref())).await.map_err(String::from),
        [c] if c == "test" => run(true, None).await.map_err(String::from),
        [c] if c == "stats" => stats().await.map_err(String::from),
        [c] if c == "update" => updater::update().await,
        [c] if c == "--version" || c == "-V" => {
            println!("smi-agent {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        [c] if c == "--help" || c == "-h" => {
            println!("{HELP}");
            Ok(())
        }
        _ => Err(HELP.into()),
    };
    if let Err(msg) = result {
        eprintln!("smi-agent: {msg}");
        std::process::exit(2);
    }
}

async fn stats() -> Result<(), Error> {
    let saved = setup::read()?;
    let origin = env::var("SMI_LOCAL_URL")
        .ok()
        .or_else(|| saved.get("SMI_LOCAL_URL").cloned())
        .map(|s| local_origin(&s))
        .transpose()?;
    let backend = detect_local(&client(5)?, origin.as_ref(), &Catalog::default(), &[])
        .await
        .ok_or("no supported local inference server found")?;
    println!(
        "Provider: {}\nEndpoint: {}\nAvailable models: {}",
        if backend.provider == Provider::Ollama {
            "Ollama"
        } else {
            "OpenAI-compatible"
        },
        backend.chat,
        backend.models.len()
    );
    for model in backend.models {
        println!("  {model}");
    }
    Ok(())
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
    fn restrict_catalog_and_accept_model_ids() {
        assert!(catalog_endpoint("https://sellmyinference.example/api/models/wanted").is_ok());
        assert!(catalog_endpoint("http://127.0.0.1:3000/api/models/wanted").is_ok());
        for bad in [
            "http://catalog.example/api/models/wanted",
            "https://catalog.example/api/models/wanted?x=1",
            "https://user:pass@catalog.example/api/models/wanted",
            "https://catalog.example/other",
        ] {
            assert!(catalog_endpoint(bad).is_err(), "{bad}");
        }
        assert!(valid_model("Qwen/Qwen4-35B-A3B"));
        assert!(valid_model("qwen3:32b"));
        assert!(!valid_model("model with spaces"));
    }

    #[test]
    fn matches_aliases_and_guesses_ollama_tags() {
        let catalog = Catalog {
            models: vec!["Qwen/Qwen4-35B-A3B".into(), "acme/custom".into()],
            aliases: [(
                "acme/custom".to_owned(),
                [("ollama".to_owned(), "acme-custom:latest".to_owned())]
                    .into_iter()
                    .collect(),
            )]
            .into_iter()
            .collect(),
        };
        let backend = |provider, models: &[&str]| LocalBackend {
            chat: Url::parse("http://127.0.0.1:11434/api/chat").unwrap(),
            provider,
            models: models.iter().map(|m| m.to_string()).collect(),
        };
        let ollama = backend(Provider::Ollama, &["qwen4:35b-a3b", "acme-custom:latest"]);
        assert_eq!(
            ollama.local_id("Qwen/Qwen4-35B-A3B", &catalog),
            Some("qwen4:35b-a3b")
        );
        assert_eq!(
            ollama.local_id("acme/custom", &catalog),
            Some("acme-custom:latest")
        );
        let openai = backend(Provider::OpenAi, &["qwen4:35b-a3b", "acme-custom:latest"]);
        assert_eq!(openai.local_id("Qwen/Qwen4-35B-A3B", &catalog), None);
        assert_eq!(
            openai.local_id("acme/custom", &catalog),
            Some("acme-custom:latest")
        );
        let empty = backend(Provider::Ollama, &["qwen4:latest"]);
        assert_eq!(empty.local_id("Qwen/Qwen4-35B-A3B", &catalog), None);
        assert_eq!(
            ollama_guess("Qwen/Qwen4-35B-A3B").as_deref(),
            Some("qwen4:35b-a3b")
        );
        assert_eq!(ollama_guess("noorg"), None);
        assert_eq!(ollama_guess("org/NoDash").as_deref(), Some("nodash"));
    }
    #[test]
    fn rejects_incomplete_or_unsupported_ollama_output() {
        let message = json!({"role":"assistant","content":"hi"});
        for bad in [
            json!({"message":message}),
            json!({"done":"true","message":message}),
            json!({"done":true,"error":"failed","message":message}),
            json!({"done":true,"done_reason":null,"message":message}),
            json!({"done":true,"message":{"content":"hi"}}),
        ] {
            assert_eq!(ollama_completion(&bad), None);
        }
        for (key, value) in [
            ("role", json!("user")),
            ("content", json!(" ")),
            ("content", json!([])),
            ("images", json!(["image"])),
            ("thinking", json!("unfinished")),
            ("tool_calls", json!([{}])),
        ] {
            let mut bad = json!({"done":true,"message":message});
            bad["message"][key] = value;
            assert_eq!(ollama_completion(&bad), None, "{key}");
        }
    }

    #[test]
    fn converts_chat_options_for_ollama() {
        let body = json!({
            "model":"m",
            "messages":[{"role":"user","content":"hi"}],
            "max_tokens":32,
            "temperature":0.5,
            "stop":["END"]
        });
        assert_eq!(
            ollama_request(&body, "m"),
            json!({
                "model":"m",
                "messages":[{"role":"user","content":"hi"}],
                "stream":false,
                "options":{"num_predict":32,"temperature":0.5,"stop":["END"]}
            })
        );
    }

    #[test]
    fn restrict_model_and_request_shape() {
        let base = json!({"model":"m","messages":[{"role":"user","content":"hi"}]});
        assert!(allowed(&base, "m"));
        for (key, value) in [
            ("stream", json!("false")),
            ("model", json!("m2")),
            ("url", json!("http://elsewhere")),
            ("tools", json!("not-an-array")),
            ("tools", json!([42])),
            ("tool_choice", json!([1])),
            ("messages", json!([{"role":"user","content":[]}])),
            (
                "messages",
                json!([{"role":"user","content":"hi","extra":true}]),
            ),
            ("messages", json!([])),
            ("messages", json!([{"role":"tool","content":"x"}])),
            ("messages", json!([{"role":"assistant","content":null}])),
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
        valid["stream"] = json!(true);
        valid["stream_options"] = json!({"include_usage":true});
        valid["store"] = json!(false);
        assert!(allowed(&valid, "m"));
        valid["messages"] = json!([{
            "role":"developer",
            "content":[{"type":"text","text":"hi"}]
        }]);
        assert!(allowed(&valid, "m"));
        assert_eq!(ollama_request(&valid, "native")["stream"], true);
    }

    #[test]
    fn accepts_tool_definitions_and_tool_messages() {
        let tool = json!({
            "type":"function",
            "function":{"name":"get_weather","description":"Get weather","parameters":{
                "type":"object","properties":{"city":{"type":"string"}},"required":["city"]
            }}
        });
        let body = json!({
            "model":"m",
            "messages":[
                {"role":"system","content":"You have tools."},
                {"role":"user","content":"What is the weather in London?"},
                {"role":"assistant","content":null,"tool_calls":[
                    {"id":"call_1","type":"function","function":{"name":"get_weather","arguments":"{\"city\":\"London\"}"}}
                ]},
                {"role":"tool","tool_call_id":"call_1","content":"15C rainy"}
            ],
            "tools":[tool],
            "tool_choice":"auto",
            "parallel_tool_calls":false
        });
        assert!(allowed(&body, "m"));
        let forwarded = ollama_request(&body, "m");
        assert_eq!(forwarded["tools"], json!([tool]));
        assert_eq!(forwarded["tool_choice"], json!("auto"));
        assert_eq!(forwarded["parallel_tool_calls"], json!(false));
    }

    #[test]
    fn translates_ollama_tool_calls_to_openai() {
        let body = json!({
            "done":true,
            "done_reason":"stop",
            "message":{
                "role":"assistant",
                "content":null,
                "tool_calls":[
                    {"function":{"name":"get_weather","arguments":{"city":"London"}}}
                ]
            }
        });
        let result = ollama_completion(&body).unwrap();
        assert_eq!(result["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(result["choices"][0]["message"]["content"], Value::Null);
        let calls = result["choices"][0]["message"]["tool_calls"]
            .as_array()
            .unwrap();
        assert_eq!(calls.len(), 1);
        assert!(calls[0]["id"].as_str().unwrap().starts_with("call_"));
        assert_eq!(calls[0]["type"], "function");
        assert_eq!(calls[0]["function"]["name"], "get_weather");
        assert_eq!(
            calls[0]["function"]["arguments"],
            json!({"city":"London"}).to_string()
        );
    }
}
