use super::*;
use crate::cache_cleaner::RecommendedPreview;
use crate::shared_scan::{Inventory, ResultView, SharedProgress};
use pinkbin_scaffold::CompiledScaffold;
use pinkbin_scanner::Node;
use std::cmp::Reverse;

pub(super) struct DriveCapture {
    snapshot: Snapshot,
    tree: Arc<Node>,
    stats: Stats,
    warnings: Vec<String>,
    recommended: RecommendedPreview,
    overview: Vec<SpaceUsage>,
    unclassified_caches: Vec<SpaceUsage>,
    overview_limited: bool,
}
impl Inventory for DriveCapture {
    fn fresh(&self) -> bool {
        self.snapshot.created.elapsed().is_ok_and(|age| age <= TTL)
    }
}

fn combine_stats(left: &mut Stats, right: &Stats) {
    left.scanned_files = left.scanned_files.saturating_add(right.scanned_files);
    left.scanned_bytes = left.scanned_bytes.saturating_add(right.scanned_bytes);
    left.scanned_directories += right.scanned_directories;
    left.denied_directories += right.denied_directories;
    left.protected_directories += right.protected_directories;
    left.linked_entries += right.linked_entries;
    left.limited |= right.limited;
    left.cancelled |= right.cancelled;
    left.rule_reuse.marker_cache_hits += right.rule_reuse.marker_cache_hits;
    left.rule_reuse.directory_cache_hits += right.rule_reuse.directory_cache_hits;
    left.rule_reuse.filesystem_queries += right.rule_reuse.filesystem_queries;
    left.rule_reuse.memory_bytes = left
        .rule_reuse
        .memory_bytes
        .max(right.rule_reuse.memory_bytes);
}

fn capture_drive(
    app: Option<&tauri::AppHandle>,
    root: &Path,
    cancel: &AtomicBool,
    limits: Limits,
    rules: &crate::full_cleanup_rules::Context,
    compiled: Arc<Vec<CompiledScaffold>>,
    report: &mut dyn FnMut(SharedProgress),
) -> Result<(DriveCapture, Vec<PathBuf>), String> {
    let started = SystemTime::now();
    let mut sink = crate::shared_tree::TreeSink::new(compiled);
    let indexed = (root.to_string_lossy().into_owned(), root.to_path_buf());
    let (snapshot, mut preview) = scan_roots_observed(
        std::slice::from_ref(&indexed),
        "inventory",
        cancel,
        limits,
        rules,
        crate::cache_cleaner::browser_running,
        |drive, stats| {
            report(SharedProgress {
                phase: "files",
                root: drive.into(),
                files: stats.scanned_files,
                bytes: stats.scanned_bytes,
                directories: stats.scanned_directories,
                denied: stats.denied_directories,
                protected: stats.protected_directories,
                linked: stats.linked_entries,
            })
        },
        Some(&mut sink),
    );
    let mut snapshot = snapshot.ok_or("检查已取消")?;
    let tree = sink
        .trees
        .remove(root)
        .ok_or("部分磁盘未完整检查，请重新检查")?;
    let mut recommended = preview.recommended.take().unwrap_or_default();
    if let Some(app) = app {
        report(SharedProgress {
            phase: "recommendations",
            root: indexed.0.clone(),
            ..Default::default()
        });
        attach_recommended(
            app,
            &mut snapshot,
            &mut recommended,
            &indexed,
            cancel,
            limits.recommended_memory,
        );
    }
    if cancel.load(Ordering::Acquire) {
        return Err("检查已取消".into());
    }
    // The lease starts when this disk is read. Adding another disk cannot renew it.
    snapshot.created = started;
    Ok((
        DriveCapture {
            snapshot,
            tree,
            stats: preview.stats,
            warnings: preview.warnings,
            recommended,
            overview: preview.overview,
            unclassified_caches: preview.unclassified_caches,
            overview_limited: preview.overview_limited,
        },
        preview.learned_locations,
    ))
}

