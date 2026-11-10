mod consts;

use clap::{CommandFactory, Parser, ValueEnum};
use consts::*;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{self, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

const VERSION: &str = env!("CARGO_PKG_VERSION");

// ---------- logging ----------

static VERBOSE: AtomicBool = AtomicBool::new(false);

fn verbose() -> bool {
    VERBOSE.load(Ordering::Relaxed)
}

macro_rules! info {
    ($($arg:tt)*) => { if verbose() { eprintln!("INFO: {}", format!($($arg)*)); } };
}
macro_rules! debug {
    ($($arg:tt)*) => { if verbose() { eprintln!("DEBUG: {}", format!($($arg)*)); } };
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
    Integrated,
    Hybrid,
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

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum DisplayManager {
    Gdm,
    Gdm3,
    Sddm,
    Lightdm,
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

    /// Manually specify your Display Manager for Nvidia mode
    #[arg(long, value_name = "DISPLAY_MANAGER", value_enum)]
    dm: Option<DisplayManager>,

    /// Enable ForceCompositionPipeline on Nvidia mode
    #[arg(long)]
    force_comp: bool,

    /// Enable Coolbits on Nvidia mode. Default if specified: 28
    #[arg(long, value_name = "VALUE", num_args = 0..=1, default_missing_value = "28")]
    coolbits: Option<u32>,

    /// Setup PCI-Express Runtime D3 (RTD3) Power Management on Hybrid mode.
    /// Available choices: 0, 1, 2, 3. Default if specified: 2
    #[arg(long, value_name = "VALUE", num_args = 0..=1, default_missing_value = "2",
          value_parser = clap::value_parser!(u8).range(0..=3))]
    rtd3: Option<u8>,

    /// Use nvidia-current instead of nvidia for kernel modules
    #[arg(long)]
    use_nvidia_current: bool,

    /// Restore default Xsetup file
    #[arg(long)]
    reset_sddm: bool,

    /// Revert changes made by EnvyControl
    #[arg(long)]
    reset: bool,

    /// Create cache used by EnvyControl; only works in hybrid mode
    #[arg(long)]
    cache_create: bool,

    /// Delete cache created by EnvyControl
    #[arg(long)]
    cache_delete: bool,

    /// Show cache created by EnvyControl
    #[arg(long)]
    cache_query: bool,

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

/// Run a command, silencing its output unless verbose. Returns true on exit status 0.
fn run(cmd: &[&str]) -> bool {
    let mut c = Command::new(cmd[0]);
    c.args(&cmd[1..]);
    if !verbose() {
        c.stdout(Stdio::null()).stderr(Stdio::null());
    }
    c.status().map(|s| s.success()).unwrap_or(false)
}

fn command_output(cmd: &str, args: &[&str]) -> io::Result<String> {
    let out = Command::new(cmd).args(args).output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!("{cmd} exited with {}", out.status)));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn which(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
        .unwrap_or(false)
}

fn exists(p: &str) -> bool {
    Path::new(p).exists()
}

fn create_file(path: &str, content: &str, executable: bool) {
    let res = (|| -> io::Result<()> {
        if let Some(parent) = Path::new(path).parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, content)?;
        info!("Created file {path}");
        if verbose() {
            println!("{content}");
        }
        if executable {
            fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
            info!("Added execution privilege to file {path}");
        }
        Ok(())
    })();
    if let Err(e) = res {
        error!("Failed to create file '{path}': {e}");
    }
}

fn systemctl_persistenced(action: &str) {
    if run(&["systemctl", action, "nvidia-persistenced.service"]) {
        println!("Successfully {action}d nvidia-persistenced.service");
    } else {
        error!("An error ocurred while {action}ing service");
    }
}

// ---------- detection ----------

static CACHED_PCI_BUS: OnceLock<String> = OnceLock::new();

fn get_nvidia_gpu_pci_bus() -> String {
    if let Some(b) = CACHED_PCI_BUS.get() {
        return b.clone();
    }
    detect_nvidia_gpu_pci_bus()
}

