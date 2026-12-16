//! At most one operation touches media at a time. Keep only the last job.
use crate::{bd, mcp_access::Access, rip, settings::Settings, source};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
};
use tokio::sync::Semaphore;

pub type Outcome = Result<Value, String>;
pub struct Work {
    pub access: Access,
    gate: Arc<Semaphore>,
    last: Mutex<Option<Arc<Job>>>,
}
pub struct Job {
    id: u64,
    pub cancel: AtomicBool,
    pub video: crate::optimizer::Job,
    report: Mutex<Value>,
}
impl Job {
    pub fn stopped(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    pub fn progress(&self, fraction: f32) {
        let mut report = self.report.lock().unwrap();
        report["percent"] = json!((fraction.clamp(0., 1.) * 100.) as u32);
    }
}

impl Work {
    pub fn new(access: Access) -> Self {
        Self {
            access,
            gate: Arc::new(Semaphore::new(1)),
            last: Mutex::new(None),
        }
    }
    pub async fn short(
        self: &Arc<Self>,
        f: impl FnOnce(&Access) -> Outcome + Send + 'static,
    ) -> Outcome {
        let permit = self
            .gate
            .clone()
            .try_acquire_owned()
            .map_err(|_| "Busy. Wait for the active operation.")?;
        let work = self.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            f(&work.access)
        })
        .await
        .map_err(|_| "Operation interrupted.")?
    }
    pub fn start(
        self: &Arc<Self>,
        kind: &'static str,
        f: impl FnOnce(&Access, &Job) -> Outcome + Send + 'static,
    ) -> Outcome {
        let permit = self
            .gate
            .clone()
            .try_acquire_owned()
            .map_err(|_| "Busy. Check job_status before starting another operation.")?;
        let mut last = self.last.lock().unwrap();
        let id = last.as_ref().map_or(1, |j| j.id + 1);
        let report = json!({"job_id":id,"operation":kind,"state":"running","percent":0});
        let job = Arc::new(Job {
            id,
            cancel: AtomicBool::new(false),
            video: Default::default(),
            report: Mutex::new(report.clone()),
        });
        *last = Some(job.clone());
        let work = self.clone();
        tokio::task::spawn_blocking(move || {
            let outcome =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&work.access, &job)))
                    .unwrap_or_else(|_| Err("Worker interrupted.".into()));
            let mut r = job.report.lock().unwrap();
            match outcome {
                Ok(data) => {
                    r["state"] = json!("completed");
                    r["percent"] = json!(100);
                    r["result"] = data;
                }
                Err(message) => {
                    r["state"] = json!(if job.stopped() { "cancelled" } else { "failed" });
                    r["error"] = if job.stopped() {
                        json!("Cancelled.")
                    } else {
                        json!(message)
                    };
                }
            }
            drop(permit);
        });
        Ok(report)
    }
    pub fn status(&self, id: Option<u64>, stop: bool) -> Outcome {
        let last = self.last.lock().unwrap();
        let Some(job) = last.as_ref() else {
            return if id.is_none() {
                Ok(json!({"state":"idle"}))
            } else {
                Err("No such job.".into())
            };
        };
        if id.is_some_and(|id| id != job.id) {
            return Err("Unknown or expired job ID.".into());
        }
        let mut r = job.report.lock().unwrap();
        if stop && r["state"] == "running" {
            job.cancel.store(true, Ordering::Relaxed);
            job.video.cancel();
            r["state"] = json!("stopping");
        }
        if r["operation"] == "video_optimizer" {
            let (stage, f) = job.video.progress.lock().unwrap().clone();
            if r["state"] == "running" {
                r["stage"] = json!(stage);
                r["stage_percent"] = json!((100. * f) as u32);
            } else {
                r.as_object_mut().unwrap().remove("stage");
                r.as_object_mut().unwrap().remove("stage_percent");
            }
            let mut checks = job.video.checks.lock().unwrap().clone();
            if r["result"]["scope"] == "sample" {
                checks.remove("layout");
                checks.remove("artwork");
                if r["result"]["subtitle_tracks_with_packets"] == 0 {
                    checks.remove("subtitle");
                }
            }
            r["checks"] = json!(checks);
        }
        Ok(r.clone())
    }
}

pub fn open(a: &Access, name: &str, settings: &Settings) -> Result<bd::Disc, String> {
    let path = a.media(name)?;
    let input = if !name.starts_with("drive:") && path.is_dir() {
        // A folder grant does not grant optical drive discovery.
        let label = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        source::Source::Disc(Arc::new(crate::vfs::OsFs::new(&path, label)))
    } else {
        source::open_path_logged(&path, &mut |_| {})
            .map_err(|_| "Cannot open media. Check its format and access permissions.")?
    };
    source::scan(input, &settings.scan_options(), &mut |_| {})
        .map_err(|_| "Scan failed. Check the source or try opening it in MKVCraft.".into())
}

