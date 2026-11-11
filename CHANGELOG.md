# Changelog

## 1.0.0

First release as **envycontrol-rs** (the Cargo package; the commands stay `envycontrol` and
`envycontrol-tray`). It descends from the Rust port of EnvyControl 3.5.2, now specialized for one
machine (Lenovo IdeaPad Gaming 3 15IMH05, Arch, mkinitcpio, Wayland/niri).

- Wayland only: all Xorg, SDDM, LightDM, display-manager and PCI-bus-cache code is gone.
- Switching is transactional (snapshot and rollback), atomic per file, locked against concurrent
  runs, and skips the initramfs rebuild when only a udev rule changed.
- `--live` applies integrated <-> hybrid without a reboot (PCI remove/rescan, waking the root port,
  `rmmod`, never touching a GPU that is in use).
- Hybrid turns the GSP firmware off so the Turing dGPU reaches fine-grained RTD3 and D3cold.
- niri integration through stable udev symlinks (`envy-render`, `envy-ignore`) matched by `ID_PATH`.
- `--status` (configured / active / dGPU power), `--check` (diagnostics), `--version` with the git
  revision, `--run COMMAND` (PRIME offload without `nvidia-prime`).
- Tray with the Intel / Nvidia / half-and-half logos, GPU state, refresh item, no polling.
- Arch package (`packaging/arch`) with a polkit policy and a `.desktop` file.
