//! Compiled only for the isolated debug acceptance binary. No arbitrary
//! path, script or command is accepted from the webview.
use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use codex_history::store::{self, Collection};
use serde_json::json;
use std::{fs, path::Path, sync::OnceLock, time::Duration};

static ROOT: OnceLock<PathBuf> = OnceLock::new();
static BEFORE_RETENTION: OnceLock<store::Stamp> = OnceLock::new();
// Each checkpoint also specifies the complete expected CLI call prefix.
const CALLS: &[&str] = &[
    "alpha", "offline", "live", "alpha", "beta", "beta", "stall", "offline",
];
const PEER_STEPS: &[(&str, usize)] = &[("peer-open", 8), ("peer-paused", 8)];
const STEPS: &[(&str, usize)] = &[
    ("initial", 1),
    ("offline", 2),
    ("retention", 2),
    ("live", 3),
    ("paused", 3),
    ("recovered", 3),
    ("deleted", 3),
    ("restored", 3),
    ("resumed", 4),
    ("switch", 4),
    ("beta", 5),
    ("hide", 5),
    ("reopened", 6),
    ("race", 7),
    ("cancelled", 8),
    ("interrupt", 8),
    ("restart", 8),
    ("migrated", 8),
    ("rollback", 8),
    ("done", 8),
];
static NEXT: Mutex<usize> = Mutex::new(0);

pub fn root() -> &'static Path {
    ROOT.get().expect("isolated test root required")
}

fn login(name: &str) {
    let claims =
        URL_SAFE_NO_PAD.encode(json!({"sub":name,"name":format!("Dial {name}")}).to_string());
    let auth = json!({"tokens":{"account_id":"test","id_token":format!("demo.{claims}.demo")}});
    persistence::write_json_file(&root().join("codex/auth.json"), &auth).unwrap();
}

pub fn mock_cli(home: &Path) -> Result<PathBuf, String> {
    if home != root().join("codex") {
        return Err("unexpected fixture path".into());
    }
    Ok(root().join(format!("mock codex{}", env::consts::EXE_SUFFIX)))
}

fn is_peer() -> bool {
    env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--peer"))
}

pub fn prepare() {
    let dir = env::current_dir().unwrap();
    assert!(dir
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("dial-e2e-"));
    assert_eq!(
        fs::read(dir.join("fixture.marker")).unwrap(),
        b"dial-acceptance"
    );
    ROOT.set(dir).unwrap();
    let home = root().join("codex");
    assert!(mock_cli(&home).unwrap().is_file());
    assert_eq!(
        settings_path(),
        root().join("config/ai-usage/settings.json")
    );
    match env::args_os().nth(1).as_deref().and_then(|v| v.to_str()) {
        Some("--peer") => {
            // Start a second full app. Use exactly the root that the first
            // window just verified and keep its blocked CLI request alive.
            assert!(root().join("before-peer").is_file());
            assert!(check("race", 7));
            return;
        }
        Some("--restart") => {
            assert_eq!(fs::read(root().join("interrupted")).unwrap(), b"v2-staged");
            assert!(usage_history_path().with_extension("v2.json").is_file());
            assert!(check("restart", CALLS.len()));
            *NEXT.lock().unwrap() = STEPS.iter().position(|s| s.0 == "restart").unwrap();
            return;
        }
        None => {}
        _ => panic!("unexpected acceptance argument"),
    }
    fs::create_dir(&home).unwrap();
    fs::create_dir(root().join("config")).unwrap();
    let settings = Settings {
        language: "en".into(),
        enabled_providers: vec!["codex".into()],
        codex_home: home.to_str().unwrap().to_owned(),
        ..settings::default_settings()
    };
    persistence::write_json_file(&settings_path(), &settings).unwrap();
    // Keep the sample outside 30 days but inside 90/365 across calendar years.
    let day = chrono::Utc::now().date_naive() - chrono::Days::new(45);
    fs::write(home.join("day.txt"), day.to_string()).unwrap();
    login("Alpha");
    fs::write(home.join("mode.txt"), "alpha").unwrap();
}

pub fn start(view: &tauri::Webview, payload: &tauri::webview::PageLoadPayload<'_>) {
    if view.label() == "main" && matches!(payload.event(), tauri::webview::PageLoadEvent::Finished)
    {
        let restart = root().join("interrupted").is_file();
        let peer = is_peer();
        let script = include_str!("../../tests/desktop/scenario.js");
        let day: chrono::NaiveDate = fs::read_to_string(root().join("codex/day.txt"))
            .unwrap()
            .parse()
            .unwrap();
        view.eval(format!(
            "window.dialPeer = {peer}; window.dialRestart = {restart}; window.dialDay = '{day}';\n{script}"
        ))
        .unwrap();
    }
}

fn check(step: &str, count: usize) -> bool {
    let home = root().join("codex");
    let calls = fs::read_to_string(home.join("calls.txt")).unwrap_or_default();
    if !calls.lines().eq(CALLS[..count].iter().copied()) {
        return false;
    }
    let Ok((state, history)) = store::read(&usage_history_path()) else {
        return false;
    };
    let a = format!("{}::test::Alpha", home.display());
    let b = format!("{}::test::Beta", home.display());
    let total = |key: &str| {
        history
            .codex_accounts
            .get(key)
            .and_then(|s| s.lifetime_tokens)
    };
    let deleted = matches!(step, "deleted" | "restored");
    let after_peer = matches!(
        step,
        "peer-paused" | "cancelled" | "interrupt" | "restart" | "migrated" | "rollback" | "done"
    );
    let collection = match step {
        "live" => Collection::LiveOnly,
        "paused" | "recovered" | "deleted" | "restored" => Collection::Paused,
        _ if after_peer => Collection::Paused,
        _ => Collection::Normal,
    };
    let path = usage_history_path();
    let active = if step == "migrated" {
        path.with_extension("v2.json")
    } else {
        path.clone()
    };
    let beta = CALLS[..count].contains(&"beta");
    state.selected_path(&path) == active
        && (!after_peer || fs::read(path).unwrap() == fs::read(root().join("before-peer")).unwrap())
        && state.access(&home, None).collection == collection
        && total(&a) == (!deleted).then_some(12345)
        && total(&b) == beta.then_some(43210)
        && history.codex_accounts.len() == usize::from(!deleted) + usize::from(beta)
        && state.shared(&home) == (step == "deleted" || beta)
}

