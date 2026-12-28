use crate::{
    scan_cache::{ScanCacheStore, ScanDiagnostics, ScanRequest},
    Thread, UsageEvent,
};
use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

pub(super) fn object_string<'a>(
    object: &'a serde_json::Map<String, Value>,
    keys: &[&str],
) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| object.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn object_nested_string<'a>(
    object: &'a serde_json::Map<String, Value>,
    keys: &[&str],
) -> Option<&'a str> {
    if let Some(value) = object_string(object, keys) {
        return Some(value);
    }

    for key in ["author", "sender", "message", "request", "response"] {
        if let Some(Value::Object(nested)) = object.get(key) {
            if let Some(value) = object_string(nested, keys) {
                return Some(value);
            }
        }
    }

    None
}

pub(crate) fn timestamp_ms_from_value(value: &Value) -> Option<i64> {
    let Some(number) = value_as_f64(value) else {
        return DateTime::parse_from_rfc3339(value.as_str()?.trim())
            .ok()
            .map(|date| date.timestamp_millis());
    };
    if !number.is_finite() {
        return None;
    }
    // ChatGPT exports can use fractional Unix seconds. Editor state also uses milliseconds.
    let millis = if number.abs() > 10_000_000_000.0 {
        number
    } else {
        number * 1000.0
    };
    Utc.timestamp_millis_opt(millis.floor() as i64)
        .single()
        .map(|date| date.timestamp_millis())
}

fn object_timestamp_ms(object: &serde_json::Map<String, Value>) -> Option<i64> {
    [
        "timestamp",
        "time",
        "createdAt",
        "updatedAt",
        "lastUpdatedAt",
        "create_time",
        "update_time",
        "created_time",
        "updated_time",
        "created_at",
        "updated_at",
        "startTime",
        "endTime",
    ]
    .iter()
    .find_map(|key| object.get(*key).and_then(timestamp_ms_from_value))
}

fn estimate_tokens_from_text(text: &str) -> u64 {
    let chars = text
        .chars()
        .filter(|character| !character.is_whitespace())
        .count() as u64;
    chars.div_ceil(4)
}

fn is_nested_chat_message(object: &serde_json::Map<String, Value>) -> bool {
    object.contains_key("role") || object_usage_total(object) > 0
}

fn text_tokens(value: &Value) -> u64 {
    match value {
        Value::String(text) => estimate_tokens_from_text(text),
        Value::Array(items) => items.iter().map(text_tokens).sum(),
        // Let the event collector handle independently metered nested messages.
        Value::Object(object) if is_nested_chat_message(object) => 0,
        Value::Object(object) => object
            .get("value")
            .or_else(|| object.get("text"))
            .or_else(|| object.get("content"))
            .or_else(|| object.get("parts"))
            .map(text_tokens)
            .unwrap_or(0),
        _ => 0,
    }
}

fn usage_total(value: &serde_json::Map<String, Value>) -> u64 {
    for key in [
        "total_tokens",
        "totalTokens",
        "totalTokenCount",
        "token_count",
        "tokenCount",
        "tokens",
    ] {
        if let Some(tokens) = value.get(key).and_then(Value::as_u64) {
            if tokens > 0 {
                return tokens;
            }
        }
    }

    [
        "input_tokens",
        "prompt_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
        "output_tokens",
        "completion_tokens",
        "inputTokens",
        "promptTokens",
        "outputTokens",
        "completionTokens",
    ]
    .iter()
    .filter_map(|key| value.get(*key).and_then(Value::as_u64))
    .sum()
}

