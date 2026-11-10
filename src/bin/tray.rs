//! System tray icon (StatusNotifierItem) to switch GPU modes via `envycontrol`.
//! Switching needs root, so it goes through `pkexec`.

use ksni::blocking::TrayMethods;
use ksni::menu::{RadioGroup, RadioItem, StandardItem};
use ksni::{MenuItem, Tray};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const MODES: [(&str, &str); 3] = [
    ("integrated", "Integrated (iGPU only)"),
    ("hybrid", "Hybrid (on demand)"),
    ("nvidia", "Nvidia (dGPU only)"),
];

/// Prefer the `envycontrol` sitting next to this binary, otherwise rely on PATH.
fn envycontrol_bin() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("envycontrol")))
        .filter(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "envycontrol".into())
}

fn query_mode() -> Option<String> {
    let out = Command::new(envycontrol_bin()).arg("-q").output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn notify(summary: &str, body: &str) {
    let _ = notify_rust::Notification::new()
        .appname("EnvyControl")
        .summary(summary)
        .body(body)
        .icon("video-display")
        .show();
}

struct EnvyTray {
    /// Current mode as reported by `envycontrol -q`.
    mode: Option<String>,
    /// Mode being applied right now, if any.
    switching: Option<String>,
    /// Set after a successful switch: the new mode is active only after a reboot.
    pending: Option<String>,
    refresh: Arc<Mutex<bool>>,
}

impl EnvyTray {
    fn switch(&mut self, target: &'static str) {
        if self.switching.is_some() {
            return;
        }
        self.switching = Some(target.to_string());
        *self.refresh.lock().unwrap() = true;
        thread::spawn(move || {
            let ok = Command::new("pkexec")
                .args([&envycontrol_bin(), "-s", target])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if ok {
                notify(
                    "EnvyControl",
                    &format!("Switched to {target} mode. Reboot to apply the change."),
                );
            } else {
                notify("EnvyControl", &format!("Failed to switch to {target} mode."));
            }
            SWITCH_RESULT.lock().unwrap().replace((target, ok));
        });
    }
}

static SWITCH_RESULT: Mutex<Option<(&'static str, bool)>> = Mutex::new(None);

impl Tray for EnvyTray {
    fn id(&self) -> String {
        "envycontrol".into()
    }

    fn icon_name(&self) -> String {
        "video-display".into()
    }

    fn title(&self) -> String {
        match (&self.switching, &self.mode) {
            (Some(t), _) => format!("EnvyControl: switching to {t}..."),
            (None, Some(m)) => format!("EnvyControl: {m} mode"),
            _ => "EnvyControl".into(),
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let selected = MODES
            .iter()
            .position(|(m, _)| Some(*m) == self.mode.as_deref())
            .unwrap_or(0);
        let busy = self.switching.is_some();

        let mut items: Vec<MenuItem<Self>> = vec![StandardItem {
            label: match (&self.switching, &self.pending) {
                (Some(t), _) => format!("Switching to {t}..."),
                (None, Some(p)) => format!("Reboot needed to use {p} mode"),
                _ => "Graphics mode".into(),
            },
            enabled: false,
            ..Default::default()
        }
        .into()];
        items.push(MenuItem::Separator);
        items.push(
            RadioGroup {
                selected,
                select: Box::new(|this: &mut Self, idx| this.switch(MODES[idx].0)),
                options: MODES
                    .iter()
                    .map(|(_, label)| RadioItem {
                        label: (*label).into(),
                        enabled: !busy,
                        ..Default::default()
                    })
                    .collect(),
            }
            .into(),
        );
        items.push(MenuItem::Separator);
        items.push(
            StandardItem {
                label: "Quit".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|_| std::process::exit(0)),
                ..Default::default()
            }
            .into(),
        );
        items
    }
}

fn main() {
    let tray = EnvyTray {
        mode: query_mode(),
        switching: None,
        pending: None,
        refresh: Arc::new(Mutex::new(false)),
    };
    let refresh = tray.refresh.clone();
    let handle = match tray.spawn() {
        Ok(h) => h,
        Err(e) => {
            eprintln!("ERROR: could not create the tray icon: {e}");
            std::process::exit(1);
        }
    };

    loop {
        thread::sleep(Duration::from_millis(500));
        let result = SWITCH_RESULT.lock().unwrap().take();
        let force = std::mem::take(&mut *refresh.lock().unwrap());
        if result.is_none() && !force {
            continue;
        }
        let mode = query_mode();
        if handle
            .update(|t| {
                t.mode = mode;
                if let Some((target, ok)) = result {
                    t.switching = None;
                    // files change right away, but the GPU state only after reboot
                    t.pending = ok.then(|| target.to_string());
                }
            })
            .is_none()
        {
            break; // tray service stopped
        }
    }
}
