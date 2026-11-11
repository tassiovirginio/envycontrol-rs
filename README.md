# envycontrol-rs

GPU mode switching (integrated / hybrid / nvidia) for an Nvidia Optimus laptop, with a system tray. A Rust rewrite and heavy specialization of [EnvyControl](http://github.com/bayasdev/envycontrol) by Victor Bayas (MIT). Version 1.0.0 is the first release under this name; the installed commands are still `envycontrol` and `envycontrol-tray`.

Customized for one machine: **Lenovo IdeaPad Gaming 3 15IMH05** (DMI `82CG`, Intel UHD + Nvidia TU117M at `0000:01:00.0`), Arch Linux, `mkinitcpio`, Wayland with niri. Switching refuses to run on other machines unless `--any-machine` is given.

Two binaries:

- `envycontrol`: the CLI (`-q`, `-s {integrated,hybrid,nvidia}`, `--status` (configured mode, active mode, dGPU power state), `--check` (diagnostics), `--run COMMAND...` (run a program on the Nvidia GPU), `--live`, `--rtd3 {0..3}` (default 2), `--reset`, `--any-machine`, `--verbose`).
- `envycontrol-tray`: system tray icon (StatusNotifierItem) with a menu to switch modes. Uses `pkexec` for root. The icon shows the GPU that is rendering now: the Intel logo in integrated, the Nvidia logo in nvidia, and the left half of one with the right half of the other in hybrid. The icons are embedded in the binary (no icon theme needed): `tools/gen_icons.py` turns `icons/intel.png` and `icons/nvidia.png` into `assets/*.argb` (run it again if you change the PNGs; needs Pillow).

Modes (config is written at once; with `--live` (the tray uses it) integrated <-> hybrid is applied without rebooting by removing the dGPU from the PCI bus or rescanning it. If the Nvidia modules are in use it falls back to "reboot needed"; `nvidia` needs a niri session restart):

- `integrated`: nouveau/nvidia blacklisted, dGPU removed from the PCI bus by udev.
- `hybrid`: nvidia loaded with `modeset=1`, fine-grained RTD3 and the GSP firmware off (`NVreg_EnableGpuFirmware=0`; with GSP on, this Turing GPU reports `Runtime D3: Not supported` and never suspends); Intel renders.
- `nvidia`: same as hybrid, but the Nvidia GPU is the compositor render device.

The compositor render device is a stable symlink, `/dev/dri/envy-render`, created by a udev rule that every mode rewrites. In integrated/hybrid the same rule also creates `/dev/dri/envy-ignore` (the Nvidia card) so niri never opens `/dev/nvidia*`, which keeps the GPU removable and lets it runtime-suspend; in nvidia mode that symlink does not exist. Add this once to `~/.config/niri/config.kdl`:

```kdl
debug {
    render-drm-device "/dev/dri/envy-render"
    ignore-drm-device "/dev/dri/envy-ignore"
}
```

## Build

```
cargo build --release
sudo install -Dm755 target/release/envycontrol target/release/envycontrol-tray /usr/local/bin/
```

`--status` prints the configured mode (files, next boot), the active one (what is running) and the dGPU runtime power state; the tray shows all three and has a "Refresh status" item (it does not poll). `--version` includes the git revision, so you can tell which build is installed. `--check` is a read-only health check that reports `[ ok ]`/`[warn]`/`[FAIL]` for: the machine model, configured vs active mode, which render node owns `/dev/dri/envy-render`, the `envy-ignore` symlink, driver options (GSP, RTD3) vs `nvidia.conf`, `Runtime D3` status, the real power state of the dGPU (and who keeps it awake), and the niri config lines. It exits 1 on a `[FAIL]`. A switch is transactional: if writing files or `mkinitcpio` fails, the previous files are restored. The initramfs is rebuilt only when `/etc/modprobe.d/{blacklist-nvidia,nvidia}.conf` change (udev rules do not go into it), so hybrid <-> nvidia with the same `--rtd3` skips it. A lock (`/run/envycontrol.lock`) prevents concurrent switches.

### Running a program on the Nvidia GPU

In hybrid mode the desktop renders on the Intel GPU and a program can be sent to the Nvidia GPU (PRIME render offload). No `prime-run` / `nvidia-prime` needed:

```
envycontrol --run glxgears -info
envycontrol --run steam            # or, in a Steam launch option:  envycontrol --run %command%
```

It sets `__NV_PRIME_RENDER_OFFLOAD=1`, `__GLX_VENDOR_LIBRARY_NAME=nvidia` and `__VK_LAYER_NV_optimus=NVIDIA_only` and replaces itself with the command, so it runs as your user (no root) and exit codes pass through. In integrated mode the GPU is off, so it refuses and tells you to switch to hybrid; in nvidia mode everything already renders on it. While the program runs the GPU is awake; after it exits the GPU suspends again.

The external HDMI port is wired to the Nvidia GPU, so it only works in nvidia mode (the tray labels that option "HDMI-on").

### Arch package

```
cd packaging/arch && makepkg -fsi
```

Installs both binaries, a polkit policy (`org.envycontrol.switch`, for a clear password prompt) and a `.desktop` for the tray. It conflicts with the Python `envycontrol` package. Requires `polkit` and `mkinitcpio`.

## License

MIT, see LICENSE.
