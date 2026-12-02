mod advisor_http;
mod cache_cleaner;
mod cleanup_history;
mod direct_delete;
mod disk_cleaner;
pub use disk_cleaner::readonly_audit;
mod full_cleanup_rules;
mod maintenance_rules;
mod portable_data;
mod rule_catalog;
mod rule_probe;
mod shared_scan;
mod shared_tree;
#[cfg(windows)]
mod single_instance;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use include_dir::{include_dir, Dir};
use pinkbin_scaffold::{
    compile_all, detect_compiled, load_dir, parse_toml, CompiledScaffold, Scaffold,
};
use pinkbin_scanner::{scan_with_stats, Node, ScanOptions, ScanStats};

use tauri::{AppHandle, Manager, State};

#[derive(serde::Serialize)]
struct AppInfo {
    version: &'static str,
    build_date: &'static str,
}

#[tauri::command]
fn get_app_info() -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION"),
        build_date: env!("PINKBIN_BUILD_DATE"),
    }
}

fn app_data_dir(app: &AppHandle) -> PathBuf {
    app.state::<portable_data::PortableData>().root.clone()
}

fn startup_error(message: &str) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let message: Vec<u16> = message.encode_utf16().chain(Some(0)).collect();
        let title: Vec<u16> = "Pinkbin 无法启动".encode_utf16().chain(Some(0)).collect();
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                message.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
    }
    #[cfg(not(windows))]
    eprintln!("Pinkbin 无法启动：{message}");
}

// Compile-time embed of repo-root scaffolds/. Used as the lowest-priority
// fallback in load_all_scaffolds so a portable raw exe (no resource_dir,
// arbitrary cwd) still ships with all packaged scaffolds.
static EMBEDDED_SCAFFOLDS: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/../../../scaffolds");

#[derive(serde::Serialize, Clone)]
struct ScanProgressEvent {
    files_seen: u64,
    bytes_seen: u64,
    current_path: String,
}

// Serialize shared results without cloning the directory tree on every poll.
fn serialize_shared_option<T: serde::Serialize, S: serde::Serializer>(
    value: &Option<Arc<T>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serde::Serialize::serialize(&value.as_deref(), serializer)
}

#[derive(Clone, serde::Serialize)]
struct ScanSession {
    scan_id: String,
    path: String,
    status: &'static str,
    progress: Option<ScanProgressEvent>,
    #[serde(serialize_with = "serialize_shared_option")]
    result: Option<Arc<Node>>,
    error: Option<String>,
    stats: Option<ScanStatsEvent>,
    epoch: u64,
    invalidated: bool,
    result_key: Option<String>,
}

#[derive(Default, Clone)]
struct ScanSessionState(Arc<Mutex<Option<ScanSession>>>);

