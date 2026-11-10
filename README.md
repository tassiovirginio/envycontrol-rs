# EnvyControl (Rust)

Rust rewrite of [EnvyControl](http://github.com/bayasdev/envycontrol): easy GPU switching for Nvidia Optimus laptops under Linux.

Customized for one machine: **Lenovo IdeaPad Gaming 3 15IMH05** (DMI `82CG`, Intel UHD + Nvidia TU117M at `0000:01:00.0`), Arch Linux, `mkinitcpio`, Wayland with niri. Switching refuses to run on other machines unless `--any-machine` is given.

Two binaries:

- `envycontrol`: the CLI (`-q`, `-s {integrated,hybrid,nvidia}`, `--rtd3 {0..3}` (default 2), `--reset`, `--any-machine`, `--verbose`).
- `envycontrol-tray`: system tray icon (StatusNotifierItem) with a menu to switch modes. Uses `pkexec` for root.

Modes (all need a reboot):

- `integrated`: nouveau/nvidia blacklisted, dGPU removed from the PCI bus by udev.
- `hybrid`: nvidia loaded with `modeset=1` and fine-grained RTD3; Intel renders.
- `nvidia`: same as hybrid, but the Nvidia GPU is the compositor render device.

The compositor render device is a stable symlink, `/dev/dri/envy-render`, created by a udev rule that every mode rewrites. Add this once to `~/.config/niri/config.kdl`:

```kdl
debug {
    render-drm-device "/dev/dri/envy-render"
}
```

## Build

```
cargo build --release
sudo install -Dm755 target/release/envycontrol target/release/envycontrol-tray /usr/local/bin/
```

Requires `polkit` for the tray and `mkinitcpio`.

## License

MIT, see LICENSE.