fn build_inventory(
    app: Option<&tauri::AppHandle>,
    roots: &[PathBuf],
    cancel: &AtomicBool,
    compiled: Arc<Vec<CompiledScaffold>>,
    report: &mut dyn FnMut(SharedProgress),
) -> Result<Vec<DriveCapture>, String> {
    crate::rule_catalog::ensure_ready()?;
    let _lease = reserve_operation()?;
    let drive_count = fixed_drives()?.len().max(roots.len()).max(1);
    // Reserve space per disk, including disks that are not in this request.
    let budget = |limit: usize| limit.min(limit * 2 / drive_count);
    let started = Instant::now();
    let rules = crate::full_cleanup_rules::Context::current();
    let mut locations = Vec::new();
    let mut captures = Vec::with_capacity(roots.len());
    for root in roots {
        let limits = Limits {
            memory: budget(CANDIDATE_MEMORY_LIMIT),
            recommended_memory: budget(RECOMMENDED_MEMORY_LIMIT),
            duration: TTL.saturating_sub(started.elapsed()),
            ..Default::default()
        };
        let (capture, mut learned) =
            capture_drive(app, root, cancel, limits, &rules, compiled.clone(), report)?;
        locations.append(&mut learned);
        captures.push(capture);
    }
    if let Some(app) = app {
        if quick_locations::save(app, &locations, cancel).is_err() {
            for capture in &mut captures {
                capture
                    .warnings
                    .push("已完成检查，但未能保存已知位置；下次可使用全盘检查重新发现。".into());
            }
        }
    }
    Ok(captures)
}

fn project_manual(
    drives: &[(PathBuf, Arc<DriveCapture>)],
    preview: &mut Preview,
) -> Vec<Candidate> {
    let mut kept = Vec::new();
    let mut memory = 0;
    let max = drives
        .iter()
        .map(|(_, drive)| drive.snapshot.candidates.len())
        .max()
        .unwrap_or(0);
    // Let every disk contribute before applying the common per-group limit.
    for index in 0..max {
        for (_, drive) in drives {
            let Some(file) = drive.snapshot.candidates.get(index) else {
                continue;
            };
            let group = preview
                .groups
                .iter_mut()
                .find(|g| g.id == file.category)
                .unwrap();
            let cost = candidate_cost(&file.path, &file.parent);
            if kept.len() >= CANDIDATE_LIMIT
                || group.entries.len() >= PER_GROUP_LIMIT
                || memory + cost > CANDIDATE_MEMORY_LIMIT
            {
                preview.stats.limited = true;
                continue;
            }
            memory += cost;
            let mut file = file.clone();
            group.push(&mut file, kept.len());
            kept.push(file);
        }
    }
    kept
}

fn project_recommended(
    drives: &[(PathBuf, Arc<DriveCapture>)],
    info: &mut RecommendedPreview,
) -> Vec<Candidate> {
    let mut files = drives
        .iter()
        .flat_map(|(_, drive)| drive.snapshot.recommended.as_deref().unwrap_or_default())
        .collect::<Vec<_>>();
    if drives.len() > 1 {
        files.sort_by_key(|file| Reverse(file.stamp.size));
    }
    let mut memory = 0;
    let mut seen = HashSet::new();
    let mut kept = Vec::new();
    for file in files {
        if !seen.insert(file.stamp.identity) {
            continue;
        }
        memory += candidate_cost(&file.path, &file.parent);
        if kept.len() == RECOMMENDED_LIMIT || memory > RECOMMENDED_MEMORY_LIMIT {
            info.limited = true;
            break;
        }
        kept.push(file.clone());
    }
    kept
}

