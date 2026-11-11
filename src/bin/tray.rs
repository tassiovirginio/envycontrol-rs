//! System tray icon (StatusNotifierItem) to switch GPU modes via `envycontrol`.
//! Switching needs root, so it goes through `pkexec`.

use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{RadioGroup, RadioItem, StandardItem};
use ksni::{MenuItem, Tray};
use std::process::Command;
use std::sync::OnceLock;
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

/// What `envycontrol --status` reports: "configured" is what the files say (next boot),
/// "active" is what is running now, "gpu" is the dGPU runtime power state.
#[derive(Default, Debug, PartialEq)]
struct Status {
    configured: Option<String>,
    active: Option<String>,
    gpu: Option<String>,
}

fn query_status() -> Status {
    match Command::new(envycontrol_bin()).arg("--status").output() {
        Ok(out) if out.status.success() => parse_status(&String::from_utf8_lossy(&out.stdout)),
        _ => Status::default(),
    }
}

fn parse_status(text: &str) -> Status {
    let field = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key))
            .map(|v| v.trim().to_string())
    };
    Status { configured: field("configured:"), active: field("active:"), gpu: field("gpu:") }
}

fn notify(summary: &str, body: &str) {
    let _ = notify_rust::Notification::new()
        .appname("EnvyControl")
        .summary(summary)
        .body(body)
        .icon("video-display")
        .show();
}

/// Draws a GPU-card-like glyph: colored rounded square with a white chip outline.
fn draw_icon(size: i32, (r, g, b): (u8, u8, u8)) -> ksni::Icon {
    let n = size as f32;
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            // rounded square mask
            let (m, rad) = (n * 0.06, n * 0.2);
            let cx = fx.clamp(m + rad, n - m - rad);
            let cy = fy.clamp(m + rad, n - m - rad);
            let inside = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt() <= rad;
            if !inside {
                data.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            // chip: ring between 0.28n and 0.72n, with a solid core
            let d = (fx - n / 2.0).abs().max((fy - n / 2.0).abs());
            let ring = d <= n * 0.24 && d >= n * 0.17;
            let core = d <= n * 0.09;
            let pin = d <= n * 0.33 && d > n * 0.24 && ((fx as i32 / 5) + (fy as i32 / 5)) % 2 == 0
                && (fx - n / 2.0).abs().min((fy - n / 2.0).abs()) < n * 0.17;
            if ring || core || pin {
                data.extend_from_slice(&[255, 255, 255, 255]);
            } else {
                data.extend_from_slice(&[255, r, g, b]); // ARGB32, network order
            }
        }
    }
    ksni::Icon { width: size, height: size, data }
}

struct EnvyTray {
    /// Mode configured on disk, as reported by `envycontrol --status`.
    mode: Option<String>,
    /// Mode the running system is really in.
    active: Option<String>,
    /// dGPU runtime power state: absent, suspended, active...
    gpu: Option<String>,
    /// Mode being applied right now, if any.
    switching: Option<String>,
}

/// Lets the switching thread push the new state to the tray; set once in `main`.
static HANDLE: OnceLock<Handle<EnvyTray>> = OnceLock::new();

impl EnvyTray {
    fn from_status(s: Status) -> Self {
        EnvyTray { mode: s.configured, active: s.active, gpu: s.gpu, switching: None }
    }

    fn apply(&mut self, s: Status) {
        self.mode = s.configured;
        self.active = s.active;
        self.gpu = s.gpu;
    }

