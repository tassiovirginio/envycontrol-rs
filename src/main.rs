//! EnvyControl for the Lenovo IdeaPad Gaming 3 15IMH05 (Intel iGPU + Nvidia TU117M).
//! Arch Linux + mkinitcpio + Wayland (niri). Nothing here is generic on purpose.

mod consts;

use clap::{CommandFactory, Parser, ValueEnum};
use consts::*;
use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::thread::sleep;
use std::time::Duration;

const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (", env!("ENVY_GIT"), ")");

// ---------- logging ----------

static VERBOSE: AtomicBool = AtomicBool::new(false);

fn verbose() -> bool {
    VERBOSE.load(Ordering::Relaxed)
}

macro_rules! info {
    ($($arg:tt)*) => { if verbose() { eprintln!("INFO: {}", format!($($arg)*)); } };
}
macro_rules! warn {
    ($($arg:tt)*) => { eprintln!("WARNING: {}", format!($($arg)*)) };
}
macro_rules! error {
    ($($arg:tt)*) => { eprintln!("ERROR: {}", format!($($arg)*)) };
}

// ---------- CLI ----------

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Mode {
    /// dGPU removed from the PCI bus, everything on the Intel iGPU
    Integrated,
    /// Intel renders, Nvidia available for offload with runtime power management
    Hybrid,
    /// Nvidia is the compositor render device (needs the niri line printed after switching)
    Nvidia,
}

impl Mode {
    fn as_str(self) -> &'static str {
        match self {
            Mode::Integrated => "integrated",
            Mode::Hybrid => "hybrid",
            Mode::Nvidia => "nvidia",
        }
    }
}

#[derive(Parser)]
#[command(name = "envycontrol", version = VERSION, disable_version_flag = true)]
struct Args {
    /// Output the current version
    #[arg(short = 'v', long = "version", action = clap::ArgAction::Version)]
    _version: Option<bool>,

    /// Query the configured graphics mode
    #[arg(short, long)]
    query: bool,

    /// Print the configured mode, the active mode and the dGPU power state
    #[arg(long)]
    status: bool,

    /// Diagnose the setup: mode, render node ownership, driver options, RTD3, niri config
    #[arg(long)]
    check: bool,

    /// Run a command on the Nvidia GPU (PRIME render offload, like `prime-run`).
    /// Needs hybrid mode; no root. Everything after --run is the command:
    /// envycontrol --run glxgears -info
    #[arg(long, value_name = "COMMAND", num_args = 1.., trailing_var_arg = true, allow_hyphen_values = true)]
    run: Option<Vec<String>>,

    /// Switch the graphics mode
    #[arg(short, long, value_name = "MODE", value_enum)]
    switch: Option<Mode>,

    /// After switching, apply the change without rebooting when possible
    /// (PCI rescan / remove of the dGPU). Falls back to "reboot needed".
    #[arg(long)]
    live: bool,

    /// PCI-Express Runtime D3 level for hybrid/nvidia mode: 0 (off), 1, 2 (fine-grained,
    /// supported by this Turing GPU), 3
    #[arg(long, value_name = "VALUE", default_value_t = 2,
          value_parser = clap::value_parser!(u8).range(0..=3))]
    rtd3: u8,

    /// Revert changes made by EnvyControl
    #[arg(long)]
    reset: bool,

    /// Run even if this is not an IdeaPad Gaming 3 15IMH05
    #[arg(long)]
    any_machine: bool,

    /// Enable verbose mode
    #[arg(long)]
    verbose: bool,
}

// ---------- helpers ----------

fn die(msg: &str) -> ! {
    error!("{}", msg);
    process::exit(1);
}

fn assert_root() {
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } != 0 {
        die("This operation requires root privileges");
    }
}

fn assert_machine(any: bool) {
    let product = fs::read_to_string(DMI_PRODUCT_PATH).unwrap_or_default();
    let product = product.trim();
    if product != DMI_PRODUCT && !any {
        die(&format!(
            "This build targets the Lenovo {DMI_PRODUCT} (IdeaPad Gaming 3 15IMH05), found '{product}'. \
             Use --any-machine to override."
        ));
    }
}

static LOCK: OnceLock<fs::File> = OnceLock::new();

/// Only one mutating envycontrol at a time (tray + terminal, double clicks...).
fn acquire_lock() {
    let f = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(LOCK_PATH)
        .unwrap_or_else(|e| die(&format!("Cannot open lock file {LOCK_PATH}: {e}")));
    // SAFETY: the fd is valid for the lifetime of `f`.
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        die("Another envycontrol operation is already in progress");
    }
    let _ = LOCK.set(f); // keeps the lock until the process exits
}

