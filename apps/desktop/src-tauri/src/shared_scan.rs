//! One physical discovery at a time; consumers share recent immutable inventories.
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    time::{Duration, Instant},
};
const TTL: Duration = Duration::from_secs(15 * 60);
pub(crate) trait Inventory: Send + Sync {
    fn fresh(&self) -> bool;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, thread};
    struct Data(AtomicBool);
    impl Inventory for Data {
        fn fresh(&self) -> bool {
            self.0.load(Ordering::Acquire)
        }
    }
    fn roots(s: &[&str]) -> Vec<PathBuf> {
        s.iter().map(PathBuf::from).collect()
    }
    fn data(paths: &[PathBuf]) -> Vec<Data> {
        paths.iter().map(|_| Data(AtomicBool::new(true))).collect()
    }
    fn cancel() -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(false))
    }
    fn wait_for(mut predicate: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !predicate() {
            assert!(Instant::now() < deadline, "timed out");
            thread::sleep(Duration::from_millis(1));
        }
    }
    #[test]
    fn completed_scope_reuses_and_superset_builds_only_missing_roots() {
        let c = Coordinator::default();
        let all = roots(&["C", "D", "E"]);
        let first = c
            .ensure(&all[..1], false, cancel(), |_| {}, |r, _, _| Ok(data(r)))
            .unwrap();
        let home = c
            .ensure(
                &all[..1],
                false,
                cancel(),
                |_| {},
                |_, _, _| panic!("unexpected traversal"),
            )
            .unwrap();
        assert!(home.reused);
        assert!(Arc::ptr_eq(&first.drives[0].1, &home.drives[0].1));
        let next = c
            .ensure(
                &all,
                false,
                cancel(),
                |_| {},
                |r, _, _| {
                    assert_eq!(r, &all[1..]);
                    Ok(data(r))
                },
            )
            .unwrap();
        assert_eq!(
            next.drives.iter().map(|(root, _)| root).collect::<Vec<_>>(),
            all.iter().collect::<Vec<_>>()
        );
        assert_eq!(c.runs(), 2);
    }
    #[test]
    fn simultaneous_consumers_and_force_join_one_physical_job() {
        let c = Coordinator::default();
        let paths = roots(&["C"]);
        let (tx, rx) = mpsc::channel();
        let (release, go) = mpsc::channel();
        let go = Mutex::new(go);
        thread::scope(|scope| {
            let owner = scope.spawn(|| {
                c.ensure(
                    &paths,
                    false,
                    cancel(),
                    |_| {},
                    |r, _, report| {
                        report(SharedProgress::default());
                        tx.send(()).unwrap();
                        go.lock().unwrap().recv().unwrap();
                        Ok(data(r))
                    },
                )
                .unwrap()
            });
            rx.recv().unwrap();
            let waiter = scope.spawn(|| {
                c.ensure(
                    &paths,
                    true,
                    cancel(),
                    |_| {},
                    |_, _, _| panic!("duplicate traversal"),
                )
                .unwrap()
            });
            wait_for(|| c.inner.lock().unwrap().watchers.len() == 2);
            release.send(()).unwrap();
            let a = owner.join().unwrap();
            let b = waiter.join().unwrap();
            assert!(Arc::ptr_eq(&a.drives[0].1, &b.drives[0].1));
            assert_eq!(c.runs(), 1);
        });
    }
    #[test]
    fn explicit_refresh_and_invalidation_remove_old_authority() {
        let c = Coordinator::default();
        let paths = roots(&["C"]);
        let first = c
            .ensure(&paths, false, cancel(), |_| {}, |r, _, _| Ok(data(r)))
            .unwrap();
        let second = c
            .ensure(&paths, true, cancel(), |_| {}, |r, _, _| Ok(data(r)))
            .unwrap();
        assert!(second.epoch > first.epoch);
        assert!(!Arc::ptr_eq(&first.drives[0].1, &second.drives[0].1));
        c.invalidate();
        assert!(c.peek().is_none());
        assert!(c.epoch() > second.epoch);
    }
    #[test]
    fn expiry_during_supplement_keeps_the_new_drive() {
        let c = Coordinator::default();
        let paths = roots(&["C", "D"]);
        let first = c
            .ensure(&paths[..1], false, cancel(), |_| {}, |r, _, _| Ok(data(r)))
            .unwrap();
        let mut traced = Vec::new();
        let all = c
            .ensure(
                &paths,
                false,
                cancel(),
                |_| {},
                |r, _, _| {
                    traced.extend_from_slice(r);
                    if r == &paths[1..] {
                        first.drives[0].1 .0.store(false, Ordering::Release);
                    }
                    Ok(data(r))
                },
            )
            .unwrap();
        assert_eq!(traced, roots(&["D", "C"]));
        assert!(!Arc::ptr_eq(&first.drives[0].1, &all.drives[0].1));
        let d = c
            .ensure(
                &paths[1..],
                false,
                cancel(),
                |_| {},
                |_, _, _| panic!("D should be fresh"),
            )
            .unwrap();
        assert!(Arc::ptr_eq(&all.drives[1].1, &d.drives[0].1));
        assert_eq!(c.runs(), 3);
    }
    #[test]
    fn cancel_one_consumer_keeps_job_needed_by_another() {
        let c = Coordinator::default();
        let paths = roots(&["C"]);
        let owner_cancel = cancel();
        let (tx, rx) = mpsc::channel();
        let (release, go) = mpsc::channel();
        let go = Mutex::new(go);
        thread::scope(|scope| {
            let owner = scope.spawn(|| {
                c.ensure(
                    &paths,
                    false,
                    owner_cancel.clone(),
                    |_| {},
                    |r, physical, report| {
                        tx.send(()).unwrap();
                        go.lock().unwrap().recv().unwrap();
                        report(SharedProgress::default());
                        assert!(!physical.load(Ordering::Acquire));
                        Ok(data(r))
                    },
                )
            });
            rx.recv().unwrap();
            let other = scope.spawn(|| {
                c.ensure(
                    &paths,
                    false,
                    cancel(),
                    |_| {},
                    |_, _, _| panic!("duplicate traversal"),
                )
            });
            wait_for(|| c.inner.lock().unwrap().watchers.len() == 2);
            owner_cancel.store(true, Ordering::Release);
            c.cancel_changed();
            release.send(()).unwrap();
            assert!(owner.join().unwrap().is_err());
            assert!(other.join().unwrap().is_ok());
            assert_eq!(c.runs(), 1);
        });
    }
    #[test]
    fn last_cancel_and_invalidation_during_build_discard_result() {
        for invalidate in [false, true] {
            let c = Coordinator::default();
            let paths = roots(&["C"]);
            let token = cancel();
            let result = c.ensure(
                &paths,
                false,
                token.clone(),
                |_| {},
                |r, physical, report| {
                    if invalidate {
                        c.invalidate();
                    } else {
                        token.store(true, Ordering::Release);
                    }
                    if invalidate {
                        report(SharedProgress::default());
                        assert!(physical.load(Ordering::Acquire));
                    }
                    Ok(data(r))
                },
            );
            assert!(result.is_err());
            assert!(c.peek().is_none());
        }
    }
    #[test]
    fn panic_releases_active_slot_and_allows_retry() {
        let c = Coordinator::<Data>::default();
        let paths = roots(&["C"]);
        assert!(c
            .ensure(
                &paths,
                false,
                cancel(),
                |_| {},
                |_, _, _| panic!("fixture failure")
            )
            .is_err());
        assert!(c.inner.lock().unwrap().active.is_none());
        assert!(c
            .ensure(&paths, false, cancel(), |_| {}, |r, _, _| Ok(data(r)))
            .is_ok());
    }
}
#[derive(Clone, Default)]
pub(crate) struct SharedProgress {
    pub phase: &'static str,
    pub root: String,
    pub files: u64,
    pub bytes: u64,
    pub directories: u64,
    pub denied: u64,
    pub protected: u64,
    pub linked: u64,
}
struct Watcher {
    roots: Vec<PathBuf>,
    cancel: Arc<AtomicBool>,
}
struct Active {
    epoch: u64,
    roots: Vec<PathBuf>,
    cancel: Arc<AtomicBool>,
}
struct Inner<T> {
    ready: HashMap<PathBuf, Arc<T>>,
    active: Option<Active>,
    watchers: HashMap<u64, Watcher>,
    next: u64,
    epoch: u64,
    progress: SharedProgress,
    physical_runs: u64,
}
impl<T> Default for Inner<T> {
    fn default() -> Self {
        Self {
            ready: HashMap::new(),
            active: None,
            watchers: HashMap::new(),
            next: 0,
            epoch: 0,
            progress: SharedProgress::default(),
            physical_runs: 0,
        }
    }
}
pub(crate) struct Coordinator<T> {
    inner: Mutex<Inner<T>>,
    changed: Condvar,
}
impl<T> Default for Coordinator<T> {
    fn default() -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            changed: Condvar::new(),
        }
    }
}
pub(crate) struct ResultView<T> {
    pub drives: Vec<(PathBuf, Arc<T>)>,
    pub epoch: u64,
    pub reused: bool,
}
struct WatchGuard<'a, T> {
    coordinator: &'a Coordinator<T>,
    id: u64,
}
impl<T> Drop for WatchGuard<'_, T> {
    fn drop(&mut self) {
        if let Ok(mut s) = self.coordinator.inner.lock() {
            s.watchers.remove(&self.id);
            reconcile(&mut s);
            self.coordinator.changed.notify_all();
        }
    }
}
fn reconcile<T>(s: &mut Inner<T>) {
    if let Some(active) = &s.active {
        let interested = s.watchers.values().any(|w| {
            !w.cancel.load(Ordering::Acquire) && w.roots.iter().any(|r| active.roots.contains(r))
        });
        if !interested {
            active.cancel.store(true, Ordering::Release)
        }
    }
}
impl<T: Inventory> Coordinator<T> {
    pub fn peek(&self) -> Option<ResultView<T>> {
        let mut s = self.inner.lock().ok()?;
        s.ready.retain(|_, capture| capture.fresh());
        (!s.ready.is_empty()).then(|| ResultView {
            drives: s
                .ready
                .iter()
                .map(|(root, data)| (root.clone(), data.clone()))
                .collect(),
            epoch: s.epoch,
            reused: true,
        })
    }
    pub fn epoch(&self) -> u64 {
        self.inner.lock().map_or(u64::MAX, |s| s.epoch)
    }
    pub fn invalidate(&self) {
        if let Ok(mut s) = self.inner.lock() {
            s.epoch += 1;
            s.ready.clear();
            if let Some(a) = &s.active {
                a.cancel.store(true, Ordering::Release)
            }
            self.changed.notify_all();
        }
    }
    pub fn cancel_changed(&self) {
        if let Ok(mut s) = self.inner.lock() {
            reconcile(&mut s);
            self.changed.notify_all();
        }
    }
    pub fn runs(&self) -> u64 {
        self.inner.lock().map_or(0, |s| s.physical_runs)
    }
    pub fn ensure(
        &self,
        roots: &[PathBuf],
        force: bool,
        cancel: Arc<AtomicBool>,
        mut on_progress: impl FnMut(SharedProgress),
        mut build: impl FnMut(
            &[PathBuf],
            &AtomicBool,
            &mut dyn FnMut(SharedProgress),
        ) -> Result<Vec<T>, String>,
    ) -> Result<ResultView<T>, String> {
        let mut s = self.inner.lock().map_err(|e| e.to_string())?;
        let force = force
            && !s
                .active
                .as_ref()
                .is_some_and(|a| roots.iter().all(|r| a.roots.contains(r)));
        s.next += 1;
        let id = s.next;
        s.watchers.insert(
            id,
            Watcher {
                roots: roots.into(),
                cancel: cancel.clone(),
            },
        );
        drop(s);
        let _watch = WatchGuard {
            coordinator: self,
            id,
        };
        let started = Instant::now();
        let mut force = force;
        let mut built = HashSet::new();
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err("检查已取消".into());
            }
            if started.elapsed() > TTL + TTL {
                return Err("等待共享检查超时，请重试".into());
            }
            let mut s = self.inner.lock().map_err(|e| e.to_string())?;
            s.ready.retain(|_, capture| capture.fresh());
            if !force && roots.iter().all(|root| s.ready.contains_key(root)) {
                return Ok(ResultView {
                    drives: roots
                        .iter()
                        .map(|root| (root.clone(), s.ready[root].clone()))
                        .collect(),
                    epoch: s.epoch,
                    reused: roots.iter().any(|root| !built.contains(root)),
                });
            }
            if s.active
                .as_ref()
                .is_some_and(|a| roots.iter().all(|r| a.roots.contains(r)))
            {
                force = false;
            }
            if s.active.is_some() {
                let p = s.progress.clone();
                let (guard, _) = self
                    .changed
                    .wait_timeout(s, Duration::from_millis(250))
                    .map_err(|e| e.to_string())?;
                drop(guard);
                on_progress(p);
                continue;
            }
            if force {
                s.epoch += 1;
                for root in roots {
                    s.ready.remove(root);
                }
                force = false;
            }
            let missing = roots
                .iter()
                .filter(|root| !s.ready.contains_key(*root))
                .cloned()
                .collect::<Vec<_>>();
            let epoch = s.epoch;
            let physical_cancel = Arc::new(AtomicBool::new(false));
            s.physical_runs += 1;
            s.active = Some(Active {
                epoch,
                roots: missing.clone(),
                cancel: physical_cancel.clone(),
            });
            s.progress = SharedProgress::default();
            drop(s);
            let mut report = |p: SharedProgress| {
                if let Ok(mut s) = self.inner.lock() {
                    s.progress = p.clone();
                    reconcile(&mut s);
                    self.changed.notify_all();
                }
                if !cancel.load(Ordering::Acquire) {
                    on_progress(p)
                }
            };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                build(&missing, &physical_cancel, &mut report)
            }))
            .unwrap_or_else(|_| Err("共享检查任务异常，请重试".into()));
            let mut s = self.inner.lock().map_err(|e| e.to_string())?;
            reconcile(&mut s);
            let still_current =
                s.epoch == epoch && s.active.as_ref().is_some_and(|a| a.epoch == epoch);
            s.active = None;
            let result = match result {
                Ok(values)
                    if still_current
                        && !physical_cancel.load(Ordering::Acquire)
                        && values.len() == missing.len()
                        && values.iter().all(Inventory::fresh) =>
                {
                    built.extend(missing.iter().cloned());
                    s.ready
                        .extend(missing.into_iter().zip(values.into_iter().map(Arc::new)));
                    Ok(())
                }
                Ok(_) => Err("检查已取消、结果已过期或文件发生变化，请重新检查".into()),
                Err(e) => Err(e),
            };
            self.changed.notify_all();
            drop(s);
            result?;
        }
    }
}