// A lock held for the lifetime of the blocked mock proves the query started
// and the child was stopped well before the real 30-second CLI timeout.
async fn wait_for_mock(running: bool) -> bool {
    let marker = root().join("codex/blocked.lock");
    for _ in 0..200 {
        if let Ok(file) = fs::File::options().read(true).write(true).open(&marker) {
            match file.try_lock() {
                Err(fs::TryLockError::WouldBlock) if running => return true,
                Ok(()) if !running => return true,
                _ => {}
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

// Wait without blocking the event loop or holding the test sequence lock.
// Keep the deadline below the 30-second RPC deadline: a timeout must not
// accidentally be counted as a successful cross-window cancellation.
async fn run_peer() -> bool {
    let mut child = std::process::Command::new(env::current_exe().unwrap())
        .arg("--peer")
        .current_dir(root())
        .env("WEBVIEW2_USER_DATA_FOLDER", root().join("peer-webview2"))
        .env("XDG_CACHE_HOME", root().join("peer-cache"))
        .env("XDG_DATA_HOME", root().join("peer-data"))
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(18);
    while std::time::Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) => {
                return status.success()
                    && fs::read(root().join("peer-complete"))
                        .is_ok_and(|bytes| bytes == b"paused");
            }
            Ok(None) => tokio::time::sleep(Duration::from_millis(50)).await,
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    false
}

// Exit inside the real writer, after publication of the staged v2 file but
// before selecting it. This skips Rust destructors and normal Tauri shutdown.
fn interrupt_switch() -> ! {
    let path = usage_history_path();
    let home = root().join("codex");
    let candidate = path.with_extension("v2.json");
    assert!(!candidate.exists());
    let (_, info) = store::preview(&path, &home).unwrap();
    let _ = store::switch(&path, &home, "v2", &info.revision, || {
        if candidate.is_file() {
            fs::write(root().join("interrupted"), b"v2-staged").unwrap();
            std::process::exit(86);
        }
        Ok(())
    });
    panic!("missing interruption point");
}

#[tauri::command]
pub async fn desktop_step(app: tauri::AppHandle, window: tauri::Window, step: String) -> bool {
    if window.label() != "main" {
        return false;
    }
    let ready = match step.as_str() {
        "race" | "peer-open" => window.is_visible().unwrap_or(false) && wait_for_mock(true).await,
        "cancelled" => wait_for_mock(false).await,
        _ => true,
    };
    let steps = if is_peer() { PEER_STEPS } else { STEPS };
    let accepted = {
        let mut index = NEXT.lock().unwrap();
        let accepted = ready
            && steps
                .get(*index)
                .is_some_and(|&(expected, count)| step == expected && check(expected, count));
        if accepted {
            *index += 1;
        }
        accepted
    };
    if !accepted {
        if step.len() < 50 && step.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            eprintln!("desktop acceptance failed at {step}");
        }
        app.exit(1);
        return false;
    }
    eprintln!("desktop acceptance passed {step}");
    let mode = root().join("codex/mode.txt");
    match step.as_str() {
        "initial" => fs::write(mode, "offline").unwrap(),
        "offline" => BEFORE_RETENTION
            .set(store::Stamp::read(&usage_history_path()))
            .unwrap(),
        "retention" => {
            BEFORE_RETENTION
                .get()
                .unwrap()
                .check(&usage_history_path())
                .unwrap();
            fs::write(mode, "live").unwrap();
        }
        "paused" => fs::rename(
            usage_history_path().with_extension("state.json"),
            root().join("before-fault"),
        )
        .unwrap(),
        "recovered" => assert_eq!(
            fs::read(usage_history_path().with_extension("state.json")).unwrap(),
            fs::read(root().join("before-fault")).unwrap()
        ),
        "restored" => fs::write(mode, "alpha").unwrap(),
        "switch" => {
            fs::write(mode, "beta").unwrap();
            login("Beta");
        }
        "hide" => {
            window.close().unwrap();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(1));
                if window.is_visible().unwrap_or(true) {
                    app.exit(1);
                    return;
                }
                show_main_window(&app);
            });
        }
        "reopened" => fs::write(mode, "stall").unwrap(),
        "race" => {
            fs::copy(usage_history_path(), root().join("before-peer")).unwrap();
            // The first mock has already read "stall" and holds its lock.
            // The peer must load Beta from cache without updating history.
            fs::write(mode, "offline").unwrap();
            if !run_peer().await {
                eprintln!("desktop acceptance failed waiting for second window");
                app.exit(1);
                return false;
            }
        }
        "peer-paused" => {
            fs::write(root().join("peer-complete"), b"paused").unwrap();
            app.exit(0);
        }
        "interrupt" => interrupt_switch(),
        "done" => {
            fs::write(root().join("passed"), b"ok").unwrap();
            app.exit(0);
        }
        _ => {}
    }
    true
}