/// Run a command, silencing its output unless verbose. Returns true on exit status 0.
fn run(cmd: &[&str]) -> bool {
    let mut c = Command::new(cmd[0]);
    c.args(&cmd[1..]);
    if !verbose() {
        c.stdout(Stdio::null()).stderr(Stdio::null());
    }
    c.status().map(|s| s.success()).unwrap_or(false)
}

fn which(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
        .unwrap_or(false)
}

fn exists(p: &str) -> bool {
    Path::new(p).exists()
}

fn systemctl_persistenced(args: &[&str], done: &str) {
    let mut cmd = vec!["systemctl"];
    cmd.extend_from_slice(args);
    cmd.push("nvidia-persistenced.service");
    if run(&cmd) {
        println!("Successfully {done} nvidia-persistenced.service");
    } else {
        error!("An error ocurred while trying to {} nvidia-persistenced.service", args.join(" "));
    }
}

// ---------- state ----------

/// All PCI functions of the dGPU that are currently on the bus.
fn dgpu_functions() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(PCI_DEVICES)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(DGPU_SLOT))
        .map(|e| e.path())
        .filter(|p| fs::read_to_string(p.join("vendor")).is_ok_and(|s| s.trim() == VENDOR_NVIDIA))
        .collect();
    v.sort();
    v
}

fn render_rule_targets_nvidia() -> bool {
    fs::read_to_string(RENDER_RULE_PATH).is_ok_and(|c| c.contains(NVIDIA_RENDER_MARK))
}

/// Runtime PM state of the dGPU: "absent" (removed from the bus), "suspended", "active", ...
/// Reading `runtime_status` does not wake the GPU.
fn gpu_power() -> String {
    match dgpu_functions().first() {
        None => "absent".into(),
        Some(p) => fs::read_to_string(p.join("power/runtime_status"))
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "unknown".into()),
    }
}

/// Mode described by the files on disk (what the next boot will use).
fn configured_mode() -> Mode {
    if exists(BLACKLIST_PATH) && exists(UDEV_INTEGRATED_PATH) {
        Mode::Integrated
    } else if render_rule_targets_nvidia() {
        Mode::Nvidia
    } else {
        Mode::Hybrid
    }
}

/// Mode the running system is really in: is the dGPU on the bus, and which GPU
/// does /dev/dri/envy-render point to right now.
fn active_mode() -> Mode {
    if dgpu_functions().is_empty() {
        return Mode::Integrated;
    }
    let vendor = fs::canonicalize(RENDER_NODE)
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_owned()))
        .and_then(|n| fs::read_to_string(Path::new("/sys/class/drm").join(n).join("device/vendor")).ok());
    if vendor.is_some_and(|v| v.trim() == VENDOR_NVIDIA) {
        Mode::Nvidia
    } else {
        Mode::Hybrid
    }
}

// ---------- transactional file changes ----------

const OWNED_MARK: &str = "Automatically generated by EnvyControl";

/// Every file EnvyControl may create or remove.
fn managed_paths() -> Vec<String> {
    let mut v: Vec<String> = [
        BLACKLIST_PATH,
        UDEV_INTEGRATED_PATH,
        UDEV_PM_PATH,
        RENDER_RULE_PATH,
        MODESET_PATH,
        // legacy files
        "/etc/X11/xorg.conf.d/90-nvidia.conf",
        "/lib/udev/rules.d/50-remove-nvidia.rules",
        "/lib/udev/rules.d/80-nvidia-pm.rules",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    // Xorg/LightDM files from older versions: only if we generated them
    for p in [
        "/etc/X11/xorg.conf",
        "/etc/X11/xorg.conf.d/10-nvidia.conf",
        "/etc/lightdm/nvidia.sh",
        "/etc/lightdm/lightdm.conf.d/20-nvidia.conf",
    ] {
        if fs::read_to_string(p).is_ok_and(|c| c.contains(OWNED_MARK)) {
            v.push(p.to_string());
        }
    }
    v
}

/// Previous contents of the managed files, used to roll back a failed switch.
struct Snapshot(Vec<(String, Option<Vec<u8>>)>);

impl Snapshot {
    fn take(paths: &[String]) -> Self {
        Snapshot(paths.iter().map(|p| (p.clone(), fs::read(p).ok())).collect())
    }

    fn restore(&self) {
        for (path, old) in &self.0 {
            let res = match old {
                Some(data) => write_atomic(path, data),
                None => match fs::remove_file(path) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                    _ => Ok(()),
                },
            };
            if let Err(e) = res {
                error!("Rollback of '{path}' failed: {e}");
            }
        }
    }
}

fn write_atomic(path: &str, content: &[u8]) -> io::Result<()> {
    let tmp = format!("{path}.envycontrol-tmp");
    let res = (|| {
        if let Some(parent) = Path::new(path).parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&tmp, content)?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644))?;
        fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