fn object_usage_total(object: &serde_json::Map<String, Value>) -> u64 {
    for value in [
        object.get("usage"),
        object.get("tokenUsage"),
        object.get("usageInfo"),
        object.get("telemetry"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_object)
    {
        let tokens = usage_total(value);
        if tokens > 0 {
            return tokens;
        }
    }

    usage_total(object)
}

fn object_text_tokens(object: &serde_json::Map<String, Value>) -> Option<(&'static str, u64)> {
    for key in [
        "content",
        "text",
        "prompt",
        "response",
        "completion",
        "markdown",
    ] {
        if let Some(tokens) = object
            .get(key)
            .map(text_tokens)
            .filter(|tokens| *tokens > 0)
        {
            return Some((key, tokens));
        }
    }

    object
        .get("message")
        .and_then(Value::as_str)
        .map(estimate_tokens_from_text)
        .filter(|tokens| *tokens > 0)
        .map(|tokens| ("message", tokens))
}

pub(super) fn find_string_deep(value: &Value, keys: &[&str]) -> Option<String> {
    match value {
        Value::Object(object) => {
            if let Some(found) = object_string(object, keys) {
                return Some(found.to_string());
            }
            object
                .values()
                .find_map(|value| find_string_deep(value, keys))
        }
        Value::Array(items) => items.iter().find_map(|value| find_string_deep(value, keys)),
        _ => None,
    }
}

fn find_timestamp_deep(value: &Value) -> Option<i64> {
    match value {
        Value::Object(object) => {
            object_timestamp_ms(object).or_else(|| object.values().find_map(find_timestamp_deep))
        }
        Value::Array(items) => items.iter().find_map(find_timestamp_deep),
        _ => None,
    }
}

pub(crate) fn collect_chat_events(
    value: &Value,
    thread_id: &str,
    fallback_model: &str,
    events: &mut Vec<(UsageEvent, Option<MessageKey>)>,
    timestamps: &mut Vec<i64>,
    inside_text: bool,
) {
    match value {
        Value::Object(object) => {
            if let Some(timestamp_ms) = object_timestamp_ms(object) {
                timestamps.push(timestamp_ms);
            }

            let role = object_nested_string(object, &["role", "kind", "type", "speaker", "name"]);
            let role_is_message = role
                .map(|role| {
                    let role = role.to_lowercase();
                    [
                        "assistant",
                        "user",
                        "system",
                        "copilot",
                        "chatgpt",
                        "response",
                        "request",
                    ]
                    .contains(&role.as_str())
                })
                .unwrap_or(false);
            // Keep walking text parts for timestamps and independent nested messages,
            // but never count a fragment already included in its enclosing text field.
            let counted_part = inside_text && !is_nested_chat_message(object);
            let text = if counted_part {
                None
            } else {
                object_text_tokens(object)
            };
            let measured = if !counted_part && (role_is_message || text.is_some()) {
                object_usage_total(object)
            } else {
                0
            };
            let total_tokens = if measured > 0 {
                measured
            } else {
                text.map_or(0, |(_, tokens)| tokens)
            };

            if total_tokens > 0 {
                let timestamp_ms = object_timestamp_ms(object)
                    .or_else(|| find_timestamp_deep(value))
                    .unwrap_or(0);
                let model = object_nested_string(
                    object,
                    &[
                        "model",
                        "modelId",
                        "model_id",
                        "modelSlug",
                        "model_slug",
                        "engine",
                        "modelName",
                    ],
                )
                .unwrap_or(fallback_model)
                .to_string();
                let key = message_key(object, measured > 0);
                events.push((
                    UsageEvent {
                        thread_id: thread_id.to_string(),
                        timestamp_ms,
                        model,
                        total_tokens,
                        plan_type: None,
                        rate_limits: None,
                    },
                    key,
                ));
            }

            for (key, child) in object {
                collect_chat_events(
                    child,
                    thread_id,
                    fallback_model,
                    events,
                    timestamps,
                    counted_part || text.is_some_and(|(field, _)| key == field),
                );
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_chat_events(
                    item,
                    thread_id,
                    fallback_model,
                    events,
                    timestamps,
                    inside_text,
                );
            }
        }
        _ => {}
    }
}

pub(super) fn parse_json_from_line(line: &str) -> Option<Value> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        return Some(value);
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if start >= end {
        return None;
    }
    serde_json::from_str::<Value>(&trimmed[start..=end]).ok()
}