#[tauri::command]
fn get_scan_session(
    state: State<'_, ScanSessionState>,
    disks: State<'_, disk_cleaner::DiskCleanerState>,
) -> Result<Option<ScanSession>, String> {
    let mut slot = state.0.lock().map_err(|e| e.to_string())?;
    if let Some(s) = slot
        .as_mut()
        .filter(|s| s.status == "completed" && s.epoch != disk_cleaner::shared_epoch(disks.inner()))
    {
        s.status = "failed";
        s.result = None;
        s.invalidated = true;
        s.error = Some("文件列表可能已变化，请重新扫描以更新".into());
    }
    Ok(slot.clone())
}
#[tauri::command]
fn start_scan_session(
    app: AppHandle,
    state: State<'_, AppState>,
    sessions: State<'_, ScanSessionState>,
    disks: State<'_, disk_cleaner::DiskCleanerState>,
    path: String,
    force: Option<bool>,
) -> Result<ScanSession, String> {
    let compiled = state.scaffolds.clone();
    let shared = sessions.inner().clone();
    let disk_state = disks.inner().clone();
    let mut slot = shared.0.lock().map_err(|e| e.to_string())?;
    if let Some(s) = slot.as_ref().filter(|s| s.status == "running") {
        return Ok(s.clone());
    }
    let session = ScanSession {
        scan_id: format!(
            "scan-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ),
        path: path.clone(),
        status: "running",
        progress: None,
        result: None,
        error: None,
        stats: None,
        epoch: disk_cleaner::shared_epoch(&disk_state),
        invalidated: false,
        result_key: None,
    };
    *slot = Some(session.clone());
    drop(slot);
    let scan_id = session.scan_id.clone();
    tauri::async_runtime::spawn(async move {
        let worker_state = shared.clone();
        let worker_id = scan_id.clone();
        let epoch_state = disk_state.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            let started = std::time::Instant::now();
            let starting_epoch = disk_cleaner::shared_epoch(&disk_state);
            let publish = |files_seen, bytes_seen, current_path: String| {
                let event = ScanProgressEvent {
                    files_seen,
                    bytes_seen,
                    current_path,
                };
                if let Ok(mut slot) = worker_state.0.lock() {
                    if let Some(s) = slot
                        .as_mut()
                        .filter(|s| s.scan_id == worker_id && s.status == "running")
                    {
                        s.progress = Some(event);
                    }
                }
            };
            if let Some(shared_result) = disk_cleaner::shared_home_scan(
                &app,
                &disk_state,
                Path::new(&path),
                force.unwrap_or(false),
                |p| publish(p.files, p.bytes, p.root),
            )? {
                let event = ScanStatsEvent {
                    mode: if shared_result.reused {
                        "shared_reuse".into()
                    } else {
                        "shared_walk".into()
                    },
                    mft_attempted: false,
                    mft_succeeded: false,
                    mft_ms: 0,
                    walk_ms: if shared_result.reused {
                        0
                    } else {
                        shared_result.elapsed_ms
                    },
                    build_tree_ms: 0,
                    scanner_total_ms: shared_result.elapsed_ms,
                    tag_ms: 0,
                    cmd_total_ms: started.elapsed().as_millis() as u64,
                    files_seen: shared_result.node.file_count,
                    bytes_seen: shared_result.node.size,
                    dirs_in_acc: 0,
                };
                return Ok::<_, String>((
                    shared_result.node,
                    event,
                    shared_result.epoch,
                    Some(shared_result.result_key),
                ));
            }
            let (mut node, stats) =
                scan_with_stats(PathBuf::from(path), ScanOptions::default(), |p| {
                    publish(p.files_seen, p.bytes_seen, p.current_path.clone())
                })
                .map_err(|e| e.to_string())?;
            let tagging = std::time::Instant::now();
            tag_and_truncate(&mut node, &compiled, 0);
            let event = ScanStatsEvent::from((
                started.elapsed().as_millis() as u64,
                tagging.elapsed().as_millis() as u64,
                &stats,
            ));
            Ok((Arc::new(node), event, starting_epoch, None))
        })
        .await
        .map_err(|e| format!("扫描任务异常：{e}"))
        .and_then(|r| r);
        if let Ok(mut slot) = shared.0.lock() {
            if let Some(s) = slot
                .as_mut()
                .filter(|s| s.scan_id == scan_id && s.status == "running")
            {
                match outcome {
                    Ok((node, stats, epoch, key))
                        if epoch == disk_cleaner::shared_epoch(&epoch_state) =>
                    {
                        s.result = Some(node);
                        s.stats = Some(stats);
                        s.epoch = epoch;
                        s.result_key = key;
                        s.status = "completed";
                    }
                    Ok(_) => {
                        s.status = "failed";
                        s.invalidated = true;
                        s.error = Some("文件列表可能已变化，请重新扫描以更新".into());
                    }
                    Err(e) => {
                        s.status = "failed";
                        s.error = Some(e);
                    }
                }
            }
        }
    });
    Ok(session)
}

struct AppState {
    scaffolds: Arc<Vec<CompiledScaffold>>,
}

/// Walks `node` in place, filling `scaffold_id` for directories and truncating
/// each level's children to the same depth-based caps the old frontend
/// `tagScaffolds` applied (depth<2 → 100, depth<4 → 50, else → 20).
///
/// Order matters: we recurse into ALL children first to propagate scaffold tags
/// fully, then apply a tag-aware truncation that keeps any subtree containing a
/// match before falling back to "biggest N" by size. Without this, a deep
/// scaffold target (e.g. `C:\Users\<u>\Documents\xwechat_files`) or one nested
/// inside a populated install dir (`Weixin\<v>\WeChatPlayer.bin`) could be
/// truncated out at deeper scan roots where the cap shrinks to 20.
fn tag_and_truncate(node: &mut Node, compiled: &[CompiledScaffold], depth: usize) {
    if node.is_dir {
        node.scaffold_id = detect_compiled(compiled, std::path::Path::new(&node.path));
    }
    for c in &mut node.children {
        tag_and_truncate(c, compiled, depth + 1);
    }
    let cap = if depth < 2 {
        100
    } else if depth < 4 {
        50
    } else {
        20
    };
    if node.children.len() > cap {
        // Partition tagged subtrees first (preserving their original size-desc
        // order), then fill remaining slots from the rest. Cap the tagged group
        // at `cap` too, so a freak case with > cap matches at one level still
        // produces a bounded tree.
        let (tagged, rest): (Vec<Node>, Vec<Node>) =
            node.children.drain(..).partition(has_scaffold_tag);
        let mut survivors: Vec<Node> = tagged.into_iter().take(cap).collect();
        let need = cap.saturating_sub(survivors.len());
        survivors.extend(rest.into_iter().take(need));
        // Restore size-desc order for display (partition mixed tagged in front).
        survivors.sort_by_key(|c| std::cmp::Reverse(c.size));
        node.children = survivors;
    }
}