fn projection(
    drives: &[(PathBuf, Arc<DriveCapture>)],
    scan_id: &str,
    reused: bool,
) -> (Snapshot, Preview) {
    let created = drives
        .iter()
        .map(|(_, drive)| drive.snapshot.created)
        .min()
        .unwrap_or_else(SystemTime::now);
    let mut snapshot = Snapshot {
        id: token(),
        created,
        candidates: Vec::new(),
        recommended: None,
    };
    let mut preview = Preview {
        scan_mode: "full",
        learned_locations: Vec::new(),
        plan_id: snapshot.id.clone(),
        scan_id: scan_id.into(),
        created_at: chrono::DateTime::<chrono::Utc>::from(created).to_rfc3339(),
        groups: manual_groups(),
        stats: Stats::default(),
        warnings: Vec::new(),
        recommended: None,
        overview: Vec::new(),
        unclassified_caches: Vec::new(),
        overview_limited: false,
        shared_reused: reused,
    };
    let mut info = RecommendedPreview::default();
    for (_, drive) in drives {
        combine_stats(&mut preview.stats, &drive.stats);
        preview.overview.extend_from_slice(&drive.overview);
        preview
            .unclassified_caches
            .extend_from_slice(&drive.unclassified_caches);
        preview.overview_limited |= drive.overview_limited;
        preview.warnings.extend_from_slice(&drive.warnings);
        info.blocked_apps
            .extend_from_slice(&drive.recommended.blocked_apps);
        info.limited |= drive.recommended.limited;
        if info.warning.is_none() {
            info.warning = drive.recommended.warning.clone();
        }
    }
    preview.overview.sort_by_key(|usage| Reverse(usage.bytes));
    preview.overview.truncate(15);
    preview
        .unclassified_caches
        .sort_by_key(|usage| Reverse(usage.bytes));
    preview.unclassified_caches.truncate(8);
    snapshot.candidates = project_manual(drives, &mut preview);
    if preview.stats.limited {
        preview
            .warnings
            .push("达到本次检查上限，仅列出部分文件；可重新检查。".into());
    }
    preview.warnings.sort();
    preview.warnings.dedup();
    let candidates = project_recommended(drives, &mut info);
    show_recommendations(&mut snapshot, &mut info, candidates);
    preview.recommended = Some(info);
    (snapshot, preview)
}

pub(super) fn run_disk(
    app: &tauri::AppHandle,
    state: &DiskCleanerState,
    roots: &[PathBuf],
    id: &str,
    cancel: Arc<AtomicBool>,
    force: bool,
) -> Result<(Snapshot, Preview, u64), String> {
    let mut partial = if force {
        HashMap::new()
    } else {
        state.1.peek().map_or(HashMap::new(), |view| {
            view.drives
                .into_iter()
                .map(|(root, drive)| (root, drive.stats.clone()))
                .collect()
        })
    };
    let view = ensure(app, state, roots, force, cancel, |p| {
        if p.phase == "files" && roots.iter().any(|r| r == Path::new(&p.root)) {
            partial.insert(
                PathBuf::from(&p.root),
                Stats {
                    scanned_files: p.files,
                    scanned_bytes: p.bytes,
                    scanned_directories: p.directories,
                    denied_directories: p.denied,
                    protected_directories: p.protected,
                    linked_entries: p.linked,
                    ..Default::default()
                },
            );
        }
        let mut stats = Stats::default();
        for root in roots {
            if let Some(s) = partial.get(root) {
                combine_stats(&mut stats, s)
            }
        }
        let mut event = progress(id, &p.root, &stats);
        if p.phase == "recommendations" {
            event.phase = p.phase;
        }
        if let Ok(mut inner) = state.0.lock() {
            if let Some(s) = inner.session.as_mut().filter(|s| s.scan_id == id) {
                s.progress = Some(event.clone())
            }
        }
        let _ = app.emit("disk-cleanup-progress", event);
    })?;
    let (snapshot, preview) = projection(&view.drives, id, view.reused);
    Ok((snapshot, preview, view.epoch))
}

fn ensure(
    app: &tauri::AppHandle,
    state: &DiskCleanerState,
    roots: &[PathBuf],
    force: bool,
    cancel: Arc<AtomicBool>,
    report: impl FnMut(SharedProgress),
) -> Result<ResultView<DriveCapture>, String> {
    let compiled = app.state::<crate::AppState>().scaffolds.clone();
    let mut epoch = state.1.epoch();
    state
        .1
        .ensure(roots, force, cancel, report, |missing, physical, report| {
            let current = state.1.epoch();
            if current != epoch {
                epoch = current;
                let _ = app.emit("shared-scan-invalidated", current);
            }
            build_inventory(Some(app), missing, physical, compiled.clone(), report)
        })
}

