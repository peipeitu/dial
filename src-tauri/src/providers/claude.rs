use super::storage::{
    find_string_deep_ci, format_plan_label, is_display_identifier, parse_json_value,
    scan_all_candidate_files, scan_enumeration_error,
};
use crate::scan_cache::{ScanCacheStore, ScanDiagnostics, ScanRequest};
use crate::{
    build_stats_from_threads, empty_stats, finish_scan, home_dir, initials_from_name, iso_from_ms,
    iso_now, rate_limit_window_label, scan_request, Account, Pricing, RateLimitWindow, RateLimits,
    Settings, StatsScanResult, Thread, UsageEvent, MAX_CHART_DAYS, MIN_CHART_DAYS,
};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::env;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::Instant;
use walkdir::WalkDir;

const CLAUDE_ESTIMATED_5H_TOKEN_LIMIT: u64 = 500_000;

const CLAUDE_ESTIMATED_WEEKLY_TOKEN_LIMIT: u64 = 2_500_000;

fn claude_home(settings: &Settings) -> PathBuf {
    if !settings.claude_home.trim().is_empty() {
        return PathBuf::from(&settings.claude_home);
    }
    for key in ["CLAUDE_CONFIG_DIR", "CLAUDE_HOME"] {
        if let Ok(value) = env::var(key) {
            if !value.trim().is_empty() {
                return PathBuf::from(value);
            }
        }
    }
    home_dir().join(".claude")
}