/// True if `n` itself, or any descendant, has a scaffold_id assigned. Used by
/// `tag_and_truncate` to decide which subtrees must survive truncation.
fn has_scaffold_tag(n: &Node) -> bool {
    n.scaffold_id.is_some() || n.children.iter().any(has_scaffold_tag)
}

#[derive(serde::Serialize, Clone)]
struct ScanStatsEvent {
    mode: String,
    mft_attempted: bool,
    mft_succeeded: bool,
    mft_ms: u64,
    walk_ms: u64,
    build_tree_ms: u64,
    /// Time inside `scan_with_stats` (mft_ms + walk_ms + build_tree_ms + overhead).
    scanner_total_ms: u64,
    /// Time spent in the post-scan tag-and-truncate pass (replaces frontend tagScaffolds).
    tag_ms: u64,
    /// Time inside the `scan_path` command (scanner_total_ms + tag_ms + spawn_blocking overhead).
    cmd_total_ms: u64,
    files_seen: u64,
    bytes_seen: u64,
    dirs_in_acc: u64,
}

impl From<(u64, u64, &ScanStats)> for ScanStatsEvent {
    fn from((cmd_ms, tag_ms, s): (u64, u64, &ScanStats)) -> Self {
        Self {
            mode: s.mode.clone(),
            mft_attempted: s.mft_attempted,
            mft_succeeded: s.mft_succeeded,
            mft_ms: s.mft_ms,
            walk_ms: s.walk_ms,
            build_tree_ms: s.build_tree_ms,
            scanner_total_ms: s.total_ms,
            tag_ms,
            cmd_total_ms: cmd_ms,
            files_seen: s.files_seen,
            bytes_seen: s.bytes_seen,
            dirs_in_acc: s.dirs_in_acc,
        }
    }
}