pub(super) fn read_chat_record(
    path: &Path,
    values: Vec<Value>,
    id_suffix: Option<&str>,
    provider_name: &str,
    default_source: &str,
    workspace_source: &str,
) -> Option<ChatRecord> {
    let metadata = fs::metadata(path).ok();
    let fallback_id = path.file_stem()?.to_string_lossy().to_string();
    let scope = conversation_scope(&values, provider_name);
    let id = scope
        .map(|(_, id)| id.to_owned())
        .or_else(|| {
            values.iter().find_map(|value| {
                find_string_deep(
                    value,
                    &["sessionId", "conversationId", "chatId", "threadId", "id"],
                )
            })
        })
        .unwrap_or_else(|| match id_suffix {
            Some(suffix) => format!("{fallback_id}:{suffix}"),
            None => fallback_id.clone(),
        });
    let title = values
        .iter()
        .find_map(|value| {
            find_string_deep(value, &["title", "customTitle", "name", "summary", "label"])
        })
        .unwrap_or_else(|| {
            format!(
                "{provider_name} session {}",
                id.chars().take(8).collect::<String>()
            )
        });
    let cwd = values
        .iter()
        .find_map(|value| {
            find_string_deep(
                value,
                &[
                    "cwd",
                    "workspaceFolder",
                    "workspace",
                    "workspacePath",
                    "rootPath",
                ],
            )
        })
        .unwrap_or_default();
    let fallback_model = values
        .iter()
        .find_map(|value| {
            find_string_deep(
                value,
                &[
                    "model",
                    "modelId",
                    "model_id",
                    "modelSlug",
                    "model_slug",
                    "engine",
                    "modelName",
                ],
            )
        })
        .unwrap_or_else(|| provider_name.to_string());

    let mut events = Vec::new();
    let mut timestamps = Vec::new();
    for value in &values {
        collect_chat_events(
            value,
            &id,
            &fallback_model,
            &mut events,
            &mut timestamps,
            false,
        );
    }
    if events.is_empty() {
        return None;
    }

    let (events, keys): (Vec<_>, Vec<_>) = events.into_iter().unzip();
    let identity = scope.and_then(|(field, _)| {
        Some(Identity::Messages {
            field: field.to_string(),
            keys: keys.into_iter().collect::<Option<_>>()?,
        })
    });
    let model = primary_model(&events);
    let tokens_used = events.iter().map(|event| event.total_tokens).sum();
    let fallback_ms = metadata
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0);
    let created_at_ms = timestamps
        .iter()
        .copied()
        .filter(|time| *time > 0)
        .min()
        .unwrap_or(fallback_ms);
    let updated_at_ms = timestamps
        .iter()
        .copied()
        .filter(|time| *time > 0)
        .max()
        .unwrap_or(fallback_ms);
    let path_text = path.to_string_lossy().to_lowercase();
    let source = if path_text.contains("workspacestorage") {
        workspace_source.to_string()
    } else {
        default_source.to_string()
    };

    Some(ChatRecord {
        identity,
        thread: Thread {
            id,
            title,
            source,
            model,
            cwd,
            archived: false,
            tokens_used,
            created_at_ms,
            updated_at_ms,
            rollout_path: path.to_string_lossy().to_string(),
            usage_events: events,
        },
    })
}

fn value_as_f64(value: &Value) -> Option<f64> {
    if let Some(number) = value.as_f64() {
        return Some(number);
    }
    value.as_str()?.trim().parse::<f64>().ok()
}

fn value_as_u64(value: &Value) -> Option<u64> {
    if let Some(number) = value.as_u64() {
        return Some(number);
    }
    value.as_str()?.trim().parse::<u64>().ok()
}

pub(super) fn object_f64(object: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<f64> {
    keys.iter()
        .find_map(|key| object.get(*key).and_then(value_as_f64))
}

pub(super) fn object_u64(object: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|key| object.get(*key).and_then(value_as_u64))
}

// Only file-local records go into the scan cache. Session fallback names and
// recursively discovered ids are useful for display but cannot prove identity.
#[derive(Serialize, Deserialize)]
pub(crate) struct ChatRecord {
    pub(crate) thread: Thread,
    identity: Option<Identity>,
}