pub(crate) struct SharedHome {
    pub node: Arc<Node>,
    pub epoch: u64,
    pub reused: bool,
    pub elapsed_ms: u64,
    pub result_key: String,
}
fn lookup(node: &Arc<Node>, path: &Path) -> Option<Arc<Node>> {
    fn find(node: &Node, path: &Path) -> Option<Node> {
        let relative = crate::rule_catalog::beneath(path, Path::new(&node.path))?;
        if relative.as_os_str().is_empty() {
            return Some(node.clone());
        }
        node.children
            .iter()
            .filter(|c| c.is_dir)
            .find_map(|child| find(child, path))
    }
    let relative = crate::rule_catalog::beneath(path, Path::new(&node.path))?;
    if relative.as_os_str().is_empty() {
        Some(node.clone())
    } else {
        find(node, path).map(Arc::new)
    }
}
pub(crate) fn home_scan(
    app: &tauri::AppHandle,
    state: &DiskCleanerState,
    path: &Path,
    force: bool,
    mut report: impl FnMut(SharedProgress),
) -> Result<Option<SharedHome>, String> {
    let started = Instant::now();
    let result = |drive: &DriveCapture, node, epoch, reused| SharedHome {
        node,
        epoch,
        reused,
        elapsed_ms: started.elapsed().as_millis() as u64,
        result_key: format!("{}:{}", drive.snapshot.id, path.display()),
    };
    if !force {
        if let Some(view) = state.1.peek() {
            for (_, drive) in &view.drives {
                if let Some(node) = lookup(&drive.tree, path) {
                    return Ok(Some(result(drive, node, view.epoch, true)));
                }
            }
        }
    }
    let root = fixed_drives()?.into_iter().find(|d| {
        crate::rule_catalog::beneath(path, Path::new(&d.id))
            .is_some_and(|r| r.as_os_str().is_empty())
    });
    let Some(root) = root else { return Ok(None) };
    let root = PathBuf::from(root.id);
    let mut last_home = SharedProgress {
        root: path.to_string_lossy().into(),
        ..Default::default()
    };
    let view = ensure(
        app,
        state,
        std::slice::from_ref(&root),
        force,
        Arc::new(AtomicBool::new(false)),
        |p| {
            if Path::new(&p.root) == root && p.phase == "files" {
                last_home = p;
            } else if last_home.files == 0 {
                last_home.root = "等待共享检查完成".into();
            }
            report(last_home.clone());
        },
    )?;
    let (_, drive) = view
        .drives
        .first()
        .ok_or("共享目录结果不可用，请重新扫描")?;
    Ok(Some(result(
        drive,
        drive.tree.clone(),
        view.epoch,
        view.reused,
    )))
}
pub(crate) fn epoch(state: &DiskCleanerState) -> u64 {
    state.1.epoch()
}
pub(crate) fn invalidate(app: &tauri::AppHandle) {
    let state = app.state::<DiskCleanerState>();
    state.1.invalidate();
    if let Ok(mut inner) = state.0.lock() {
        inner.snapshot = None;
        inner.snapshot_epoch = None;
        if inner
            .session
            .as_ref()
            .is_some_and(|s| s.status == "completed")
        {
            invalidate_session(&mut inner, "文件列表可能已变化，请重新检查")
        }
    }
    let _ = app.emit("shared-scan-invalidated", state.1.epoch());
}