fn apply_files(desired: &[(&str, String)], managed: &[String]) -> io::Result<()> {
    for (path, content) in desired {
        write_atomic(path, content.as_bytes())
            .map_err(|e| io::Error::new(e.kind(), format!("{path}: {e}")))?;
        info!("Created file {path}");
        if verbose() {
            println!("{content}");
        }
    }
    for path in managed {
        if desired.iter().any(|(p, _)| p == path) {
            continue;
        }
        match fs::remove_file(path) {
            Ok(()) => info!("Removed file {path}"),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(io::Error::new(e.kind(), format!("{path}: {e}"))),
        }
    }
    Ok(())
}

/// Only the modprobe.d files end up in the initramfs (hook `modconf`); udev rules in
/// /etc/udev/rules.d do not (hook `udev` ships a fixed list). So the render-node rule
/// can change without a rebuild, and a rebuild is needed exactly when one of these differs.
const INITRAMFS_INPUTS: [&str; 2] = [BLACKLIST_PATH, MODESET_PATH];

fn initramfs_changed(old: &[(String, Option<Vec<u8>>)], desired: &[(&str, String)]) -> bool {
    INITRAMFS_INPUTS.iter().any(|path| {
        let before = old.iter().find(|(p, _)| p == path).and_then(|(_, c)| c.as_deref());
        let after = desired.iter().find(|(p, _)| p == path).map(|(_, c)| c.as_bytes());
        before != after
    })
}

/// Replace the managed file set with `desired` and rebuild the initramfs when needed.
/// On any failure the previous files are restored and the initramfs rebuilt again.
fn commit_config(desired: &[(&str, String)]) {
    let managed = managed_paths();
    let snapshot = Snapshot::take(&managed);
    if let Err(e) = apply_files(desired, &managed) {
        error!("Failed to apply configuration: {e}");
        snapshot.restore();
        die("Configuration rolled back; nothing was changed");
    }
    if !initramfs_changed(&snapshot.0, desired) {
        println!("The initramfs does not depend on this change, skipping the rebuild");
    } else if !rebuild_initramfs() {
        error!("An error ocurred while rebuilding the initramfs");
        snapshot.restore();
        warn!("Configuration rolled back, rebuilding the initramfs with the previous files");
        rebuild_initramfs();
        die("Configuration rolled back");
    }
}

fn rebuild_initramfs() -> bool {
    let mut cmd = vec!["mkinitcpio", "-P"];
    if which("systemd-inhibit") {
        cmd = [
            &["systemd-inhibit", "--who=envycontrol", "--why", "Rebuilding initramfs", "--"][..],
            &cmd,
        ]
        .concat();
    }
    println!("Rebuilding the initramfs...");
    let ok = run(&cmd);
    if ok {
        println!("Successfully rebuilt the initramfs!");
    }
    ok
}

// ---------- modes ----------

fn desired_files(mode: Mode, rtd3: u8) -> Vec<(&'static str, String)> {
    // render node symlink for niri; unless Nvidia renders, also hide its card from niri
    let render = |vendor: &str| {
        let mut rule = RENDER_RULE.replacen("{}", vendor, 1);
        if vendor != PCI_NVIDIA {
            rule.push_str(IGNORE_RULE);
        }
        (RENDER_RULE_PATH, rule)
    };
    match mode {
        Mode::Integrated => vec![
            // the compositor must keep rendering on the Intel GPU
            render(PCI_INTEL),
            // blacklist nouveau/nova/nvidia and power off the dGPU with udev
            (BLACKLIST_PATH, BLACKLIST_CONTENT.to_string()),
            (UDEV_INTEGRATED_PATH, UDEV_INTEGRATED.to_string()),
        ],
        Mode::Hybrid | Mode::Nvidia => {
            let mut modeset = MODESET_RTD3.replacen("{}", &rtd3.to_string(), 1);
            if rtd3 > 0 {
                modeset.push_str(GSP_OFF); // RTD3 needs the GSP firmware off on this GPU
            }
            let mut v = vec![(MODESET_PATH, modeset)];
            if rtd3 > 0 {
                v.push((UDEV_PM_PATH, UDEV_PM_CONTENT.to_string()));
            }
            v.push(render(if mode == Mode::Nvidia { PCI_NVIDIA } else { PCI_INTEL }));
            v
        }
    }
}

/// Processes that have an /dev/nvidia* device open. Removing the GPU while any exists
/// blocks forever in the kernel (the driver waits for the usage count to drop).
fn nvidia_users() -> Vec<(u32, String)> {
    let mut v = Vec::new();
    for e in fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        let uses = fs::read_dir(e.path().join("fd")).into_iter().flatten().flatten().any(|fd| {
            fs::read_link(fd.path()).is_ok_and(|t| t.to_string_lossy().starts_with("/dev/nvidia"))
        });
        if uses {
            let comm = fs::read_to_string(e.path().join("comm")).unwrap_or_default();
            v.push((pid, comm.trim().to_string()));
        }
    }
    v
}