#[derive(Serialize, Deserialize)]
enum Identity {
    Messages {
        field: String,
        keys: Vec<MessageKey>,
    },
    ComposerHeader,
}

struct KeyedThread {
    thread: Thread,
    keys: Vec<MessageKey>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct MessageKey {
    id: String,
    role: String,
    measured: bool,
}

impl ChatRecord {
    pub(super) fn composer_header(thread: Thread) -> Self {
        Self {
            thread,
            identity: Some(Identity::ComposerHeader),
        }
    }

    pub(super) fn unkeyed(thread: Thread) -> Self {
        Self {
            thread,
            identity: None,
        }
    }
}

fn conversation_scope<'a>(values: &'a [Value], provider: &str) -> Option<(&'static str, &'a str)> {
    let mut scope = None;
    for value in values {
        let object = value.as_object()?;
        let mut fields = [
            "sessionId",
            "conversationId",
            "conversation_id",
            "chatId",
            "threadId",
            "composerId",
        ]
        .into_iter()
        .filter_map(|key| Some((key, object_string(object, &[key])?)));
        let current = fields.next().or_else(|| {
            if provider == "ChatGPT"
                && (object.contains_key("mapping") || object.contains_key("messages"))
            {
                Some(("id", object_string(object, &["id"])?))
            } else {
                None
            }
        })?;
        if fields.any(|(_, id)| id != current.1) || scope.is_some_and(|prev| prev != current) {
            return None;
        }
        scope = Some(current);
    }
    scope
}

fn message_key(object: &serde_json::Map<String, Value>, measured: bool) -> Option<MessageKey> {
    object_timestamp_ms(object).filter(|ms| *ms > 0)?;
    let role = object_string(object, &["role"])
        .or_else(|| object_string(object.get("author")?.as_object()?, &["role"]))?;
    if !matches!(
        role,
        "assistant" | "user" | "system" | "copilot" | "chatgpt" | "request" | "response"
    ) {
        return None;
    }
    let id = object_string(object, &["messageId", "message_id", "id"])?;
    Some(MessageKey {
        id: id.to_owned(),
        role: role.to_owned(),
        measured,
    })
}

fn primary_model(events: &[UsageEvent]) -> String {
    let mut totals = HashMap::<&str, u64>::new();
    for event in events {
        *totals.entry(&event.model).or_default() += event.total_tokens;
    }
    totals
        .into_iter()
        .map(|(model, count)| (count, model))
        .max()
        .unwrap_or_default()
        .1
        .to_owned()
}

// Refuse the entire merge on conflicts, including repeated rows from one file.
// This protects independent rows in databases and partial or inconsistent exports.
fn compatible_overlap(records: &[KeyedThread]) -> bool {
    let mut files = HashSet::new();
    let mut seen = HashMap::new();
    let mut overlap = false;
    for record in records {
        let thread = &record.thread;
        if !files.insert(&thread.rollout_path) || thread.usage_events.len() != record.keys.len() {
            return false;
        }
        for (key, event) in record.keys.iter().zip(&thread.usage_events) {
            let sample = (
                &key.role,
                key.measured,
                event.timestamp_ms,
                &event.model,
                event.total_tokens,
            );
            if let Some((file, previous)) = seen.insert(&key.id, (&thread.rollout_path, sample)) {
                if file == &thread.rollout_path || previous != sample {
                    return false;
                }
                overlap = true;
            }
        }
    }
    overlap
}