pub(super) fn audit() -> Result<serde_json::Value, String> {
    crate::rule_catalog::ensure_ready()?;
    let drives = fixed_drives()?;
    let roots = drives
        .iter()
        .map(|d| PathBuf::from(&d.id))
        .collect::<Vec<_>>();
    if roots.is_empty() {
        return Err("没有可扫描的磁盘".into());
    }
    let coordinator = crate::shared_scan::Coordinator::default();
    let started = Instant::now();
    let cancel = Arc::new(AtomicBool::new(false));
    let parsed = crate::EMBEDDED_SCAFFOLDS
        .files()
        .filter_map(|f| f.contents_utf8())
        .filter_map(|s| pinkbin_scaffold::parse_toml(s).ok())
        .collect::<Vec<_>>();
    let compiled = Arc::new(pinkbin_scaffold::compile_all(&parsed));
    let mut last = Instant::now();
    let mut build =
        |missing: &[PathBuf], physical: &AtomicBool, report: &mut dyn FnMut(SharedProgress)| {
            build_inventory(None, missing, physical, compiled.clone(), report)
        };
    let first = coordinator.ensure(
        &roots[..1],
        false,
        cancel.clone(),
        |p| {
            if last.elapsed() >= Duration::from_secs(5) {
                eprintln!("{} files={} bytes={}", p.root, p.files, p.bytes);
                last = Instant::now();
            }
        },
        &mut build,
    )?;
    let first_runs = coordinator.runs();
    let home = coordinator.ensure(&roots[..1], false, cancel.clone(), |_| {}, &mut build)?;
    if coordinator.runs() != first_runs || !home.reused {
        return Err("主页共享复核失败".into());
    }
    let all = coordinator.ensure(
        &roots,
        false,
        cancel.clone(),
        |p| {
            if last.elapsed() >= Duration::from_secs(5) {
                eprintln!("{} files={} bytes={}", p.root, p.files, p.bytes);
                last = Instant::now();
            }
        },
        &mut build,
    )?;
    let completed_runs = coordinator.runs();
    let again = coordinator.ensure(&roots, false, cancel, |_| {}, &mut build)?;
    let (scope, preview) = projection(&again.drives[..1], "audit-scope", again.reused);
    if scope
        .candidates
        .iter()
        .chain(scope.recommended.as_deref().unwrap_or_default())
        .any(|c| !c.path.starts_with(&roots[0]))
    {
        return Err("共享范围复核失败".into());
    }
    let (_, combined) = projection(&all.drives, "audit-full", all.reused);
    Ok(
        serde_json::json!({"mode":"read_only","deleted_files":0,"elapsed_seconds":started.elapsed().as_secs_f64(),"drives":drives,"stats":combined.stats,"recommended":combined.recommended,"overview":combined.overview,"unclassified_caches":combined.unclassified_caches,"overview_limited":combined.overview_limited,"warnings":combined.warnings,
    "sharing":{"first_scope":roots[0],"first_scope_runs":first_runs,"all_scope_runs":completed_runs,"after_reuse_runs":coordinator.runs(),"home_reused":home.reused,"cleanup_reused":again.reused,"scope_filter_files":scope.candidates.len(),"scope_preview_files":preview.stats.scanned_files,"root_trees":all.drives.iter().map(|(p,d)|serde_json::json!({"path":p,"files":d.tree.file_count,"bytes":d.tree.size})).collect::<Vec<_>>(),"first_tree_bytes":first.drives[0].1.tree.size}}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared_scan::Coordinator;

    #[test]
    fn reused_scan_request_id_never_reissues_the_same_cleanup_capability() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        old_file(&root.join("Temp/owned.tmp"));
        let drives = [(root.clone(), Arc::new(fixture_capture(&root)))];
        let (first, _) = projection(&drives, "same-request", true);
        let (second, preview) = projection(&drives, "same-request", true);
        assert_ne!(first.id, second.id);
        assert_eq!(preview.scan_id, "same-request");
        assert_eq!(preview.plan_id, second.id);
        let state = DiskCleanerState::default();
        state.0.lock().unwrap().snapshot = Some(second);
        assert!(take_recommended(&state, &first.id).is_err());
    }
    fn old_file(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"owned fixture").unwrap();
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(
                fs::FileTimes::new()
                    .set_modified(SystemTime::now() - Duration::from_secs(60 * 86400)),
            )
            .unwrap();
    }
    fn fixture_capture(root: &Path) -> DriveCapture {
        let mut rules = crate::full_cleanup_rules::Context::current();
        rules.temp = vec![root.join("Temp")];
        capture_drive(
            None,
            root,
            &AtomicBool::new(false),
            Limits::default(),
            &rules,
            Arc::new(vec![]),
            &mut |_| {},
        )
        .unwrap()
        .0
    }
    fn fixture_drives(roots: &[PathBuf]) -> Vec<DriveCapture> {
        roots.iter().map(|root| fixture_capture(root)).collect()
    }
    #[test]
    fn real_metadata_walk_builds_tree_and_plan_together_and_only_supplements_missing_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = [
            tmp.path().join("C"),
            tmp.path().join("D"),
            tmp.path().join("E"),
        ];
        for root in &paths {
            old_file(&root.join("Temp/owned.tmp"));
            old_file(&root.join("Docs/keep.txt"));
        }
        let c = Coordinator::default();
        let mut traversed = vec![];
        let mut build = |roots: &[PathBuf], _: &AtomicBool, _: &mut dyn FnMut(SharedProgress)| {
            traversed.extend_from_slice(roots);
            Ok(fixture_drives(roots))
        };
        let first = c
            .ensure(
                &paths[..1],
                false,
                Arc::new(AtomicBool::new(false)),
                |_| {},
                &mut build,
            )
            .unwrap();
        assert_eq!(first.drives[0].1.tree.file_count, 2);
        assert_eq!(first.drives[0].1.tree.children.len(), 2);
        let reused = c
            .ensure(
                &paths[..1],
                false,
                Arc::new(AtomicBool::new(false)),
                |_| {},
                &mut build,
            )
            .unwrap();
        assert!(Arc::ptr_eq(
            &first.drives[0].1.tree,
            &reused.drives[0].1.tree
        ));
        let all = c
            .ensure(
                &paths,
                false,
                Arc::new(AtomicBool::new(false)),
                |_| {},
                &mut build,
            )
            .unwrap();
        assert_eq!(all.drives.len(), 3);
        assert_eq!(c.runs(), 2);
        assert_eq!(traversed, paths);
        let (snapshot, preview) = projection(&all.drives[..1], "scope-C", true);
        assert!(snapshot
            .candidates
            .iter()
            .chain(snapshot.recommended.as_deref().unwrap_or_default())
            .all(|p| p.path.starts_with(&paths[0])));
        assert_eq!(preview.stats.scanned_files, 2);
        assert_eq!(preview.recommended.unwrap().file_count, 1);
        assert_eq!(snapshot.candidates.len(), 1);
        assert!(preview
            .groups
            .iter()
            .flat_map(|g| &g.entries)
            .all(|e| !e.default_selected));
    }
    #[test]
    fn reused_candidate_still_rejects_changed_file_and_old_epoch_without_polling() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let file = root.join("Temp/owned.tmp");
        old_file(&file);
        let state = DiskCleanerState::default();
        let view = state
            .1
            .ensure(
                std::slice::from_ref(&root),
                false,
                Arc::new(AtomicBool::new(false)),
                |_| {},
                |r, _, _| Ok(fixture_drives(r)),
            )
            .unwrap();
        let (snapshot, preview) = projection(&view.drives, "scope", view.reused);
        assert_eq!(snapshot.candidates.len(), 1);
        assert!(valid_candidate(&snapshot.candidates[0]));
        fs::write(&file, b"replacement changed size and timestamp").unwrap();
        assert!(!valid_candidate(&snapshot.candidates[0]));
        let id = snapshot.candidates[0].id.clone();
        {
            let mut inner = state.0.lock().unwrap();
            inner.snapshot = Some(snapshot);
            inner.snapshot_epoch = Some(view.epoch);
        }
        state.1.invalidate();
        assert!(take_snapshot(&state, &preview.plan_id, &[id]).is_err());
        assert!(file.exists());
    }
    #[test]
    fn recommended_plan_is_single_use_and_rejected_after_epoch_change() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        old_file(&root.join("Temp/owned.tmp"));
        let state = DiskCleanerState::default();
        let view = state
            .1
            .ensure(
                std::slice::from_ref(&root),
                false,
                Arc::new(AtomicBool::new(false)),
                |_| {},
                |r, _, _| Ok(fixture_drives(r)),
            )
            .unwrap();
        let (snapshot, _) = projection(&view.drives, "single-use", view.reused);
        let first_id = snapshot.id.clone();
        {
            let mut inner = state.0.lock().unwrap();
            inner.snapshot = Some(snapshot);
            inner.snapshot_epoch = Some(view.epoch);
        }
        assert!(take_recommended(&state, &first_id).is_ok());
        assert!(take_recommended(&state, &first_id).is_err());
        let (snapshot, _) = projection(&view.drives, "old-epoch", view.reused);
        let second_id = snapshot.id.clone();
        {
            let mut inner = state.0.lock().unwrap();
            inner.snapshot = Some(snapshot);
            inner.snapshot_epoch = Some(view.epoch);
        }
        state.1.invalidate();
        assert!(take_recommended(&state, &second_id).is_err());
        assert!(state.1.peek().is_none());
    }
    #[test]
    fn supplement_and_projection_keep_original_expiry_time() {
        let tmp = tempfile::tempdir().unwrap();
        let c = tmp.path().join("C");
        let d = tmp.path().join("D");
        old_file(&c.join("Temp/a.tmp"));
        old_file(&d.join("Temp/b.tmp"));
        let mut first = fixture_capture(&c);
        first.snapshot.created = SystemTime::now() - Duration::from_secs(100);
        let created = first.snapshot.created;
        let second = Arc::new(fixture_capture(&d));
        let drives = [(c, Arc::new(first)), (d, second.clone())];
        let (snapshot, preview) = projection(&drives, "same-expiry", true);
        let (only_d, _) = projection(&drives[1..], "newer-drive", true);
        assert_eq!(only_d.created, second.snapshot.created);
        assert!(only_d.created > created);
        assert_eq!(snapshot.created, created);
        assert_eq!(
            preview.created_at,
            chrono::DateTime::<chrono::Utc>::from(created).to_rfc3339()
        );
    }
    #[test]
    fn manual_group_limit_in_full_view_does_not_starve_another_drive() {
        let tmp = tempfile::tempdir().unwrap();
        let c = tmp.path().join("C");
        let d = tmp.path().join("D");
        old_file(&c.join("logs/old.log"));
        old_file(&d.join("logs/keep-reviewing.log"));
        let mut first = fixture_capture(&c);
        let mut files = Vec::new();
        for index in 0..PER_GROUP_LIMIT {
            let mut file = first.snapshot.candidates[0].clone();
            file.path = c.join(format!("logs/{index}.log"));
            files.push(file);
        }
        first.snapshot.candidates = files;
        let second = fixture_capture(&d);
        let drives = [(c, Arc::new(first)), (d.clone(), Arc::new(second))];
        let (all, _) = projection(&drives, "all", false);
        assert_eq!(all.candidates.len(), PER_GROUP_LIMIT);
        assert_eq!(
            all.candidates
                .iter()
                .filter(|file| file.path.starts_with(&d))
                .count(),
            1
        );
        let (only_d, _) = projection(&drives[1..], "only-d", true);
        assert_eq!(only_d.candidates.len(), 1);
        assert!(only_d.candidates[0].path.starts_with(&d));
    }
    #[test]
    fn system_space_tree_does_not_grant_deletion_rights_and_recycle_is_not_in_tree() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        old_file(&root.join("$RECYCLE.BIN/owned.tmp"));
        old_file(&root.join("Docs/keep.txt"));
        let data = fixture_capture(&root);
        let tree = &data.tree;
        assert_eq!(tree.file_count, 1);
        assert_eq!(data.stats.scanned_files, 2);
        assert!(data
            .snapshot
            .candidates
            .iter()
            .all(|c| !c.path.to_string_lossy().contains("$RECYCLE.BIN")));
    }
}