fn detect_nvidia_gpu_pci_bus() -> String {
    let out = command_output("lspci", &[]).unwrap_or_else(|e| die(&format!("Failed to run lspci: {e}")));
    let id = out.lines().find_map(|line| {
        if line.contains("NVIDIA")
            && (line.contains("VGA compatible controller") || line.contains("3D controller"))
        {
            line.split_whitespace().next().map(|s| s.replace("0000:", ""))
        } else {
            None
        }
    });
    let Some(id) = id else {
        error!("Could not find Nvidia GPU");
        println!("Try switching to hybrid mode first!");
        process::exit(1);
    };
    info!("Found Nvidia GPU at {id}");

    // convert to 'PCI:bus:device:function' with decimal values
    let parsed = (|| {
        let (bus, df) = id.split_once(':')?;
        let (dev, func) = df.split_once('.')?;
        Some(format!(
            "PCI:{}:{}:{}",
            u32::from_str_radix(bus, 16).ok()?,
            u32::from_str_radix(dev, 16).ok()?,
            u32::from_str_radix(func, 16).ok()?
        ))
    })();
    parsed.unwrap_or_else(|| die(&format!("Unexpected PCI address format: {id}")))
}

fn get_igpu_vendor() -> Option<&'static str> {
    let out = command_output("lspci", &[]).unwrap_or_else(|e| die(&format!("Failed to run lspci: {e}")));
    for line in out.lines() {
        if line.contains("VGA compatible controller") || line.contains("Display controller") {
            if line.contains("Intel") {
                info!("Found Intel iGPU");
                return Some("intel");
            } else if line.contains("ATI") || line.contains("AMD") {
                info!("Found AMD iGPU");
                return Some("amd");
            }
        }
    }
    warn!("Could not find Intel or AMD iGPU");
    None
}

fn get_display_manager() -> Option<String> {
    match fs::read_to_string("/etc/systemd/system/display-manager.service") {
        Ok(content) => {
            let exec = content
                .lines()
                .find_map(|l| l.find("ExecStart=").map(|i| &l[i + "ExecStart=".len()..]))
                .filter(|s| !s.is_empty())?;
            let dm = Path::new(exec).file_name()?.to_string_lossy().into_owned();
            info!("Found {dm} Display Manager");
            Some(dm)
        }
        Err(_) => {
            warn!("Display Manager detection is not available");
            None
        }
    }
}

fn get_amd_igpu_name() -> Option<String> {
    if !exists("/usr/bin/xrandr") {
        warn!("The 'xrandr' command is not available. Make sure the package is installed!");
        return None;
    }
    let out = match command_output("xrandr", &["--listproviders"]) {
        Ok(o) => o,
        Err(_) => {
            warn!("Failed to run the 'xrandr' command.");
            return None;
        }
    };
    // first "name:" occurrence, rest of that line
    let name = out.lines().find_map(|l| l.find("name:").map(|i| l[i + 5..].to_string()));
    if name.is_none() {
        warn!("Could not find AMD iGPU in 'xrandr' output.");
    }
    name
}

fn generate_xrandr_script(igpu_vendor: Option<&str>) -> String {
    let provider = match igpu_vendor {
        Some("amd") => get_amd_igpu_name().unwrap_or_else(|| "modesetting".into()),
        _ => "modesetting".into(),
    };
    NVIDIA_XRANDR_SCRIPT.replacen("{}", &provider, 1)
}

fn get_current_mode() -> Mode {
    if exists(BLACKLIST_PATH)
        && (exists(UDEV_INTEGRATED_PATH) || exists("/lib/udev/rules.d/50-remove-nvidia.rules"))
    {
        Mode::Integrated
    } else if exists(XORG_PATH) && exists(MODESET_PATH) {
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
        XORG_PATH,
        EXTRA_XORG_PATH,
        MODESET_PATH,
        LIGHTDM_SCRIPT_PATH,
        LIGHTDM_CONFIG_PATH,
        // legacy files
        "/etc/X11/xorg.conf.d/90-nvidia.conf",
        "/lib/udev/rules.d/50-remove-nvidia.rules",
        "/lib/udev/rules.d/80-nvidia-pm.rules",
    ];
    for p in to_remove {
        match fs::remove_file(p) {
            Ok(()) => info!("Removed file {p}"),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => error!("Failed to remove file '{p}': {e}"),
        }
    }

    // restore Xsetup backup if found
    let backup = format!("{SDDM_XSETUP_PATH}.bak");
    if exists(&backup) {
        info!("Restoring Xsetup backup");
        match fs::read_to_string(&backup) {
            Ok(c) => {
                create_file(SDDM_XSETUP_PATH, &c, false);
                match fs::remove_file(&backup) {
                    Ok(()) => info!("Removed file {backup}"),
                    Err(e) => error!("Failed to remove file '{backup}': {e}"),
                }
            }
            Err(e) => error!("Failed to read '{backup}': {e}"),
        }
    }
}

