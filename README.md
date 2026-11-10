# EnvyControl (Rust)

Rust rewrite of [EnvyControl](http://github.com/bayasdev/envycontrol): easy GPU switching for Nvidia Optimus laptops under Linux.

Two binaries:

- `envycontrol`: the CLI (same options as the Python version: `-q`, `-s {integrated,hybrid,nvidia}`, `--dm`, `--force-comp`, `--coolbits`, `--rtd3`, `--use-nvidia-current`, `--reset-sddm`, `--reset`, `--cache-*`, `--verbose`).
- `envycontrol-tray`: system tray icon (StatusNotifierItem) with a menu to switch modes. Uses `pkexec` for root. GNOME needs the AppIndicator extension.

## Build

```
cargo build --release
sudo install -Dm755 target/release/envycontrol target/release/envycontrol-tray /usr/local/bin/
```

Requires `pciutils` (lspci) at runtime, `polkit` for the tray.

## License

MIT, see LICENSE.