// unload order: dependents first
const NVIDIA_MODULES: [&str; 5] = ["nvidia_drm", "nvidia_uvm", "nvidia_modeset", "nvidia", "i2c_nvidia_gpu"];

/// Best effort: make the running system match `target` without a reboot.
fn live_apply(target: Mode) {
    println!("Applying the change without rebooting...");
    run(&["udevadm", "control", "--reload"]);
    match target {
        Mode::Integrated => {
            let users = nvidia_users();
            if !users.is_empty() {
                let list: Vec<String> = users.iter().map(|(p, c)| format!("{c} ({p})")).collect();
                warn!("The Nvidia GPU is in use by: {}", list.join(", "));
                warn!("Not removing it now; that would hang. Close them or reboot.");
                return;
            }
            // `modprobe -r` is useless here: the integrated config has `alias nvidia off`,
            // so it resolves to a module that does not exist and exits 0 doing nothing.
            // rmmod takes the exact module name.
            for m in NVIDIA_MODULES {
                if exists(&format!("/sys/module/{m}")) && !run(&["rmmod", m]) {
                    warn!("Could not unload {m}, cannot power off the GPU now");
                    return;
                }
            }
            // functions in reverse order: audio before the GPU itself
            for dev in dgpu_functions().iter().rev() {
                if let Err(e) = fs::write(dev.join("remove"), "1") {
                    error!("Could not remove {}: {e}", dev.display());
                    return;
                }
                info!("Removed {} from the PCI bus", dev.display());
            }
        }
        Mode::Hybrid | Mode::Nvidia => {
            if dgpu_functions().is_empty() {
                // the root port is in D3cold: wake it (this powers the slot back on)
                // before scanning, otherwise config reads return 0xffff
                let bridge = Path::new(DGPU_BRIDGE);
                if let Err(e) = fs::write(bridge.join("power/control"), "on") {
                    warn!("Could not wake the PCIe bridge: {e}");
                }
                for _ in 0..30 {
                    let st = fs::read_to_string(bridge.join("power/runtime_status")).unwrap_or_default();
                    if st.trim() == "active" {
                        break;
                    }
                    sleep(Duration::from_millis(100));
                }
                sleep(Duration::from_millis(500)); // let the slot power rails settle
                let rescan = if bridge.join("rescan").exists() {
                    bridge.join("rescan")
                } else {
                    PathBuf::from(PCI_RESCAN)
                };
                if let Err(e) = fs::write(&rescan, "1") {
                    error!("PCI rescan failed: {e}");
                    return;
                }
                for _ in 0..50 {
                    if !dgpu_functions().is_empty() {
                        break;
                    }
                    sleep(Duration::from_millis(100));
                }
                if dgpu_functions().is_empty() {
                    // fall back to a full-bus rescan before giving up
                    let _ = fs::write(PCI_RESCAN, "1");
                    sleep(Duration::from_secs(1));
                }
                if dgpu_functions().is_empty() {
                    error!("The Nvidia GPU did not show up after a PCI rescan");
                    // let the bridge sleep again
                    let _ = fs::write(bridge.join("power/control"), "auto");
                    return;
                }
                run(&["udevadm", "settle"]);
            }
            run(&["modprobe", "nvidia_drm"]);
            // runtime PM (RTD3) is in charge of the bridge again
            let _ = fs::write(Path::new(DGPU_BRIDGE).join("power/control"), "auto");
            systemctl_persistenced(&["start"], "started");
            // re-evaluate /dev/dri/envy-render for the existing DRM devices
            run(&["udevadm", "trigger", "--subsystem-match=drm", "--action=change"]);
            run(&["udevadm", "settle"]);
        }
    }
}

fn switch_mode(mode: Mode, args: &Args) {
    println!("Switching to {} mode", mode.as_str());
    if mode != Mode::Integrated {
        println!("PCI-Express Runtime D3 (RTD3) Power Management: {}", args.rtd3);
    }
    commit_config(&desired_files(mode, args.rtd3));
    // the service only changes once the files are safely in place
    match mode {
        Mode::Integrated => systemctl_persistenced(&["disable", "--now"], "disabled and stopped"),
        _ => systemctl_persistenced(&["enable"], "enabled"),
    }
    println!("Configuration written");

    if args.live {
        live_apply(mode);
        if active_mode() == mode {
            println!("Mode {} is active now", mode.as_str());
            if mode == Mode::Nvidia {
                println!("Restart your niri session so it renders on the Nvidia GPU");
            }
        } else {
            println!("Could not apply it live: reboot your computer for changes to take effect!");
        }
    } else {
        println!("Please reboot your computer for changes to take effect!");
    }
    println!("niri: make sure ~/.config/niri/config.kdl has in its debug {{ }} block:");
    println!("      render-drm-device \"{RENDER_NODE}\"");
    println!("      ignore-drm-device \"{IGNORE_NODE}\"");
}