fn rebuild_initramfs() {
    let mut command: Vec<&str> = if exists("/ostree") || exists("/sysroot/ostree") {
        println!("Rebuilding the initramfs with rpm-ostree...");
        vec!["rpm-ostree", "initramfs", "--enable", "--arg=--force"]
    } else if exists("/etc/debian_version") {
        vec!["update-initramfs", "-u", "-k", "all"]
    } else if exists("/etc/redhat-release") || exists("/usr/bin/zypper") {
        vec!["dracut", "--force", "--regenerate-all"]
    } else if exists("/usr/lib/endeavouros-release") && exists("/usr/bin/dracut") {
        vec!["dracut-rebuild"]
    } else if exists("/etc/altlinux-release") {
        vec!["make-initrd"]
    } else if exists("/etc/arch-release") {
        vec!["mkinitcpio", "-P"]
    } else {
        vec![]
    };

    if command.is_empty() {
        return;
    }
    if which("systemd-inhibit") {
        let mut wrapped = vec![
            "systemd-inhibit",
            "--who=envycontrol",
            "--why",
            "Rebuilding initramfs",
            "--",
        ];
        wrapped.append(&mut command);
        command = wrapped;
    }

    println!("Rebuilding the initramfs...");
    if run(&command) {
        println!("Successfully rebuilt the initramfs!");
    } else {
        error!("An error ocurred while rebuilding the initramfs");
    }
}

fn graphics_mode_switcher(mode: Mode, args: &Args) {
    println!("Switching to {} mode", mode.as_str());
    let modeset = |rtd3: Option<u8>| {
        let content = match (rtd3, args.use_nvidia_current) {
            (None, false) => MODESET_CONTENT.to_string(),
            (None, true) => MODESET_CURRENT_CONTENT.to_string(),
            (Some(v), false) => MODESET_RTD3.replacen("{}", &v.to_string(), 1),
            (Some(v), true) => MODESET_CURRENT_RTD3.replacen("{}", &v.to_string(), 1),
        };
        create_file(MODESET_PATH, &content, false);
    };

    match mode {
        Mode::Integrated => {
            systemctl_persistenced("disable");
            cleanup();
            // blacklist all nouveau, nova and Nvidia modules
            create_file(BLACKLIST_PATH, BLACKLIST_CONTENT, false);
            // power off the Nvidia GPU with udev rules
            create_file(UDEV_INTEGRATED_PATH, UDEV_INTEGRATED, false);
            rebuild_initramfs();
        }
        Mode::Hybrid => {
            match args.rtd3 {
                Some(v) => println!("Enable PCI-Express Runtime D3 (RTD3) Power Management: {v}"),
                None => println!("Enable PCI-Express Runtime D3 (RTD3) Power Management: False"),
            }
            cleanup();
            systemctl_persistenced("enable");
            modeset(args.rtd3);
            if args.rtd3.is_some() {
                create_file(UDEV_PM_PATH, UDEV_PM_CONTENT, false);
            }
            rebuild_initramfs();
        }
        Mode::Nvidia => {
            let py_bool = |b: bool| if b { "True" } else { "False" };
            println!("Enable ForceCompositionPipeline: {}", py_bool(args.force_comp));
            match args.coolbits {
                Some(v) => println!("Enable Coolbits: {v}"),
                None => println!("Enable Coolbits: False"),
            }

            systemctl_persistenced("enable");
            cleanup();

            let bus = get_nvidia_gpu_pci_bus();
            let igpu = get_igpu_vendor();

            match igpu {
                Some("intel") => create_file(XORG_PATH, &XORG_INTEL.replacen("{}", &bus, 1), false),
                Some("amd") => create_file(XORG_PATH, &XORG_AMD.replacen("{}", &bus, 1), false),
                _ => {}
            }

            modeset(None);

            // extra Xorg config
            if args.force_comp || args.coolbits.is_some() {
                let mut c = String::from(EXTRA_XORG_CONTENT);
                if args.force_comp {
                    c.push_str(FORCE_COMP);
                }
                if let Some(v) = args.coolbits {
                    c.push_str(&COOLBITS.replacen("{}", &v.to_string(), 1));
                }
                c.push_str("EndSection\n");
                create_file(EXTRA_XORG_PATH, &c, false);
            }

            let dm = match args.dm {
                Some(DisplayManager::Sddm) => Some("sddm".to_string()),
                Some(DisplayManager::Lightdm) => Some("lightdm".to_string()),
                Some(_) => None, // gdm/gdm3 need no extra config
                None => get_display_manager(),
            };

            // only sddm and lightdm require further config
            match dm.as_deref() {
                Some("sddm") => {
                    if let Ok(old) = fs::read_to_string(SDDM_XSETUP_PATH) {
                        info!("Creating Xsetup backup");
                        create_file(&format!("{SDDM_XSETUP_PATH}.bak"), &old, false);
                    }
                    create_file(SDDM_XSETUP_PATH, &generate_xrandr_script(igpu), true);
                }
                Some("lightdm") => {
                    create_file(LIGHTDM_SCRIPT_PATH, &generate_xrandr_script(igpu), true);
                    create_file(LIGHTDM_CONFIG_PATH, LIGHTDM_CONFIG_CONTENT, false);
                }
                _ => {}
            }

            rebuild_initramfs();
        }
    }
    println!("Operation completed successfully");
    println!("Please reboot your computer for changes to take effect!");
}

