pub(super) mod chatgpt;
pub(super) mod claude;
pub(super) mod codex;
pub(super) mod copilot;
pub(super) mod cursor;
pub(super) mod messages;
pub(super) mod storage;

use crate::{
    codex_account_usage, scan_cache::ScanCacheStore, usage_history_path, Settings, StatsScanResult,
};

pub(super) fn read_stats_for_provider(
    settings: &Settings,
    provider: &str,
    scan_cache: &ScanCacheStore,
    force: bool,
    logins: &codex::LoginTracker,
    query_account: bool,
) -> Result<StatsScanResult, String> {
    match provider {
        "claude" => claude::read_claude_stats(settings, scan_cache, force),
        "copilot" => copilot::read_copilot_stats(settings, scan_cache, force),
        "cursor" => cursor::read_cursor_stats(settings, scan_cache, force),
        "chatgpt" => chatgpt::read_chatgpt_stats(settings, scan_cache, force),
        "codex" => codex::read_codex_stats(
            settings,
            scan_cache,
            force,
            &usage_history_path(),
            logins,
            query_account.then_some(codex_account_usage::read_account_usage),
        ),
        _ => Err("Unknown provider.".into()),
    }
}