pub(crate) fn merge_chat_records(records: Vec<ChatRecord>) -> Vec<Thread> {
    let mut threads = Vec::new();
    let mut groups = BTreeMap::<_, Vec<KeyedThread>>::new();
    let mut headers = HashMap::new();
    for ChatRecord { thread, identity } in records {
        match identity {
            Some(Identity::Messages { field, keys }) => {
                groups
                    .entry((field, thread.id.clone(), thread.cwd.clone()))
                    .or_default()
                    .push(KeyedThread { thread, keys });
            }
            Some(Identity::ComposerHeader) => {
                // A summary is not evidence of which messages it covers.
                let key = (
                    thread.id.clone(),
                    thread.cwd.clone(),
                    thread.created_at_ms,
                    thread.updated_at_ms,
                    thread.model.clone(),
                    thread.title.clone(),
                    thread.archived,
                    thread.tokens_used,
                );
                let first_path = headers
                    .entry(key)
                    .or_insert_with(|| thread.rollout_path.clone());
                if first_path == &thread.rollout_path {
                    threads.push(thread);
                }
            }
            None => threads.push(thread),
        }
    }
    for mut records in groups.into_values() {
        if records.len() < 2 || !compatible_overlap(&records) {
            threads.extend(records.into_iter().map(|record| record.thread));
            continue;
        }
        records.sort_by(|a, b| {
            b.thread
                .updated_at_ms
                .cmp(&a.thread.updated_at_ms)
                .then(a.thread.rollout_path.cmp(&b.thread.rollout_path))
        });
        let mut records = records.into_iter();
        let first = records.next().unwrap();
        let mut thread = first.thread;
        let mut ids: HashSet<_> = first.keys.into_iter().map(|key| key.id).collect();
        for record in records {
            thread.created_at_ms = thread.created_at_ms.min(record.thread.created_at_ms);
            for (key, event) in record.keys.into_iter().zip(record.thread.usage_events) {
                if ids.insert(key.id) {
                    thread.usage_events.push(event);
                }
            }
        }
        thread.usage_events.sort_by_key(|event| event.timestamp_ms);
        thread.tokens_used = thread
            .usage_events
            .iter()
            .map(|event| event.total_tokens)
            .sum();
        thread.model = primary_model(&thread.usage_events);
        threads.push(thread);
    }
    threads
}

pub(super) fn read_chat_file(
    path: &Path,
    limit_mib: u64,
    split_exports: bool,
    parse: fn(&Path, Vec<Value>, Option<&str>) -> Option<ChatRecord>,
) -> Result<Vec<ChatRecord>, String> {
    if fs::metadata(path).map_err(|err| err.to_string())?.len() > limit_mib * 1024 * 1024 {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(path).map_err(|err| err.to_string())?;
    let values = if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
    {
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            return Ok(Vec::new());
        };
        if split_exports {
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            if name.contains("conversation") || name.contains("chat") {
                if let Value::Array(items) = value {
                    return Ok(items
                        .into_iter()
                        .enumerate()
                        .filter_map(|(index, item)| {
                            parse(path, vec![item], Some(&index.to_string()))
                        })
                        .collect());
                }
            }
        }
        vec![value]
    } else {
        text.lines().filter_map(parse_json_from_line).collect()
    };
    Ok(parse(path, values, None).into_iter().collect())
}

pub(super) fn scan_chats(
    cache: &ScanCacheStore,
    roots: &[PathBuf],
    force: bool,
    provider: &str,
    candidate: fn(&Path) -> bool,
    parse: fn(&Path) -> Result<Vec<ChatRecord>, String>,
) -> Result<(Vec<Thread>, ScanDiagnostics), String> {
    use super::storage::{scan_candidate_files, scan_enumeration_error};
    let mut files = Vec::new();
    for root in roots.iter().filter(|path| path.exists()) {
        files.extend(
            scan_candidate_files(root, candidate)
                .map_err(|failures| scan_enumeration_error(provider, failures))?,
        );
    }
    let request = crate::scan_request(provider, "chat-data-v3", roots, files, force);
    Ok(scan_chat_files(cache, request, parse))
}

pub(crate) fn scan_chat_files(
    cache: &ScanCacheStore,
    request: ScanRequest,
    parse: fn(&Path) -> Result<Vec<ChatRecord>, String>,
) -> (Vec<Thread>, ScanDiagnostics) {
    let outcome = cache.scan(request, parse);
    let diagnostics = outcome.diagnostics.clone();
    (merge_chat_records(outcome.into_values()), diagnostics)
}