// ---------- cache ----------

#[derive(Serialize, Deserialize)]
struct CacheObj {
    nvidia_gpu_pci_bus: String,
}

fn create_cache_file(current: Mode) {
    if current != Mode::Hybrid {
        die("--cache-create requires that the system be in the hybrid Optimus mode");
    }
    let obj = CacheObj { nvidia_gpu_pci_bus: get_nvidia_gpu_pci_bus() };
    let res = (|| -> io::Result<()> {
        fs::create_dir_all(Path::new(CACHE_FILE_PATH).parent().unwrap())?;
        let json = serde_json::to_string_pretty(&obj).map_err(io::Error::other)?;
        fs::write(CACHE_FILE_PATH, json)
    })();
    match res {
        Ok(()) => debug!("Created file {CACHE_FILE_PATH}"),
        Err(e) => die(&format!("Failed to write '{CACHE_FILE_PATH}': {e}")),
    }
}

fn delete_cache_file() {
    match fs::remove_file(CACHE_FILE_PATH) {
        Ok(()) => {
            // best effort: remove the (now empty) cache directory
            let _ = fs::remove_dir(Path::new(CACHE_FILE_PATH).parent().unwrap());
            debug!("Removed file {CACHE_FILE_PATH}");
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => die(&format!("Failed to remove file '{CACHE_FILE_PATH}': {e}")),
    }
}

fn show_cache_file() {
    match fs::read_to_string(CACHE_FILE_PATH) {
        Ok(c) => println!("{c}"),
        Err(_) => println!("ERROR: Could not read {CACHE_FILE_PATH}"),
    }
}

/// Equivalent of the Python `CachedConfig.adapter()`: refresh the cache in hybrid
/// mode and, if a cache exists, use its PCI bus instead of detecting it.
fn load_cache(current: Mode) {
    let use_cache = exists(CACHE_FILE_PATH);
    if current == Mode::Hybrid {
        create_cache_file(current);
    }
    if use_cache {
        let obj = fs::read_to_string(CACHE_FILE_PATH)
            .map_err(|e| e.to_string())
            .and_then(|c| serde_json::from_str::<CacheObj>(&c).map_err(|e| e.to_string()))
            .unwrap_or_else(|e| die(&format!("Could not read cache '{CACHE_FILE_PATH}': {e}")));
        let _ = CACHED_PCI_BUS.set(obj.nvidia_gpu_pci_bus);
    }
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
    } else if args.cache_create {
        assert_root();
        create_cache_file(get_current_mode());
        return;
    } else if args.cache_delete {
        assert_root();
        delete_cache_file();
        return;
    } else if args.cache_query {
        show_cache_file();
        return;
    }

    if args.switch.is_some() || args.reset_sddm || args.reset {
        let current = get_current_mode();
        if let Some(mode) = args.switch {
            assert_root();
            load_cache(current);
            graphics_mode_switcher(mode, &args);
        } else if args.reset_sddm {
            assert_root();
            load_cache(current);
            create_file(SDDM_XSETUP_PATH, SDDM_XSETUP_CONTENT, true);
            println!("Operation completed successfully");
        } else if args.reset {
            assert_root();
            load_cache(current);
            cleanup();
            delete_cache_file();
            rebuild_initramfs();
            println!("Operation completed successfully");
        }
    }
}
