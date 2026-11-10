//! EnvyControl for the Lenovo IdeaPad Gaming 3 15IMH05 (Intel iGPU + Nvidia TU117M).
//! Arch Linux + mkinitcpio + Wayland (niri). Nothing here is generic on purpose.

mod consts;

use clap::{CommandFactory, Parser, ValueEnum};
use consts::*;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{self, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

const VERSION: &str = env!("CARGO_PKG_VERSION");

// ---------- logging ----------

static VERBOSE: AtomicBool = AtomicBool::new(false);

fn verbose() -> bool {
    VERBOSE.load(Ordering::Relaxed)
}

macro_rules! info {
    ($($arg:tt)*) => { if verbose() { eprintln!("INFO: {}", format!($($arg)*)); } };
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

    /// Query the current graphics mode
    #[arg(short, long)]
    query: bool,

    /// Switch the graphics mode
    #[arg(short, long, value_name = "MODE", value_enum)]
    switch: Option<Mode>,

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

/// Write `content` atomically (tmp + rename). Aborts on failure.
fn create_file(path: &str, content: &str) {
    let tmp = format!("{path}.envycontrol-tmp");
    let res = (|| -> io::Result<()> {
        if let Some(parent) = Path::new(path).parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&tmp, content)?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644))?;
        fs::rename(&tmp, path)
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        die(&format!("Failed to create file '{path}': {e}"));
    }
    info!("Created file {path}");
    if verbose() {
        println!("{content}");
    }
}

fn systemctl_persistenced(action: &str) {
    if run(&["systemctl", action, "nvidia-persistenced.service"]) {
        println!("Successfully {action}d nvidia-persistenced.service");
    } else {
        error!("An error ocurred while {action}ing nvidia-persistenced.service");
    }
}

// ---------- state ----------

fn render_rule_targets_nvidia() -> bool {
    fs::read_to_string(RENDER_RULE_PATH).is_ok_and(|c| c.contains(VENDOR_NVIDIA))
}

fn get_current_mode() -> Mode {
    if exists(BLACKLIST_PATH) && exists(UDEV_INTEGRATED_PATH) {
        Mode::Integrated
    } else if render_rule_targets_nvidia() {
        Mode::Nvidia
    } else {
        Mode::Hybrid
    }
}

// ---------- actions ----------

fn cleanup() {
    let to_remove = [
        BLACKLIST_PATH,
        UDEV_INTEGRATED_PATH,
        UDEV_PM_PATH,
        RENDER_RULE_PATH,
        MODESET_PATH,
        // legacy files
        "/etc/X11/xorg.conf.d/90-nvidia.conf",
        "/lib/udev/rules.d/50-remove-nvidia.rules",
        "/lib/udev/rules.d/80-nvidia-pm.rules",
    ];
    for p in to_remove {
        match fs::remove_file(p) {
            Ok(()) => info!("Removed file {p}"),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => die(&format!("Failed to remove file '{p}': {e}")),
        }
    }
    // Xorg/LightDM files from older versions: remove only if we generated them
    for p in [
        "/etc/X11/xorg.conf",
        "/etc/X11/xorg.conf.d/10-nvidia.conf",
        "/etc/lightdm/nvidia.sh",
        "/etc/lightdm/lightdm.conf.d/20-nvidia.conf",
    ] {
        if fs::read_to_string(p).is_ok_and(|c| c.contains("Automatically generated by EnvyControl")) {
            match fs::remove_file(p) {
                Ok(()) => info!("Removed legacy file {p}"),
                Err(e) => error!("Failed to remove file '{p}': {e}"),
            }
        }
    }
}

fn rebuild_initramfs() {
    let mut cmd = vec!["mkinitcpio", "-P"];
    if which("systemd-inhibit") {
        cmd = [
            &["systemd-inhibit", "--who=envycontrol", "--why", "Rebuilding initramfs", "--"][..],
            &cmd,
        ]
        .concat();
    }
    println!("Rebuilding the initramfs...");
    if run(&cmd) {
        println!("Successfully rebuilt the initramfs!");
    } else {
        die("An error ocurred while rebuilding the initramfs");
    }
}

fn modeset_content(rtd3: u8) -> String {
    MODESET_RTD3.replacen("{}", &rtd3.to_string(), 1)
}

fn switch_mode(mode: Mode, args: &Args) {
    println!("Switching to {} mode", mode.as_str());
    match mode {
        Mode::Integrated => {
            systemctl_persistenced("disable");
            cleanup();
            // the compositor must keep rendering on the Intel GPU
            create_file(RENDER_RULE_PATH, &RENDER_RULE.replacen("{}", VENDOR_INTEL, 1));
            // blacklist nouveau/nova/nvidia and power off the dGPU with udev
            create_file(BLACKLIST_PATH, BLACKLIST_CONTENT);
            create_file(UDEV_INTEGRATED_PATH, UDEV_INTEGRATED);
        }
        Mode::Hybrid | Mode::Nvidia => {
            println!("PCI-Express Runtime D3 (RTD3) Power Management: {}", args.rtd3);
            cleanup();
            systemctl_persistenced("enable");
            create_file(MODESET_PATH, &modeset_content(args.rtd3));
            if args.rtd3 > 0 {
                create_file(UDEV_PM_PATH, UDEV_PM_CONTENT);
            }
            let vendor = if mode == Mode::Nvidia { VENDOR_NVIDIA } else { VENDOR_INTEL };
            create_file(RENDER_RULE_PATH, &RENDER_RULE.replacen("{}", vendor, 1));
        }
    }
    rebuild_initramfs();
    println!("Operation completed successfully");
    println!("Please reboot your computer for changes to take effect!");
    println!(
        "niri: make sure ~/.config/niri/config.kdl has  debug {{ render-drm-device \"{RENDER_NODE}\" }}"
    );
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
        println!("{}", get_current_mode().as_str());
        return;
    }

    if let Some(mode) = args.switch {
        assert_root();
        assert_machine(args.any_machine);
        switch_mode(mode, &args);
    } else if args.reset {
        assert_root();
        cleanup();
        rebuild_initramfs();
        println!("Operation completed successfully");
    }
}