pub fn scan(a: &Access, name: &str, check: bool, offset: usize) -> Outcome {
    let disc = open(a, name, &Settings::load())?;
    if check {
        if disc.protection.locked {
            return Err("Disc is locked.".into());
        }
        source::check_samples(&disc, &mut |_| {})
            .map_err(|_| "Disc sample check failed. Use a readable disc, folder or image.")?;
    }
    let plan = crate::episodes::Plan::detect(&disc.label, &disc.titles);
    let mut episodes = vec![None; disc.titles.len()];
    if let Some(p) = &plan {
        for (n, &i) in p.order.iter().enumerate() {
            episodes[i] = Some(p.code(n))
        }
    }
    let titles:Vec<_>=disc.titles.iter().enumerate().skip(offset).take(20).map(|(i,t)|{
        let tracks:Vec<_>=t.tracks.iter().take(128).map(|tr|json!({
            "pid":tr.pid,"label":rip::track_label(tr),"language":tr.lang,"selected":tr.selected,
            "supported":tr.codec.can_save()
        })).collect();
        json!({"index":t.index,"file":t.file_name,"episode":episodes[i],"menu_episode":t.menu_episode,"duration":bd::format_duration(t.duration),
               "selected":t.selected,"bytes":t.size,"chapters":t.chapters.len(),"parts":t.items.len(),
               "track_count":t.tracks.len(),"tracks":tracks})
    }).collect();
    Ok(
        json!({"kind":disc.kind.text(),"menu_titles":disc.menu_titles,"label":disc.label.chars().take(256).collect::<String>(),
        "protection":disc.protection.text(),"locked":disc.protection.locked,"sample_checked":check,
        "main_title_index":bd::main_title(&disc.titles).filter(|_|plan.is_none()).map(|i|disc.titles[i].index),
        "title_count":disc.titles.len(),"offset":offset,"titles":titles,"skipped_count":disc.skipped.len()}),
    )
}

pub fn export(
    a: &Access,
    job: &Job,
    name: &str,
    folder: &str,
    selection: Option<&super::mcp::Selection>,
) -> Outcome {
    let settings = Settings::load();
    let mut disc = open(a, name, &settings)?;
    if job.stopped() {
        return Err("Stopped before export.".into());
    }
    if disc.protection.locked {
        return Err("Source is locked. Check the local disc key settings.".into());
    }
    if let Some(sel) = selection {
        if let Some(index) = sel.title {
            if !disc.titles.iter().any(|t| t.index == index) {
                return Err("Unknown title index. Run scan first.".into());
            }
            for t in &mut disc.titles {
                t.selected = t.index == index;
            }
        }
        if !disc.titles.iter().any(|t| t.selected) {
            return Err("No selected titles.".into());
        }
        for t in disc.titles.iter_mut().filter(|t| t.selected) {
            if let Some(pids) = &sel.track_pids {
                if sel.title.is_none()
                    || sel.all_tracks
                    || pids.is_empty()
                    || pids.len() > 128
                    || pids.iter().any(|pid| {
                        !t.tracks
                            .iter()
                            .any(|tr| tr.pid == *pid && tr.codec.can_save())
                    })
                {
                    return Err(
                        "Specify one title and 1–128 supported track PIDs without all_tracks."
                            .into(),
                    );
                }
                for tr in &mut t.tracks {
                    tr.selected = pids.contains(&tr.pid);
                }
            } else if sel.all_tracks {
                for tr in &mut t.tracks {
                    tr.selected = tr.codec.can_save();
                }
            }
        }
    } else if matches!(disc.kind, bd::DiscKind::Files) {
        return Err("Use save for loose video files.".into());
    }
    let dir = a.create(folder)?;
    let (send, recv) = mpsc::channel();
    let result = RefCell::new(None);
    // Both writers wake after every send. Drain immediately, never retain a full disc log.
    let wake = || {
        for event in recv.try_iter() {
            match event {
                rip::Event::Progress { total, .. } => job.progress(total),
                rip::Event::Finished {
                    saved,
                    failed,
                    cancelled,
                } => *result.borrow_mut() = Some((saved, failed, cancelled)),
                rip::Event::Log(_) => {}
            }
        }
    };
    let writer = if selection.is_some() {
        rip::save_titles
    } else {
        rip::backup_disc
    };
    writer(
        &disc,
        &dir,
        &settings.rip_options(),
        &job.cancel,
        &send,
        &wake,
    );
    let (saved, failed, cancelled) = result.into_inner().ok_or("No completion report.")?;
    if cancelled || failed > 0 || saved == 0 {
        return Err(format!(
            "{saved} saved, {failed} failed. Check the destination for partial results."
        ));
    }
    Ok(json!({"folder":folder,"saved":saved,"failed":failed}))
}