/// Open the OS file manager and reveal `path`. On Windows this uses
/// `explorer.exe /select,...` for files (so the file is highlighted) or just
/// the directory itself for directories. On macOS it's `open -R`. On Linux
/// it's `xdg-open` of the parent directory (no portable "select" verb).
#[tauri::command]
fn reveal_in_explorer(path: String) -> Result<(), String> {
    let p = std::path::Path::new(&path);
    if !p.exists() {
        return Err(format!("path does not exist: {path}"));
    }
    #[cfg(target_os = "windows")]
    {
        if p.is_dir() {
            std::process::Command::new("explorer")
                .arg(p)
                .spawn()
                .map_err(|e| e.to_string())?;
        } else {
            std::process::Command::new("explorer")
                .arg(format!("/select,{}", p.display()))
                .spawn()
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg("-R")
            .arg(p)
            .spawn()
            .map_err(|e| e.to_string())?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let target = if p.is_dir() {
            p.to_path_buf()
        } else {
            p.parent().unwrap_or(p).to_path_buf()
        };
        std::process::Command::new("xdg-open")
            .arg(target)
            .spawn()
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(windows)]
    let _instance = match single_instance::claim() {
        Ok(Some(lease)) => lease,
        Ok(None) => return,
        Err(message) => {
            startup_error(&message);
            return;
        }
    };
    // Resolve and migrate before plugins read state or any WebView is created.
    let portable = match portable_data::initialize() {
        Ok(paths) => paths,
        Err(message) => {
            startup_error(&message);
            std::process::exit(1);
        }
    };
    let state_path = portable.root.join(".window-state.json");
    let Some(state_filename) = state_path.to_str().map(str::to_owned) else {
        startup_error("软件所在目录包含无法识别的字符，请将 Pinkbin 移到普通文件夹后重试。");
        std::process::exit(1);
    };
    // WebView2 environment overrides would otherwise bypass the portable path.
    // This only changes the new process, never the Windows/user environment.
    std::env::remove_var("WEBVIEW2_USER_DATA_FOLDER");
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let window_state_flags = tauri_plugin_window_state::StateFlags::SIZE
        | tauri_plugin_window_state::StateFlags::POSITION
        | tauri_plugin_window_state::StateFlags::MAXIMIZED;
    let first_page_load = std::sync::Once::new();

    let result = tauri::Builder::default()
        .manage(portable)
        .plugin(tauri_plugin_dialog::init())
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_filename(state_filename)
                .with_state_flags(window_state_flags)
                .skip_initial_state("main")
                .build(),
        )
        .on_page_load(move |webview, payload| {
            use tauri_plugin_window_state::WindowExt;
            if webview.label() != "main"
                || !matches!(payload.event(), tauri::webview::PageLoadEvent::Finished)
            {
                return;
            }
            // Restore only at startup. Reloading the page keeps the live window geometry.
            first_page_load.call_once(|| {
                let window = webview.window();
                if let Err(error) = window.restore_state(window_state_flags) {
                    tracing::warn!("窗口状态恢复失败，使用当前尺寸显示：{error}");
                }
                if let Err(error) = window.show() {
                    tracing::error!("显示主窗口失败：{error}");
                }
                let _ = window.set_focus();
            });
        })
        .setup(|app| {
            app.manage(advisor_http::AdvisorHttpState::default());
            app.manage(cache_cleaner::CacheCleanerState::default());
            app.manage(disk_cleaner::DiskCleanerState::default());
            app.manage(ScanSessionState::default());
            let data_dir = app_data_dir(app.handle());

            let scaffolds = load_all_scaffolds(app.handle());
            tracing::info!("loaded {} scaffolds", scaffolds.len());

            app.manage(AppState {
                scaffolds: Arc::new(compile_all(&scaffolds)),
            });
            let config = app
                .config()
                .app
                .windows
                .iter()
                .find(|window| window.label == "main")
                .cloned()
                .ok_or_else(|| std::io::Error::other("主窗口配置缺失"))?;
            tauri::WebviewWindowBuilder::from_config(app.handle(), &config)?
                .data_directory(data_dir.join("WebView"))
                .build()?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            advisor_http::advisor_http_request,
            get_app_info,
            cache_cleaner::start_cache_cleanup_scan,
            cache_cleaner::get_cache_cleanup_scan,
            cache_cleaner::execute_cache_cleanup,
            disk_cleaner::list_cleanup_drives,
            disk_cleaner::start_disk_cleanup_scan,
            disk_cleaner::get_disk_cleanup_scan,
            disk_cleaner::get_disk_cleanup_execution,
            disk_cleaner::cancel_disk_cleanup_scan,
            disk_cleaner::execute_disk_cleanup,
            disk_cleaner::execute_recommended_cleanup,
            cleanup_history::list_cleanup_history,
            start_scan_session,
            get_scan_session,
            reveal_in_explorer,
        ])
        .run(tauri::generate_context!());
    if let Err(error) = result {
        startup_error(&format!("界面启动失败：{error}\n请确认 WebView2 已安装，且 PinkbinData 目录可写、未被其他程序占用。"));
        std::process::exit(1);
    }
}

fn load_all_scaffolds(handle: &AppHandle) -> Vec<Scaffold> {
    use std::collections::HashMap;
    let mut by_id: HashMap<String, Scaffold> = HashMap::new();
    let mut candidates: Vec<PathBuf> = Vec::new();
    // Resource dir takes precedence — packaged scaffolds. Then user override
    // (app_data_dir) — community-contributed scaffolds win over bundled ones
    // with the same id.
    if let Ok(p) = handle.path().resource_dir() {
        candidates.push(p.join("scaffolds"));
    }
    candidates.push(PathBuf::from("scaffolds"));
    candidates.push(PathBuf::from("../../scaffolds"));
    candidates.push(PathBuf::from("../../../scaffolds"));
    candidates.push(app_data_dir(handle).join("scaffolds"));
    for p in &candidates {
        if !p.exists() {
            continue;
        }
        match load_dir(p) {
            Ok(v) => {
                for s in v {
                    by_id.insert(s.id.clone(), s);
                }
            }
            Err(e) => tracing::warn!("could not load scaffolds from {:?}: {}", p, e),
        }
    }
    // Lowest-priority fallback: if no external source provided a given id,
    // fill it from the compile-time embed. This is what makes the portable
    // raw exe (cwd=Downloads, no resource_dir/scaffolds) usable.
    for f in EMBEDDED_SCAFFOLDS.files() {
        if f.path().extension().and_then(|e| e.to_str()) != Some("toml") {
            continue;
        }
        let Some(text) = f.contents_utf8() else {
            continue;
        };
        match parse_toml(text) {
            Ok(s) => {
                by_id.entry(s.id.clone()).or_insert(s);
            }
            Err(e) => {
                tracing::warn!("embedded scaffold parse error in {:?}: {}", f.path(), e)
            }
        }
    }
    let mut out: Vec<Scaffold> = by_id.into_values().collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}
