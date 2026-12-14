//! Only fixed switches to the current executable. No shell, inherited pipes or arbitrary paths.
use crate::{
    mcp_access::Access,
    mcp_jobs::{Job, Outcome},
};
use rmcp::schemars;
use serde::Deserialize;
use serde_json::json;
use std::{
    process::{Child, Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Window {
    source: Option<String>,
    /// dark, light or auto
    theme: Option<String>,
    /// settings, ai, chat, about, mcp, firmware or the simulated progress view
    view: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Capture {
    folder: String,
    window: Option<Window>,
    /// UI test only. Save test frames locally.
    #[serde(default)]
    pictures: bool,
    /// UI test only. Exercise export with the supplied media.
    #[serde(default)]
    save: bool,
}

pub fn capture(a: &Access, j: &Job, p: Capture, test: bool) -> Outcome {
    let window = p.window.unwrap_or(Window {
        source: None,
        theme: None,
        view: None,
    });
    if !test && (p.pictures || p.save) {
        return Err("pictures and save require ui_test.".into());
    }
    if test && (window.view.is_some() || (p.save && window.source.is_none())) {
        return Err("UI test needs a normal window and a source for export.".into());
    }
    launch(a, window, Some((j, p.folder, test, p.pictures, p.save)))
}

pub fn launch(a: &Access, w: Window, task: Option<(&Job, String, bool, bool, bool)>) -> Outcome {
    if !a.ui {
        return Err("Launching a window requires --allow-ui.".into());
    }
    let mut cmd = Command::new(std::env::current_exe().map_err(|_| "Cannot locate MKVCraft.")?);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(theme) = w.theme {
        if !matches!(theme.as_str(), "light" | "dark" | "auto") {
            return Err("Invalid theme.".into());
        }
        cmd.arg("--theme").arg(theme);
    }
    if let Some(view) = w.view {
        if !matches!(
            view.as_str(),
            "settings" | "about" | "firmware" | "progress" | "mcp" | "ai" | "chat"
        ) {
            return Err("Invalid view.".into());
        }
        cmd.arg("--view").arg(view);
    }
    if let Some(name) = w.source {
        cmd.arg("--open").arg(a.media(&name)?);
    }
    let Some((job, folder, test, pictures, save)) = task else {
        static DESKTOP: Mutex<Option<Child>> = Mutex::new(None);
        let mut child = DESKTOP.lock().unwrap();
        if let Some(last) = child.as_mut() {
            if last
                .try_wait()
                .map_err(|_| "Cannot check desktop status.")?
                .is_none()
            {
                return Err("A desktop window is already open in this session.".into());
            }
        }
        *child = Some(cmd.spawn().map_err(|_| "Could not launch MKVCraft.")?);
        return Ok(json!({"launched":true}));
    };
    let dir = a.create(&folder)?;
    let file = if test {
        "walkthrough.txt"
    } else {
        "screenshot.png"
    };
    cmd.arg(if test { "--ui-test" } else { "--screenshot" })
        .arg(dir.join(file));
    if pictures {
        cmd.arg("--ui-test-pictures").arg(dir.join("pictures"));
    }
    if save {
        cmd.arg("--ui-test-save").arg(dir.join("export"));
    }
    let mut child = cmd
        .spawn()
        .map_err(|_| "Could not start desktop diagnostic.")?;
    let start = Instant::now();
    loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|_| "Cannot check desktop diagnostic.")?
        {
            if !status.success() || !dir.join(file).is_file() {
                return Err("Desktop diagnostic failed. Check the graphics session.".into());
            }
            return Ok(json!({"folder":folder,"file":file}));
        }
        if job.stopped() || start.elapsed() > Duration::from_secs(if test { 600 } else { 90 }) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Desktop diagnostic stopped or timed out. Check for partial files.".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