// ---------- run on the Nvidia GPU ----------

/// PRIME render offload environment, the same variables Arch's `prime-run` sets:
/// OpenGL (GLX) and Vulkan are sent to the Nvidia GPU while the compositor stays on Intel.
const OFFLOAD_ENV: [(&str, &str); 3] = [
    ("__NV_PRIME_RENDER_OFFLOAD", "1"),
    ("__GLX_VENDOR_LIBRARY_NAME", "nvidia"),
    ("__VK_LAYER_NV_optimus", "NVIDIA_only"),
];

/// Replaces this process with `cmd` running on the Nvidia GPU. Never returns.
fn run_on_nvidia(cmd: &[String]) -> ! {
    use std::os::unix::process::CommandExt;
    let Some((prog, rest)) = cmd.split_first() else {
        die("--run needs a command, for example: envycontrol --run glxgears");
    };
    match active_mode() {
        Mode::Integrated => die(
            "The Nvidia GPU is off (integrated mode). Switch to hybrid first: sudo envycontrol -s hybrid --live",
        ),
        Mode::Nvidia => info!("nvidia mode: the compositor already renders on the Nvidia GPU"),
        Mode::Hybrid => info!("hybrid mode: offloading '{prog}' to the Nvidia GPU"),
    }
    let mut c = Command::new(prog);
    c.args(rest);
    for (k, v) in OFFLOAD_ENV {
        c.env(k, v);
    }
    let err = c.exec(); // only returns on failure
    die(&format!("Could not run '{prog}': {err}"));
}

// ---------- diagnostics ----------

#[derive(Clone, Copy)]
enum Level {
    Pass,
    Info,
    Warn,
    Fail,
}

struct Report {
    failed: bool,
}

impl Report {
    fn line(&mut self, level: Level, msg: impl AsRef<str>) {
        let tag = match level {
            Level::Pass => "[ ok ]",
            Level::Info => "[info]",
            Level::Warn => "[warn]",
            Level::Fail => {
                self.failed = true;
                "[FAIL]"
            }
        };
        println!("{tag} {}", msg.as_ref());
    }
}

fn nvidia_params() -> Option<std::collections::HashMap<String, String>> {
    let text = fs::read_to_string("/proc/driver/nvidia/params").ok()?;
    Some(
        text.lines()
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
            .collect(),
    )
}

/// `NVreg_DynamicPowerManagement=0x0N` from the generated nvidia.conf.
fn conf_dpm(conf: &str) -> Option<u8> {
    let key = "NVreg_DynamicPowerManagement=0x0";
    let i = conf.find(key)?;
    conf[i + key.len()..].chars().next()?.to_digit(10).map(|d| d as u8)
}

fn conf_gsp_off(conf: &str) -> bool {
    conf.contains("NVreg_EnableGpuFirmware=0")
}

fn vendor_name(vendor: &str) -> &str {
    match vendor.trim() {
        VENDOR_INTEL => "Intel",
        VENDOR_NVIDIA => "Nvidia",
        other => other,
    }
}

/// Render nodes whose udev symlinks include /dev/dri/envy-render (must be exactly one).
fn render_owners() -> Vec<String> {
    let mut v = Vec::new();
    for e in fs::read_dir("/dev/dri").into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.starts_with("renderD") {
            continue;
        }
        let out = Command::new("udevadm").args(["info", "-q", "symlink", "-n"]).arg(e.path()).output();
        if out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().any(|s| s == "dri/envy-render")) {
            v.push(name);
        }
    }
    v.sort();
    v
}