    fn switch(&mut self, target: &'static str) {
        if self.switching.is_some() {
            return;
        }
        self.switching = Some(target.to_string());
        thread::spawn(move || {
            if let Some(h) = HANDLE.get() {
                h.update(|_| ()); // redraw now: "Switching to ..."
            }
            let ok = Command::new("pkexec")
                .args([&envycontrol_bin(), "-s", target, "--live"])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if ok {
                let body = match query_status().active.as_deref() {
                    Some(a) if a == target && target == "nvidia" => {
                        format!("{target} mode is active. Restart your session to render on the Nvidia GPU.")
                    }
                    Some(a) if a == target => format!("Switched to {target} mode."),
                    _ => format!("Switched to {target} mode. Reboot to apply the change."),
                };
                notify("EnvyControl", &body);
            } else {
                notify("EnvyControl", &format!("Failed to switch to {target} mode."));
            }
            let status = query_status();
            if let Some(h) = HANDLE.get() {
                h.update(|t| {
                    t.apply(status);
                    t.switching = None;
                });
            }
        });
    }
}

impl Tray for EnvyTray {
    fn id(&self) -> String {
        "envycontrol".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        // embedded icon: hosts that cannot resolve theme icons still show it
        let color = match self.mode.as_deref() {
            Some("integrated") => (0x3d, 0x8b, 0xfd), // blue
            Some("nvidia") => (0x76, 0xb9, 0x00),     // nvidia green
            Some("hybrid") => (0xf5, 0xa6, 0x23),     // orange
            _ => (0x88, 0x88, 0x88),
        };
        vec![draw_icon(64, color)]
    }

    fn title(&self) -> String {
        let gpu = self.gpu.as_deref().map(|g| format!(", GPU {g}")).unwrap_or_default();
        match (&self.switching, &self.mode) {
            (Some(t), _) => format!("EnvyControl: switching to {t}..."),
            (None, Some(m)) => format!("EnvyControl: {m} mode{gpu}"),
            _ => "EnvyControl".into(),
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let selected = MODES
            .iter()
            .position(|(m, _)| Some(*m) == self.mode.as_deref())
            .unwrap_or(0);
        let busy = self.switching.is_some();

        let gpu = self.gpu.as_deref().map(|g| format!(" · GPU {g}")).unwrap_or_default();
        let mut items: Vec<MenuItem<Self>> = vec![StandardItem {
            label: match (&self.switching, &self.mode, &self.active) {
                (Some(t), _, _) => format!("Switching to {t}..."),
                (None, Some(m), Some(a)) if m != a => format!("Active: {a} (reboot to use {m}){gpu}"),
                (None, _, Some(a)) => format!("Active: {a}{gpu}"),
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
                label: "Refresh status".into(),
                icon_name: "view-refresh".into(),
                // the tray does not poll: re-read the state on demand
                activate: Box::new(|this: &mut Self| this.apply(query_status())),
                ..Default::default()
            }
            .into(),
        );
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
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("envycontrol-tray {} ({})", env!("CARGO_PKG_VERSION"), env!("ENVY_GIT"));
        return;
    }
    let tray = EnvyTray { switching: None, ..EnvyTray::from_status(query_status()) };
    let handle = match tray.spawn() {
        Ok(h) => h,
        Err(e) => {
            eprintln!("ERROR: could not create the tray icon: {e}");
            std::process::exit(1);
        }
    };
    let _ = HANDLE.set(handle.clone());
    // all state changes are pushed by the switching thread; this only notices a dead service
    while !handle.is_closed() {
        thread::park_timeout(Duration::from_secs(30));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_status_lines() {
        let s = parse_status("configured: hybrid\nactive: integrated\ngpu: suspended\n");
        assert_eq!(s.configured.as_deref(), Some("hybrid"));
        assert_eq!(s.active.as_deref(), Some("integrated"));
        assert_eq!(s.gpu.as_deref(), Some("suspended"));
    }

    #[test]
    fn missing_fields_are_none() {
        assert_eq!(parse_status(""), Status::default());
        let s = parse_status("configured: nvidia\n");
        assert_eq!((s.configured.as_deref(), s.active, s.gpu), (Some("nvidia"), None, None));
    }

    #[test]
    fn older_envycontrol_without_gpu_line_still_parses() {
        let s = parse_status("configured: hybrid\nactive: hybrid\n");
        assert_eq!(s.gpu, None);
        assert_eq!(s.active.as_deref(), Some("hybrid"));
    }
}