fn usage_total(usage: &Value) -> u64 {
    usage
        .get("input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        + usage
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0)
        + usage
            .get("cache_read_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0)
        + usage
            .get("output_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0)
}

fn normalize_claude_source(value: Option<&str>) -> String {
    match value.unwrap_or("") {
        value if value.eq_ignore_ascii_case("cli") => "CLI".to_string(),
        value if value.eq_ignore_ascii_case("vscode") => "VS Code".to_string(),
        "" => "Claude Code".to_string(),
        value => value.to_string(),
    }
}

// A log is cached independently. Only the current set of files determines which
// messages overlap, so deleting a copy cannot erase data from a surviving file.
#[derive(Serialize, Deserialize)]
struct ClaudeLog {
    id: String,
    title: String,
    source: String,
    cwd: String,
    created_at_ms: i64,
    updated_at_ms: i64,
    path: String,
    sidechain: bool,
    agent_id: Option<String>,
    can_merge: bool,
    messages: Vec<ClaudeMessage>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
enum MessageId {
    Message(String),
    Row(String),
}

#[derive(Serialize, Deserialize)]
struct ClaudeMessage {
    id: Option<MessageId>,
    request_id: Option<String>,
    has_timestamp: bool,
    event: UsageEvent,
}

impl ClaudeMessage {
    fn key(&self) -> (Option<&MessageId>, Option<&str>, &str, bool) {
        (
            self.id.as_ref(),
            self.request_id.as_deref(),
            &self.event.model,
            self.has_timestamp,
        )
    }
}

fn identifier(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| !id.trim().is_empty())
}

fn read_claude_log(path: &Path) -> Result<ClaudeLog, String> {
    let file = File::open(path).map_err(|error| error.to_string())?;
    let metadata = file.metadata().ok();
    let mut id = path
        .file_stem()
        .ok_or("Missing session filename")?
        .to_string_lossy()
        .to_string();
    let mut title = String::new();
    let mut cwd = String::new();
    let mut source = String::new();
    let mut sidechain = None;
    let mut created_at_ms: Option<i64> = None;
    let mut updated_at_ms: Option<i64> = None;
    let mut messages: Vec<ClaudeMessage> = Vec::new();
    let mut indexes = HashMap::new();
    let mut explicit_session = false;
    let mut mixed_identity = false;
    let mut agent_id: Option<String> = None;

    for line in BufReader::new(file).lines() {
        let line = line.map_err(|error| error.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(&line) else {
            continue;
        };

        if let Some(session_id) = entry.get("sessionId").and_then(identifier) {
            mixed_identity |= explicit_session && id != session_id;
            explicit_session = true;
            id = session_id.to_string();
        }
        if let Some(agent) = entry.get("agentId").and_then(identifier) {
            mixed_identity |= agent_id
                .as_deref()
                .is_some_and(|previous| previous != agent);
            agent_id = Some(agent.to_string());
        }
        if title.is_empty() {
            if let Some(custom_title) = entry.get("customTitle").and_then(Value::as_str) {
                title = custom_title.to_string();
            } else if let Some(ai_title) = entry.get("aiTitle").and_then(Value::as_str) {
                title = ai_title.to_string();
            }
        }
        if let Some(value) = entry.get("cwd").and_then(identifier) {
            if cwd.is_empty() {
                cwd = value.to_owned();
            } else {
                mixed_identity |= cwd != value;
            }
        }
        if source.is_empty() {
            if let Some(source_value) = entry
                .get("entrypoint")
                .or_else(|| entry.get("promptSource"))
                .and_then(Value::as_str)
            {
                source = normalize_claude_source(Some(source_value));
            }
        }
        if let Some(value) = entry.get("isSidechain").and_then(Value::as_bool) {
            mixed_identity |= sidechain.is_some_and(|previous| previous != value);
            sidechain = Some(value);
        }

        let timestamp_ms = entry
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|timestamp| DateTime::parse_from_rfc3339(timestamp).ok())
            .map(|timestamp| timestamp.timestamp_millis());
        if let Some(timestamp_ms) = timestamp_ms {
            created_at_ms =
                Some(created_at_ms.map_or(timestamp_ms, |value| value.min(timestamp_ms)));
            updated_at_ms =
                Some(updated_at_ms.map_or(timestamp_ms, |value| value.max(timestamp_ms)));
        }

        if entry.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(usage) = entry.pointer("/message/usage") else {
            continue;
        };
        let total_tokens = usage_total(usage);
        if total_tokens == 0 {
            continue;
        }

        let message_id = entry
            .pointer("/message/id")
            .and_then(identifier)
            .map(|id| MessageId::Message(id.to_string()))
            .or_else(|| {
                entry
                    .get("uuid")
                    .and_then(identifier)
                    .map(|id| MessageId::Row(id.to_string()))
            });
        let model = entry
            .pointer("/message/model")
            .and_then(Value::as_str)
            .unwrap_or("Unknown")
            .to_string();
        let event = UsageEvent {
            thread_id: id.clone(),
            timestamp_ms: timestamp_ms.unwrap_or(0),
            model,
            total_tokens,
            plan_type: None,
            rate_limits: None,
        };

        let message = ClaudeMessage {
            request_id: entry
                .get("requestId")
                .and_then(identifier)
                .map(str::to_string),
            id: message_id,
            has_timestamp: timestamp_ms.is_some(),
            event,
        };
        // Repeated updates in the same log keep the last row on a timestamp tie.
        if let Some(key) = message.id.as_ref().filter(|_| !mixed_identity) {
            let identity = (
                key.clone(),
                message.request_id.clone(),
                message.event.model.clone(),
                message.has_timestamp,
            );
            let index = *indexes.entry(identity).or_insert(messages.len());
            if let Some(previous) = messages.get_mut(index) {
                if message.event.timestamp_ms >= previous.event.timestamp_ms {
                    *previous = message;
                }
                continue;
            }
        }
        messages.push(message);
    }

    let fallback_ms = metadata
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0);

    let sidechain = sidechain.unwrap_or_default();
    Ok(ClaudeLog {
        id: id.clone(),
        title: if title.is_empty() {
            format!("Claude session {}", id.chars().take(8).collect::<String>())
        } else {
            title
        },
        source: if sidechain && source.is_empty() {
            "子任务".to_string()
        } else if source.is_empty() {
            "Claude Code".to_string()
        } else {
            source
        },
        cwd,
        created_at_ms: created_at_ms.unwrap_or(fallback_ms),
        updated_at_ms: updated_at_ms.unwrap_or(fallback_ms),
        path: path.to_string_lossy().to_string(),
        can_merge: explicit_session
            && !mixed_identity
            && (!sidechain || agent_id.is_some())
            && messages.iter().any(|message| message.id.is_some()),
        sidechain,
        agent_id,
        messages,
    })
}

impl ClaudeLog {
    fn into_thread(self) -> Thread {
        let mut model_totals = HashMap::<String, u64>::new();
        let mut tokens_used = 0;
        let usage_events = self
            .messages
            .into_iter()
            .map(|message| {
                let mut event = message.event;
                // Older cache entries borrowed the previous row's timestamp.
                if !message.has_timestamp {
                    event.timestamp_ms = 0;
                }
                *model_totals.entry(event.model.clone()).or_default() += event.total_tokens;
                tokens_used += event.total_tokens;
                event
            })
            .collect();
        let model = model_totals
            .into_iter()
            .max_by(|(a, x), (b, y)| x.cmp(y).then(a.cmp(b)))
            .map(|(model, _)| model)
            .unwrap_or_else(|| "Unknown".to_string());
        Thread {
            id: self.id,
            title: self.title,
            source: self.source,
            cwd: self.cwd,
            archived: false,
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
            rollout_path: self.path,
            tokens_used,
            model,
            usage_events,
        }
    }
}

fn merge_claude_logs(logs: Vec<ClaudeLog>) -> Vec<Thread> {
    let mut indexes = HashMap::new();
    let mut sessions: Vec<ClaudeLog> = Vec::new();
    let mut merged = std::collections::HashSet::new();
    for mut log in logs {
        if log.can_merge {
            let key = (
                log.id.clone(),
                log.cwd.clone(),
                log.sidechain,
                log.agent_id.clone(),
            );
            let index = *indexes.entry(key).or_insert(sessions.len());
            if let Some(session) = sessions.get_mut(index) {
                merged.insert(index);
                if log.updated_at_ms > session.updated_at_ms {
                    std::mem::swap(session, &mut log);
                    // Keep the accumulated buffer as file metadata advances.
                    std::mem::swap(&mut session.messages, &mut log.messages);
                }
                session.created_at_ms = session.created_at_ms.min(log.created_at_ms);
                session.messages.extend(log.messages);
                continue;
            }
        }
        sessions.push(log);
    }
    for index in merged {
        let messages = &mut sessions[index].messages;
        // Newest update first, equal-time copies adjacent. Preserve conflicting
        // counts at the same timestamp and anonymous events, even if identical.
        // A fallback timestamp is not evidence that an update supersedes another.
        messages.sort_by(|a, b| {
            a.key()
                .cmp(&b.key())
                .then_with(|| {
                    b.has_timestamp
                        .then_some(b.event.timestamp_ms)
                        .cmp(&a.has_timestamp.then_some(a.event.timestamp_ms))
                })
                .then_with(|| a.event.total_tokens.cmp(&b.event.total_tokens))
        });
        messages.dedup_by(|next, kept| {
            next.id.is_some()
                && next.key() == kept.key()
                && ((next.has_timestamp && next.event.timestamp_ms < kept.event.timestamp_ms)
                    || next.event.total_tokens == kept.event.total_tokens)
        });
    }
    sessions.into_iter().map(ClaudeLog::into_thread).collect()
}

#[cfg(test)]
pub(crate) fn read_claude_session(path: &Path) -> Result<Thread, String> {
    read_claude_log(path).map(ClaudeLog::into_thread)
}

fn claude_estimated_token_limit(env_key: &str, fallback: u64) -> u64 {
    env::var(env_key)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(fallback)
}

fn estimated_rate_limit_window(
    id: &str,
    label: String,
    window_minutes: u64,
    used_tokens: u64,
    token_limit: u64,
    resets_at_ms: Option<i64>,
) -> RateLimitWindow {
    let used_percent = if token_limit > 0 {
        ((used_tokens as f64 / token_limit as f64) * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };

    RateLimitWindow {
        id: id.to_string(),
        label,
        used_percent,
        remaining_percent: (100.0 - used_percent).max(0.0),
        window_minutes,
        resets_at: resets_at_ms.and_then(iso_from_ms),
    }
}

pub(crate) fn build_claude_estimated_rate_limits(
    threads: &[Thread],
    now: DateTime<Local>,
) -> Option<RateLimits> {
    let samples = threads
        .iter()
        .flat_map(|thread| &thread.usage_events)
        .map(|event| (event.timestamp_ms, event.total_tokens));
    let usage = crate::statistics::rolling_usage(samples, now.timestamp_millis(), 300)?;
    let windows = [
        (
            "primary",
            "AI_USAGE_CLAUDE_5H_TOKEN_LIMIT",
            CLAUDE_ESTIMATED_5H_TOKEN_LIMIT,
        ),
        (
            "secondary",
            "AI_USAGE_CLAUDE_WEEKLY_TOKEN_LIMIT",
            CLAUDE_ESTIMATED_WEEKLY_TOKEN_LIMIT,
        ),
    ]
    .into_iter()
    .zip(usage)
    .map(|((id, key, fallback), window)| {
        estimated_rate_limit_window(
            id,
            rate_limit_window_label(window.minutes),
            window.minutes,
            window.tokens,
            claude_estimated_token_limit(key, fallback),
            window
                .earliest_ms
                .map(|ms| ms + window.minutes as i64 * 60_000),
        )
    })
    .collect();

    Some(RateLimits {
        updated_at: Some(iso_now()),
        limit_id: None,
        limit_name: None,
        plan_type: Some("local_estimate".to_string()),
        reached_type: None,
        windows,
    })
}

fn claude_email(value: &Value) -> Option<&str> {
    value
        .get("email")
        .or_else(|| value.get("emailAddress"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|email| is_display_identifier(email))
}

fn find_claude_plan_type(value: &Value, email: Option<&str>) -> Option<String> {
    const PLAN_KEYS: &[&str] = &[
        "plan",
        "planType",
        "plan_type",
        "planName",
        "plan_name",
        "subscription",
        "subscriptionType",
        "subscription_type",
        "subscriptionPlan",
        "subscription_plan",
        "tier",
        "billingPlan",
        "billing_plan",
        "membership",
        "membershipType",
        "membership_type",
        "seatTier",
        "seat_tier",
        "userRateLimitTier",
        "user_rate_limit_tier",
        "organizationRateLimitTier",
        "organization_rate_limit_tier",
        "sku",
    ];
    // Only join labels from the same account object. A deep search can
    // otherwise combine one user's email with another profile's subscription.
    let plan = if let Some(email) = email {
        [
            Some(value),
            value.get("primaryAccount"),
            value.get("oauthAccount"),
        ]
        .into_iter()
        .flatten()
        .filter(|account| claude_email(account) == Some(email))
        .find_map(|account| {
            account.as_object()?.iter().find_map(|(key, value)| {
                if !PLAN_KEYS
                    .iter()
                    .any(|candidate| key.eq_ignore_ascii_case(candidate))
                {
                    return None;
                }
                let text = value.as_str()?.trim();
                is_display_identifier(text).then(|| text.to_owned())
            })
        })
    } else {
        find_string_deep_ci(value, PLAN_KEYS)
    };
    plan.filter(|value| {
        !matches!(
            value.trim().to_lowercase().as_str(),
            "external" | "internal" | "oauth" | "claude_ai" | "claude.ai"
        )
    })
}

fn read_claude_config_plan_type(home: &Path, email: Option<&str>) -> Option<String> {
    let mut candidates = vec![home.join("settings.json")];
    if let Some(parent) = home.parent() {
        candidates.push(parent.join(".claude.json"));
    }
    if let Ok(entries) = fs::read_dir(home.join("backups")) {
        candidates.extend(entries.filter_map(Result::ok).map(|entry| entry.path()));
    }

    candidates
        .iter()
        .filter(|path| path.is_file())
        .find_map(|path| {
            let content = fs::read_to_string(path).ok()?;
            let parsed = parse_json_value(&content)?;
            find_claude_plan_type(&parsed, email)
        })
}

fn format_claude_plan_label(
    plan_type: Option<&str>,
    user_type: Option<&str>,
    is_claude_ai_auth: bool,
) -> String {
    if let Some(plan_type) = plan_type.map(str::trim).filter(|value| !value.is_empty()) {
        let normalized = plan_type
            .replace("Claude.ai", "")
            .replace("claude.ai", "")
            .replace("Anthropic", "")
            .replace("anthropic", "")
            .replace("Claude", "")
            .replace("claude", "")
            .replace("default", "");
        return format_plan_label("Claude", Some(&normalized));
    }

    if is_claude_ai_auth {
        return "Claude.ai account".to_string();
    }

    match user_type.unwrap_or("").trim() {
        "" => "Claude Code".to_string(),
        value => format!("Claude Code {}", value),
    }
}

#[derive(Default)]
struct ClaudeIdentity {
    email: Option<String>,
    user_type: Option<String>,
    is_claude_ai_auth: bool,
}

fn read_claude_account(home: &Path) -> Account {
    let telemetry_path = home.join("telemetry");
    let mut latest_ms = i64::MIN;
    let mut latest = ClaudeIdentity::default();
    let mut ambiguous = false;
    let mut saw_email = false;
    let mut plans: HashMap<Option<String>, (i64, String)> = HashMap::new();

    if telemetry_path.exists() {
        for entry in WalkDir::new(&telemetry_path)
            .max_depth(1)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_file())
            .filter(|entry| entry.path().extension().and_then(|ext| ext.to_str()) == Some("json"))
        {
            let Ok(file) = File::open(entry.path()) else {
                continue;
            };

            for line in BufReader::new(file).lines().map_while(Result::ok) {
                let Ok(event) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let data = event.get("event_data").unwrap_or(&event);
                let email = claude_email(data).map(str::to_owned);
                saw_email |= email.is_some();
                let user_type = data
                    .get("user_type")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| is_display_identifier(value))
                    .map(str::to_string);
                let is_claude_ai_auth = data
                    .pointer("/env/is_claude_ai_auth")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let plan_type = find_claude_plan_type(data, email.as_deref());

                let timestamp_ms = data
                    .get("client_timestamp")
                    .and_then(Value::as_str)
                    .and_then(|timestamp| DateTime::parse_from_rfc3339(timestamp).ok())
                    .map(|timestamp| timestamp.timestamp_millis())
                    .unwrap_or(0);
                if timestamp_ms >= latest_ms
                    && (email.is_some() || user_type.is_some() || is_claude_ai_auth)
                {
                    // Equally recent identities in separate files have no reliable order.
                    ambiguous = timestamp_ms == latest_ms && (ambiguous || latest.email != email);
                    latest_ms = timestamp_ms;
                    latest = ClaudeIdentity {
                        email: email.clone(),
                        user_type,
                        is_claude_ai_auth,
                    };
                }

                if let Some(plan) = plan_type {
                    let entry = plans
                        .entry(email)
                        .or_insert_with(|| (i64::MIN, String::new()));
                    if timestamp_ms >= entry.0 {
                        *entry = (timestamp_ms, plan);
                    }
                }
            }
        }
    }

    if ambiguous {
        latest = ClaudeIdentity::default();
    }
    let ClaudeIdentity {
        email,
        user_type,
        is_claude_ai_auth,
    } = latest;
    // The email is only a display hint. Never tag cached sessions with it.
    let plan_type = if saw_email && email.is_none() {
        None
    } else {
        plans
            .remove(&email)
            .map(|(_, plan)| plan)
            .or_else(|| read_claude_config_plan_type(home, email.as_deref()))
    };
    let display_name = email.unwrap_or_else(|| "Claude Code".to_string());
    let plan_label = format_claude_plan_label(
        plan_type.as_deref(),
        user_type.as_deref(),
        is_claude_ai_auth,
    );
    let account_plan_type = plan_type.or(user_type);

    Account {
        initials: initials_from_name(&display_name, "CC"),
        display_name,
        plan_type: account_plan_type,
        plan_label,
        plan_monthly_usd: None,
    }
}

fn is_claude_session_file(path: &Path) -> bool {
    path.extension().and_then(|extension| extension.to_str()) == Some("jsonl")
}

const PARSER_VERSION: &str = "claude-session-v3";

fn scan_claude_files(
    cache: &ScanCacheStore,
    request: ScanRequest,
) -> (Vec<Thread>, ScanDiagnostics) {
    let outcome = cache.scan(request, |path| read_claude_log(path).map(|log| vec![log]));
    let diagnostics = outcome.diagnostics.clone();
    (merge_claude_logs(outcome.into_values()), diagnostics)
}

pub(super) fn read_claude_stats(
    settings: &Settings,
    scan_cache: &ScanCacheStore,
    force: bool,
) -> Result<StatsScanResult, String> {
    let started_at = Instant::now();
    let chart_days = settings.chart_days.clamp(MIN_CHART_DAYS, MAX_CHART_DAYS);
    let home = claude_home(settings);
    let projects_path = home.join("projects");
    let paths = json!({
      "claudeHome": home.to_string_lossy(),
      "projectsPath": projects_path.to_string_lossy(),
      "settingsPath": home.join("settings.json").to_string_lossy(),
      "historyPath": home.join("history.jsonl").to_string_lossy()
    });

    if !projects_path.exists() {
        let stats = empty_stats(
            "Claude Code",
            "CC",
            chart_days,
            format!(
                "Claude Code session logs not found at {}",
                projects_path.to_string_lossy()
            ),
            paths,
        );
        return Ok(finish_scan(
            "claude",
            started_at,
            stats,
            ScanDiagnostics::empty("claude", force),
        ));
    }

    let files = scan_all_candidate_files(&projects_path, is_claude_session_file)
        .map_err(|failures| scan_enumeration_error("claude", failures))?;
    let (threads, diagnostics) = scan_claude_files(
        scan_cache,
        scan_request(
            "claude",
            PARSER_VERSION,
            std::slice::from_ref(&projects_path),
            files,
            force,
        ),
    );

    scan_cache.check_cancelled()?;
    let account = read_claude_account(&home);
    let pricing = Some(Pricing {
        label: "Local token and usage-window estimate".to_string(),
        url: None,
        checked_at: "2026-06-30".to_string(),
    });

    let now = Local::now();
    let estimated_rate_limits = build_claude_estimated_rate_limits(&threads, now);
    let mut stats = build_stats_from_threads(
        threads, now, chart_days, account, pricing, None, false, paths,
    );
    stats.rate_limits = estimated_rate_limits;

    Ok(finish_scan("claude", started_at, stats, diagnostics))
}

#[cfg(test)]
mod tests;