fn node_vendor(node: &str) -> String {
    fs::read_to_string(Path::new("/sys/class/drm").join(node).join("device/vendor"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// Read-only health check. Returns false if something is broken.
fn check() -> bool {
    use Level::*;
    let mut r = Report { failed: false };
    let configured = configured_mode();
    let active = active_mode();
    let present = !dgpu_functions().is_empty();

    r.line(Info, format!("envycontrol {VERSION}"));

    let product = fs::read_to_string(DMI_PRODUCT_PATH).unwrap_or_default();
    if product.trim() == DMI_PRODUCT {
        r.line(Pass, format!("machine: Lenovo {DMI_PRODUCT} (IdeaPad Gaming 3 15IMH05)"));
    } else {
        r.line(Warn, format!("machine: '{}' is not the {DMI_PRODUCT} this build targets", product.trim()));
    }

    if configured == active {
        r.line(Pass, format!("mode: {} (configured and active)", configured.as_str()));
    } else {
        r.line(
            Warn,
            format!(
                "mode: configured {} but active {}: reboot, or for a render-device change log out of niri",
                configured.as_str(),
                active.as_str()
            ),
        );
    }

    // /dev/dri/envy-render: exactly one owner, and the right GPU for the mode
    let want = if configured == Mode::Nvidia { VENDOR_NVIDIA } else { VENDOR_INTEL };
    let owners = render_owners();
    match owners.as_slice() {
        [] => r.line(
            Fail,
            "envy-render: no render node claims it (run: udevadm trigger --subsystem-match=drm --action=change)",
        ),
        [node] => {
            let v = node_vendor(node);
            if v == want {
                r.line(Pass, format!("envy-render -> {node} ({}), as the {} mode wants", vendor_name(&v), configured.as_str()));
            } else {
                r.line(
                    Fail,
                    format!(
                        "envy-render -> {node} ({}) but {} mode wants {}",
                        vendor_name(&v),
                        configured.as_str(),
                        vendor_name(want)
                    ),
                );
            }
        }
        many => r.line(Fail, format!("envy-render is claimed by {} nodes ({}): the udev rule matches too much", many.len(), many.join(", "))),
    }

    // envy-ignore: present while the dGPU is on the bus and not rendering
    let ignore = exists(IGNORE_NODE);
    match (configured == Mode::Nvidia, ignore, present) {
        (true, true, _) => r.line(Fail, "envy-ignore exists in nvidia mode: niri would ignore the GPU it renders on"),
        (true, false, _) => r.line(Pass, "envy-ignore absent, as in nvidia mode"),
        (false, true, _) => r.line(Pass, "envy-ignore present: niri is told not to open the Nvidia card"),
        (false, false, true) => r.line(Fail, "envy-ignore missing although the Nvidia GPU is present: niri will open it"),
        (false, false, false) => r.line(Info, "envy-ignore absent: Nvidia GPU is off the bus"),
    }

    // driver options vs what is configured
    if configured != Mode::Integrated {
        let conf = fs::read_to_string(MODESET_PATH).unwrap_or_default();
        match nvidia_params() {
            None => r.line(Info, "nvidia module not loaded"),
            Some(p) => {
                let loaded_gsp_off = p.get("EnableGpuFirmware").map(|v| v == "0").unwrap_or(false);
                if conf_gsp_off(&conf) == loaded_gsp_off {
                    r.line(Pass, format!("driver: GSP firmware {} as configured", if loaded_gsp_off { "off" } else { "on" }));
                } else {
                    r.line(
                        Fail,
                        format!(
                            "driver: nvidia.conf wants GSP {} but the loaded module has EnableGpuFirmware={} (stale install or modules not reloaded: reboot)",
                            if conf_gsp_off(&conf) { "off" } else { "on" },
                            p.get("EnableGpuFirmware").map(String::as_str).unwrap_or("?")
                        ),
                    );
                }
                let loaded_dpm = p.get("DynamicPowerManagement").and_then(|v| v.parse::<u8>().ok());
                if conf_dpm(&conf) == loaded_dpm {
                    r.line(Pass, format!("driver: DynamicPowerManagement={} as configured", loaded_dpm.map(|d| d.to_string()).unwrap_or_default()));
                } else {
                    r.line(
                        Fail,
                        format!("driver: DynamicPowerManagement is {:?} but nvidia.conf says {:?}", loaded_dpm, conf_dpm(&conf)),
                    );
                }
            }
        }
    }

    // runtime D3 and the actual power state (the point of hybrid mode)
    if configured == Mode::Hybrid && present {
        let status = fs::read_dir("/proc/driver/nvidia/gpus")
            .into_iter()
            .flatten()
            .flatten()
            .find_map(|d| fs::read_to_string(d.path().join("power")).ok())
            .and_then(|t| t.lines().find(|l| l.starts_with("Runtime D3 status:")).map(|l| l.trim_start_matches("Runtime D3 status:").trim().to_string()));
        match status.as_deref() {
            Some(s) if s.starts_with("Enabled") => r.line(Pass, format!("runtime D3: {s}")),
            Some(s) => r.line(Fail, format!("runtime D3: {s} (the GPU will not suspend)")),
            None => r.line(Info, "runtime D3: no /proc/driver/nvidia entry"),
        }
        let power = gpu_power();
        let users = nvidia_users();
        if power == "suspended" {
            r.line(Pass, "dGPU power: suspended (D3cold)");
        } else if users.is_empty() {
            r.line(Warn, format!("dGPU power: {power} with nobody using it (it suspends a few seconds after the last use)"));
        } else {
            let list: Vec<String> = users.iter().map(|(p, c)| format!("{c} ({p})")).collect();
            r.line(Warn, format!("dGPU power: {power}, in use by {}", list.join(", ")));
        }
    } else if configured == Mode::Nvidia {
        r.line(Info, "dGPU power: always active in nvidia mode");
    } else if configured == Mode::Integrated {
        r.line(if present { Warn } else { Pass }, format!("dGPU: {}", if present { "still on the bus (reboot or --live pending)" } else { "off the bus" }));
    }

    // niri must point at the stable symlinks
    let home = std::env::var("HOME").unwrap_or_default();
    let cfg = Path::new(&home).join(".config/niri/config.kdl");
    match fs::read_to_string(&cfg) {
        Err(_) => r.line(Info, format!("niri: {} not readable, skipped", cfg.display())),
        Ok(text) => {
            let has = |needle: String| text.lines().any(|l| l.trim() == needle);
            let render = has(format!("render-drm-device \"{RENDER_NODE}\""));
            let ignore = has(format!("ignore-drm-device \"{IGNORE_NODE}\""));
            if render && ignore {
                r.line(Pass, "niri config: render-drm-device and ignore-drm-device set");
            } else {
                r.line(
                    Warn,
                    format!(
                        "niri config: missing {}{}in the debug {{ }} block of {}",
                        if render { "" } else { "render-drm-device " },
                        if ignore { "" } else { "ignore-drm-device " },
                        cfg.display()
                    ),
                );
            }
        }
    }

    if r.failed {
        println!("Result: problems found");
    } else {
        println!("Result: everything looks right");
    }
    !r.failed
}

// ---------- main ----------

fn main() {
    if std::env::args_os().len() == 1 {
        let _ = Args::command().print_help();
        process::exit(1);
    }
    let args = Args::parse();
    VERBOSE.store(args.verbose, Ordering::Relaxed);

    if args.query {
        println!("{}", configured_mode().as_str());
        return;
    }
    if args.status {
        println!("configured: {}", configured_mode().as_str());
        println!("active: {}", active_mode().as_str());
        println!("gpu: {}", gpu_power());
        return;
    }
    if args.check {
        process::exit(if check() { 0 } else { 1 });
    }
    if let Some(cmd) = &args.run {
        run_on_nvidia(cmd);
    }

    if let Some(mode) = args.switch {
        assert_root();
        assert_machine(args.any_machine);
        acquire_lock();
        switch_mode(mode, &args);
    } else if args.reset {
        assert_root();
        acquire_lock();
        commit_config(&[]);
        println!("Operation completed successfully");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn content<'a>(files: &'a [(&str, String)], path: &str) -> Option<&'a str> {
        files.iter().find(|(p, _)| *p == path).map(|(_, c)| c.as_str())
    }

    fn snapshot_of(files: &[(&str, String)]) -> Vec<(String, Option<Vec<u8>>)> {
        INITRAMFS_INPUTS
            .iter()
            .map(|p| (p.to_string(), content(files, p).map(|c| c.as_bytes().to_vec())))
            .collect()
    }

    #[test]
    fn integrated_files() {
        let f = desired_files(Mode::Integrated, 2);
        assert!(content(&f, BLACKLIST_PATH).is_some());
        assert!(content(&f, UDEV_INTEGRATED_PATH).is_some());
        assert!(content(&f, MODESET_PATH).is_none());
        let rule = content(&f, RENDER_RULE_PATH).unwrap();
        assert!(rule.contains(PCI_INTEL) && rule.contains("envy-ignore"));
    }

    #[test]
    fn hybrid_files_follow_rtd3() {
        let f = desired_files(Mode::Hybrid, 2);
        assert!(content(&f, MODESET_PATH).unwrap().contains("NVreg_DynamicPowerManagement=0x02"));
        assert!(content(&f, MODESET_PATH).unwrap().contains("NVreg_EnableGpuFirmware=0"));
        assert!(content(&f, UDEV_PM_PATH).is_some());
        let f = desired_files(Mode::Hybrid, 0);
        assert!(content(&f, MODESET_PATH).unwrap().contains("NVreg_DynamicPowerManagement=0x00"));
        assert!(!content(&f, MODESET_PATH).unwrap().contains("EnableGpuFirmware"));
        assert!(content(&f, UDEV_PM_PATH).is_none());
    }

    #[test]
    fn only_nvidia_mode_renders_on_nvidia() {
        // get_current_mode() relies on this line existing in nvidia mode only
        for (mode, expect) in [(Mode::Integrated, false), (Mode::Hybrid, false), (Mode::Nvidia, true)] {
            let f = desired_files(mode, 2);
            let rule = content(&f, RENDER_RULE_PATH).unwrap();
            assert_eq!(rule.contains(NVIDIA_RENDER_MARK), expect, "{}", mode.as_str());
            assert_eq!(rule.contains("envy-ignore"), !expect, "{}", mode.as_str());
        }
    }

    #[test]
    fn rebuild_only_when_modprobe_files_change() {
        let hybrid = desired_files(Mode::Hybrid, 2);
        let nvidia = desired_files(Mode::Nvidia, 2);
        let integrated = desired_files(Mode::Integrated, 2);
        // same modprobe.d content: only the udev render rule differs
        assert!(!initramfs_changed(&snapshot_of(&hybrid), &nvidia));
        assert!(!initramfs_changed(&snapshot_of(&nvidia), &hybrid));
        assert!(!initramfs_changed(&snapshot_of(&hybrid), &hybrid));
        // blacklist appears/disappears
        assert!(initramfs_changed(&snapshot_of(&hybrid), &integrated));
        assert!(initramfs_changed(&snapshot_of(&integrated), &hybrid));
        // other RTD3 level rewrites nvidia.conf
        assert!(initramfs_changed(&snapshot_of(&hybrid), &desired_files(Mode::Hybrid, 3)));
        // reset removes everything
        assert!(initramfs_changed(&snapshot_of(&hybrid), &[]));
        assert!(!initramfs_changed(&snapshot_of(&[]), &[]));
    }

    #[test]
    fn render_rule_matches_the_device_not_its_ancestors() {
        // ATTRS{vendor} walks up to the Intel root port in front of the Nvidia GPU, which made
        // both render nodes claim /dev/dri/envy-render. The rule must key on ID_PATH only.
        for mode in [Mode::Integrated, Mode::Hybrid, Mode::Nvidia] {
            let f = desired_files(mode, 2);
            let rule = content(&f, RENDER_RULE_PATH).unwrap();
            assert!(!rule.contains("ATTRS") && !rule.contains("SUBSYSTEMS"), "{}", mode.as_str());
            assert!(rule.contains("ENV{ID_PATH}"), "{}", mode.as_str());
        }
        // exactly one GPU claims envy-render in each mode
        let hybrid = desired_files(Mode::Hybrid, 2);
        let rule = content(&hybrid, RENDER_RULE_PATH).unwrap();
        assert_eq!(rule.matches("dri/envy-render").count(), 1);
    }

    #[test]
    fn parses_the_generated_nvidia_conf() {
        for rtd3 in 0..=3u8 {
            let f = desired_files(Mode::Hybrid, rtd3);
            let conf = content(&f, MODESET_PATH).unwrap();
            assert_eq!(conf_dpm(conf), Some(rtd3));
            assert_eq!(conf_gsp_off(conf), rtd3 > 0);
        }
        assert_eq!(conf_dpm(""), None);
        assert!(!conf_gsp_off("options nvidia NVreg_EnableGpuFirmware=1"));
    }

    #[test]
    fn vendor_names() {
        assert_eq!(vendor_name("0x8086\n"), "Intel");
        assert_eq!(vendor_name(VENDOR_NVIDIA), "Nvidia");
        assert_eq!(vendor_name("0x1002"), "0x1002");
    }

    #[test]
    fn run_takes_everything_after_it_as_the_command() {
        let a = Args::try_parse_from(["envycontrol", "--run", "echo", "-n", "hi"]).unwrap();
        assert_eq!(a.run.as_deref(), Some(&["echo".to_string(), "-n".into(), "hi".into()][..]));
        let a = Args::try_parse_from(["envycontrol", "--verbose", "--run", "glxgears", "-info"]).unwrap();
        assert!(a.verbose);
        assert_eq!(a.run.unwrap(), ["glxgears", "-info"]);
        assert!(Args::try_parse_from(["envycontrol", "-q"]).unwrap().run.is_none());
    }

    #[test]
    fn offload_env_matches_prime_run() {
        let get = |k: &str| OFFLOAD_ENV.iter().find(|(n, _)| *n == k).map(|(_, v)| *v);
        assert_eq!(get("__NV_PRIME_RENDER_OFFLOAD"), Some("1"));
        assert_eq!(get("__GLX_VENDOR_LIBRARY_NAME"), Some("nvidia"));
        assert_eq!(get("__VK_LAYER_NV_optimus"), Some("NVIDIA_only"));
    }

    #[test]
    fn modes_have_names() {
        assert_eq!(Mode::Integrated.as_str(), "integrated");
        assert_eq!(Mode::Hybrid.as_str(), "hybrid");
        assert_eq!(Mode::Nvidia.as_str(), "nvidia");
    }
}
